//! Range reads operate entirely on the existing sorted snapshot.
pub(crate) mod ranges;

use super::{
    Budget, ResponseBudget, SearchError,
    cursor::{self, Cursors},
    file_locations,
    page::{BOOKMARK_RESERVE, wire_bytes},
    root_id, validate_path,
};
use crate::{
    Config, Coverage,
    index::Snapshot,
    source::{Document, Key},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReadRequest {
    root: String,
    file: String,
    start_line: usize,
    end_line: usize,
    expected_generation: Option<u64>,
    #[serde(default)]
    pub(crate) max_response_bytes: ResponseBudget,
    cursor: Option<String>,
}

impl ReadRequest {
    pub fn validate(&self) -> Result<(), SearchError> {
        validate_read(&self.root, self.expected_generation, self.cursor.as_deref())?;
        validate_range(&self.file, self.start_line, self.end_line)
    }
}

fn validate_read(
    root: &str,
    generation: Option<u64>,
    token: Option<&str>,
) -> Result<(), SearchError> {
    validate_path(root)?;
    if generation == Some(0) {
        return Err(SearchError::Invalid("expectedGeneration must be positive"));
    }
    if token.is_some_and(|c| c.len() > cursor::MAX_CURSOR) {
        return Err(SearchError::Cursor);
    }
    Ok(())
}

fn validate_range(file: &str, start: usize, end: usize) -> Result<(), SearchError> {
    validate_path(file)?;
    if start == 0 || end < start {
        return Err(SearchError::Invalid("require 1 <= startLine <= endLine"));
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadPage {
    generation: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Coverage>,
    root: String,
    #[serde(flatten)]
    fragment: Fragment,
    eof: bool,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fragment {
    path: String,
    start_line: usize,
    end_line: usize,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    partial_line: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_byte: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_byte: Option<usize>,
}

fn find<'a>(
    snapshot: &'a Snapshot,
    config: &Config,
    root: usize,
    file: &str,
    budget: &Budget<'_>,
) -> Result<&'a Document, SearchError> {
    let key = Key::new(root, config.roots[root].engine, &file.replace('\\', "/"));
    let segments = &snapshot.segments;
    let i = segments.partition_point(|s| s.docs.last().unwrap().key < key);
    if let Some(segment) = segments.get(i)
        && let Ok(j) = segment.docs.binary_search_by(|d| d.key.cmp(&key))
    {
        return Ok(&segment.docs[j]);
    }
    // Without the original spelling, only a unique folded match is safe to read.
    match file_locations(snapshot, Some(key.root), &key.path, budget)?.as_slice() {
        [] => Err(SearchError::NotIndexed),
        &[(si, id)] => Ok(&segments[si].docs[id]),
        _ => Err(SearchError::Ambiguous),
    }
}

// No retained line table. The cursor points into the original (possibly CRLF) text.
#[derive(Clone, Copy, Hash)]
struct Position {
    line: usize,
    offset: usize,
    byte: usize,
}

// A page can end between ranges, before the next document has been located.
#[derive(Default, Hash)]
struct Bookmark {
    index: usize,
    position: Option<Position>,
}

impl Bookmark {
    fn encode(&self, cursors: &Cursors, binding: u64) -> String {
        let tag = cursors.binding(self, binding);
        match self.position {
            Some(p) => format!(
                "r.{:x}.{:x}.{:x}.{:x}.{tag:x}",
                self.index, p.line, p.offset, p.byte
            ),
            None => format!("r.{:x}.{tag:x}", self.index),
        }
    }

    fn parse(raw: Option<&str>, cursors: &Cursors, binding: u64) -> Result<Self, SearchError> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        let (fields, _) = raw.rsplit_once('.').ok_or(SearchError::Cursor)?;
        let mut parts = fields.split('.').skip(1);
        let field = |s: &str| usize::from_str_radix(s, 16).map_err(|_| SearchError::Cursor);
        let index = field(parts.next().ok_or(SearchError::Cursor)?)?;
        let position = match (parts.next(), parts.next(), parts.next()) {
            (Some(line), Some(offset), Some(byte)) => Some(Position {
                line: field(line)?,
                offset: field(offset)?,
                byte: field(byte)?,
            }),
            (None, None, None) => None,
            _ => return Err(SearchError::Cursor),
        };
        let bookmark = Self { index, position };
        if bookmark.encode(cursors, binding) != raw {
            return Err(SearchError::Cursor);
        }
        Ok(bookmark)
    }
}

impl Position {
    fn first(text: &str, line: usize, budget: &Budget<'_>) -> Result<Option<Self>, SearchError> {
        let mut skip = line - 1;
        let mut offset = 0;
        for block in text.as_bytes().chunks(64 * 1024) {
            if skip == 0 {
                break;
            }
            budget.check()?;
            let mut breaks = memchr::memchr_iter(b'\n', block);
            let count = breaks.clone().count();
            if count >= skip {
                offset += breaks.nth(skip - 1).unwrap() + 1;
                break;
            }
            skip -= count;
            offset += block.len();
        }
        Ok((offset < text.len()).then_some(Self {
            line,
            offset,
            byte: 0,
        }))
    }
}

impl Fragment {
    // Reserve the largest possible metadata before measuring available text space.
    fn new(doc: &Document, start: Position, end_line: usize) -> Self {
        Self {
            path: doc.key.path.to_string(),
            start_line: start.line,
            end_line,
            text: String::new(),
            partial_line: Some(false),
            start_byte: Some(start.byte),
            end_byte: Some(doc.text.len()),
        }
    }

    fn fill(
        &mut self,
        doc: &Document,
        start: Position,
        available: usize,
        allow_split: bool,
    ) -> Result<Position, SearchError> {
        let source = doc.text.get(start.offset..).ok_or(SearchError::Cursor)?;
        let next = advance(source, start, self.end_line, available, allow_split)?;
        self.text = doc.text[start.offset..next.offset].replace("\r\n", "\n");
        self.end_line = if next.byte == 0 {
            next.line - 1
        } else {
            next.line
        };
        if start.byte != 0 || next.byte != 0 {
            self.partial_line = Some(true);
            let body = self.text.strip_suffix('\n').unwrap_or(&self.text);
            self.end_byte = Some(start.byte + body.len());
        } else {
            self.start_byte = None;
            self.end_byte = None;
        }
        Ok(next)
    }
}

pub(crate) fn run(
    snapshot: &Snapshot,
    config: &Config,
    cursors: &Cursors,
    mut request: ReadRequest,
    budget: &Budget<'_>,
) -> Result<ReadPage, SearchError> {
    budget.check()?;
    let stats = &snapshot.stats;
    if request
        .expected_generation
        .is_some_and(|g| g != stats.generation)
    {
        return Err(SearchError::StaleGeneration);
    }
    let token = request.cursor.take();
    let binding = cursors.binding(&("read_source", &request), stats.generation);
    let resume = Bookmark::parse(token.as_deref(), cursors, binding)?;
    let root = root_id(config, &request.root)?;
    let doc = find(snapshot, config, root, &request.file, budget)?;
    let start = match resume.position {
        Some(pos) => pos,
        None => Position::first(&doc.text, request.start_line, budget)?.ok_or(
            SearchError::Invalid("startLine is past the end of the indexed file"),
        )?,
    };
    let mut page = ReadPage {
        generation: stats.generation,
        updating: true,
        coverage: (stats.coverage != Coverage::default()).then_some(stats.coverage),
        root: config.roots[root].name.clone(),
        fragment: Fragment::new(doc, start, request.end_line),
        eof: false,
        has_more: false,
        next_cursor: None,
    };
    let text_budget = request.max_response_bytes.text_bytes();
    let available = text_budget.saturating_sub(wire_bytes(&page) + BOOKMARK_RESERVE);
    let next = page.fragment.fill(doc, start, available, true)?;
    page.eof = next.offset == doc.text.len();
    page.has_more = !page.eof && next.line <= request.end_line;
    page.next_cursor = page.has_more.then(|| {
        Bookmark {
            index: 0,
            position: Some(next),
        }
        .encode(cursors, binding)
    });
    debug_assert!(wire_bytes(&page) <= text_budget);
    Ok(page)
}

/// Advance in original bytes while charging for the LF-normalized wire text.
/// Inspect at most one page of input, even for a single enormous line.
fn advance(
    source: &str,
    mut pos: Position,
    end_line: usize,
    mut left: usize,
    allow_split: bool,
) -> Result<Position, SearchError> {
    let empty = wire_bytes(&"");
    let cost = |s: &str| wire_bytes(&s) - empty;
    let lf = cost("\n");
    let start = pos.offset;
    // Each source byte costs at least one wire byte, even after normalizing CRLF.
    // Look ahead for a CRLF so we can keep it with the last character.
    let prefix = &source[..source.ceil_char_boundary((left + 2).min(source.len()))];
    for raw in prefix.split_inclusive('\n') {
        if pos.line > end_line {
            break;
        }
        let (body, ending) = match raw.strip_suffix('\n') {
            Some(s) => (s.strip_suffix('\r').unwrap_or(s), lf),
            None => (raw, 0),
        };
        let complete = raw.ends_with('\n') || prefix.len() == source.len();
        let size = cost(body) + ending;
        if !complete || size > left {
            if pos.offset != start {
                break;
            }
            // Try a fresh page before splitting the first line of a new range.
            if !allow_split {
                return Err(SearchError::TooLarge);
            }
            // Keep the last character with its line ending, even if only
            // the newline exceeded the budget. Never split a CRLF.
            let mut lo = 0;
            let mut hi = body.len();
            while lo + 1 < hi {
                let mid = (lo + hi) / 2;
                if cost(&body[..body.floor_char_boundary(mid)]) <= left {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let n = body.floor_char_boundary(lo);
            if n == 0 {
                return Err(SearchError::TooLarge);
            }
            pos.offset += n;
            pos.byte += n;
            break;
        }
        left -= size;
        pos.offset += raw.len();
        pos.line += 1;
        if pos.byte != 0 {
            pos.byte = 0;
            break;
        }
    }
    Ok(pos)
}
