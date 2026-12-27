//! Presentation and size accounting. The stdio tool returns this JSON as MCP
//! text, so every quote and backslash is escaped twice.
use super::{
    Budget, MAX_QUERIES, SearchError, SearchFormat, SearchRequest, extensions::FileExtension,
    lines::Hit,
};
use crate::{index::IndexStats, source::Coverage};
use serde::{Deserialize, Serialize};

/// Limit for one complete tool response, including the trailing newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Hash)]
#[serde(try_from = "usize")]
pub struct ResponseBudget(usize);

impl ResponseBudget {
    pub const OPTIONS: [usize; 3] = [4096, 8192, 16384];
    pub const DEFAULT: Self = Self(Self::OPTIONS[0]);

    pub fn bytes(self) -> usize {
        self.0
    }

    pub(super) fn is_default(&self) -> bool {
        *self == Self::DEFAULT
    }

    pub(super) const fn text_bytes(self) -> usize {
        // Reserve the JSON-RPC envelope, id, server metadata and newline.
        self.0 - 596
    }
}

impl Default for ResponseBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<usize> for ResponseBudget {
    type Error = &'static str;

    fn try_from(bytes: usize) -> Result<Self, Self::Error> {
        if Self::OPTIONS.contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err("maxResponseBytes must be 4096, 8192 or 16384")
        }
    }
}

pub(super) const BOOKMARK_RESERVE: usize = 144;
const SNIPPET: usize = 220;

/// How an exact file filter resolves in this snapshot before matching text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeStatus {
    Indexed,
    NotInIndex,
    Ambiguous,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub generation: u64,
    /// A newer filesystem version may already be waiting to publish.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_status: Option<ScopeStatus>,
    pub returned_matches: usize,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
    pub files: Vec<FileHits>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHits {
    pub root: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<Line>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    pub hits: Vec<BlockHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockHit {
    pub line: usize,
    pub column: usize,
    /// One-based position before grouping this page by file.
    pub order: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_ids: Vec<usize>,
    /// Possible enclosing directives, as in Line::guard_lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guard_lines: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub line: usize,
    pub column: usize,
    /// One-based indices into queries, omitted for a single query request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_ids: Vec<usize>,
    pub text: String,
    /// One-based lines to check in this snapshot. Absence is inconclusive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guard_lines: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Clone)]
pub(super) struct PageBuilder {
    page: Page,
    used: usize,
    text_budget: usize,
    limit: usize,
    context: usize,
    format: SearchFormat,
}

pub(super) fn wire_bytes(item: &impl Serialize) -> usize {
    let json = serde_json::to_string(item).expect("serializing search result");
    serde_json::to_vec(&json)
        .expect("serializing a string")
        .len()
}

/// Fill an already budgeted empty JSON array with a prefix of whole strings.
pub(crate) fn fitting_strings<'a>(
    strings: impl Iterator<Item = &'a String>,
    left: &mut usize,
) -> Vec<&'a str> {
    let mut items = Vec::new();
    for item in strings {
        if item.len() > *left {
            break;
        }
        // Remove the standalone MCP text quotes and include array separators.
        let cost = wire_bytes(item) - 2 + usize::from(!items.is_empty());
        if cost > *left {
            break;
        }
        *left -= cost;
        items.push(item.as_str());
    }
    items
}

fn snippet(line: &str, at: usize, length: usize) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.len() <= SNIPPET {
        return line.to_owned();
    }
    let budget = SNIPPET.max(length);
    let left = at
        .saturating_sub((budget - length) / 2)
        .min(line.len().saturating_sub(budget));
    let right = line.floor_char_boundary((left + budget).min(line.len()));
    let left = line.ceil_char_boundary(left);
    format!(
        "{}{}{}",
        if left > 0 { "…" } else { "" },
        &line[left..right],
        if right < line.len() { "…" } else { "" }
    )
}

impl Line {
    fn from_hit(hit: &Hit<'_>, context: usize, guard_lines: &[usize]) -> Self {
        let column = hit.at - hit.start;
        let mut before = Vec::new();
        let mut after = Vec::new();
        if context > 0 {
            if hit.start > hit.context_start {
                before.extend(
                    hit.source[hit.context_start..hit.start - 1]
                        .rsplit('\n')
                        .take(context)
                        .map(|s| snippet(s, 0, 0)),
                );
                before.reverse();
            }
            if hit.end < hit.source.len() {
                after.extend(
                    hit.source[hit.end + 1..]
                        .split_terminator('\n')
                        .take(context)
                        .map(|s| snippet(s, 0, 0)),
                );
            }
        }
        Self {
            line: hit.line,
            column: column + 1,
            query_ids: (0..MAX_QUERIES)
                .filter(|i| hit.query_mask & (1 << i) != 0)
                .map(|i| i + 1)
                .collect(),
            text: snippet(&hit.source[hit.start..hit.end], column, hit.length),
            guard_lines: guard_lines.to_vec(),
            before,
            after,
        }
    }
}

