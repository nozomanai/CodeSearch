//! Presentation and size accounting. The stdio tool returns this JSON as MCP
//! text, so every quote and backslash is escaped twice.
use super::{SearchError, lines::Hit};
use crate::{index::IndexStats, source::Coverage};
use serde::{Deserialize, Serialize};

// Leave room in 4096 bytes for the JSON-RPC envelope, id and server metadata.
pub(crate) const TEXT_BUDGET: usize = 3500;
pub(super) const BOOKMARK_RESERVE: usize = 144;
const SNIPPET: usize = 220;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub generation: u64,
    /// A newer filesystem version may already be waiting to publish.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    pub returned_matches: usize,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
    pub files: Vec<FileHits>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileHits {
    pub root: String,
    pub path: String,
    pub matches: Vec<Line>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Line {
    pub line: usize,
    pub column: usize,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

pub(super) struct PageBuilder {
    page: Page,
    used: usize,
    limit: usize,
}

pub(super) fn wire_bytes(item: &impl Serialize) -> usize {
    let json = serde_json::to_string(item).expect("serializing search result");
    serde_json::to_vec(&json)
        .expect("serializing a string")
        .len()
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
    fn from_hit(hit: &Hit<'_>, context: usize) -> Self {
        let column = hit.at - hit.start;
        let mut before = Vec::new();
        let mut after = Vec::new();
        if context > 0 {
            if hit.start > 0 {
                before.extend(
                    hit.source[..hit.start - 1]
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
            text: snippet(&hit.source[hit.start..hit.end], column, hit.length),
            before,
            after,
        }
    }
}

impl PageBuilder {
    pub fn new(stats: &IndexStats, limit: usize) -> Self {
        let page = Page {
            generation: stats.generation,
            updating: false,
            returned_matches: 0,
            has_more: false,
            next_cursor: None,
            files: Vec::new(),
            coverage: (stats.coverage != Coverage::default()).then_some(stats.coverage),
        };
        Self {
            used: wire_bytes(&page) + BOOKMARK_RESERVE,
            page,
            limit,
        }
    }

    /// Returning false leaves the whole hit for the next page. If even one
    /// hit is too large, first drop optional context, never split UTF-8.
    pub fn push(
        &mut self,
        root: &str,
        path: &str,
        hit: Hit<'_>,
        context: usize,
    ) -> Result<bool, SearchError> {
        if self.page.returned_matches == self.limit {
            return Ok(false);
        }
        let new_group = self
            .page
            .files
            .last()
            .is_none_or(|f| f.path != path || f.root != root);
        let group = new_group.then(|| FileHits {
            root: root.to_owned(),
            path: path.to_owned(),
            matches: Vec::new(),
        });
        let base = self.used + group.as_ref().map_or(0, wire_bytes);
        let mut line = Line::from_hit(&hit, context);
        let mut size = base + wire_bytes(&line);
        if size > TEXT_BUDGET {
            if self.page.returned_matches > 0 {
                return Ok(false);
            }
            line.before.clear();
            line.after.clear();
            size = base + wire_bytes(&line);
            if size > TEXT_BUDGET {
                return Err(SearchError::TooLarge);
            }
        }
        if let Some(group) = group {
            self.page.files.push(group);
        }
        self.page
            .files
            .last_mut()
            .expect("group added")
            .matches
            .push(line);
        self.used = size;
        self.page.returned_matches += 1;
        Ok(true)
    }

    pub fn finish(mut self, next: Option<String>) -> Page {
        self.page.has_more = next.is_some();
        self.page.next_cursor = next;
        debug_assert!(wire_bytes(&self.page) <= TEXT_BUDGET);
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