impl Block {
    fn with_hit(previous: Option<&Block>, line: &Line, order: usize) -> Self {
        let start = line.line - line.before.len();
        let start_line = previous.map_or(start, |b| b.start_line.min(start));
        let end_line = line.line + line.after.len();
        let mut rows = vec![""; end_line - start_line + 1];
        for (i, text) in line.before.iter().enumerate() {
            rows[start - start_line + i] = text;
        }
        // Preserve earlier centered snippets. A new hit must likewise replace
        // any clipped preview that was included as context for an earlier hit.
        if let Some(block) = previous {
            for (i, text) in block.text.split('\n').enumerate() {
                rows[block.start_line - start_line + i] = text;
            }
        }
        rows[line.line - start_line] = &line.text;
        for (i, text) in line.after.iter().enumerate() {
            rows[line.line - start_line + 1 + i] = text;
        }
        let mut hits = previous.map_or_else(Vec::new, |b| b.hits.clone());
        hits.push(BlockHit {
            line: line.line,
            column: line.column,
            order,
            query_ids: line.query_ids.clone(),
            guard_lines: line.guard_lines.clone(),
        });
        Self {
            start_line,
            end_line,
            text: rows.join("\n"),
            hits,
        }
    }
}

impl PageBuilder {
    pub fn new(
        stats: &IndexStats,
        request: &SearchRequest,
        scope_status: Option<ScopeStatus>,
    ) -> Self {
        let page = Page {
            generation: stats.generation,
            // Reserve the optional flag in case a new generation is published.
            updating: true,
            scope_status,
            returned_matches: 0,
            has_more: false,
            next_cursor: None,
            files: Vec::new(),
            coverage: (stats.coverage != Coverage::default()).then_some(stats.coverage),
        };
        Self {
            used: wire_bytes(&page) + BOOKMARK_RESERVE,
            text_budget: request.max_response_bytes.text_bytes(),
            page,
            limit: request.limit,
            context: request.context_lines,
            format: request.format,
        }
    }

    pub fn full(&self) -> bool {
        self.page.returned_matches == self.limit
    }

    /// Never shorten a branch chain to make a hit fit. On a fresh page
    /// drop neighbors first, then the entire optional hint as a last resort.
    pub fn push(
        &mut self,
        root: &str,
        path: &str,
        hit: Hit<'_>,
        extension: &mut FileExtension,
        budget: &Budget<'_>,
    ) -> Result<bool, SearchError> {
        if self.full() {
            return Ok(false);
        }
        let mut guards = extension.guard_lines(&hit, budget)?;
        let mut context = self.context;
        while !self.try_push(root, path, Line::from_hit(&hit, context, guards)) {
            if self.page.returned_matches > 0 {
                return Ok(false);
            }
            if context > 0 {
                context = 0;
            } else if !guards.is_empty() {
                guards = &[];
            } else {
                return Err(SearchError::TooLarge);
            }
        }
        self.page.returned_matches += 1;
        Ok(true)
    }

    fn try_push(&mut self, root: &str, path: &str, line: Line) -> bool {
        let order = self.page.returned_matches + 1;
        let files = &mut self.page.files;
        let same = |f: &FileHits| f.path == path && f.root == root;
        // Default groups preserve traversal order. Blocks carry explicit
        // order, so they can merge across intervening groups from other files.
        let existing = match self.format {
            SearchFormat::Matches => files.last_mut().filter(|f| same(f)),
            SearchFormat::Blocks => files.iter_mut().find(|f| same(f)),
        };
        let Some(file) = existing else {
            let mut file = FileHits {
                root: root.to_owned(),
                path: path.to_owned(),
                matches: Vec::new(),
                blocks: Vec::new(),
            };
            match self.format {
                SearchFormat::Matches => file.matches.push(line),
                SearchFormat::Blocks => file.blocks.push(Block::with_hit(None, &line, order)),
            }
            let size = self.used + wire_bytes(&file);
            if size > self.text_budget {
                return false;
            }
            files.push(file);
            self.used = size;
            return true;
        };

        match self.format {
            SearchFormat::Matches => {
                let size = self.used + wire_bytes(&line);
                if size > self.text_budget {
                    return false;
                }
                file.matches.push(line);
                self.used = size;
            }
            SearchFormat::Blocks => {
                // Hits in one document are monotonic. Only the last block can
                // touch this window. Stage its replacement until it fits.
                let start = line.line - line.before.len();
                let previous = file.blocks.last().filter(|b| b.end_line + 1 >= start);
                let block = Block::with_hit(previous, &line, order);
                let size = self.used - previous.map_or(0, wire_bytes) + wire_bytes(&block);
                if size > self.text_budget {
                    return false;
                }
                if previous.is_some() {
                    file.blocks.pop();
                }
                file.blocks.push(block);
                self.used = size;
            }
        }
        true
    }

    pub fn finish(mut self, next: Option<String>) -> Page {
        self.page.has_more = next.is_some();
        self.page.next_cursor = next;
        debug_assert!(wire_bytes(&self.page) <= self.text_budget);
        self.page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_keeps_the_whole_match_and_character_boundaries() {
        let line = format!("{}目标{}", "😊".repeat(200), "中".repeat(300));
        let result = snippet(&line, line.find("目标").unwrap(), "目标".len());
        assert!(result.contains("目标"));
        assert!(result.starts_with('…') && result.ends_with('…'));
        assert!(result.len() <= SNIPPET + 6);
    }
}
