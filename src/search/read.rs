//! Range reads operate entirely on the existing sorted snapshot.
use super::{
    Budget, SearchError,
    cursor::{self, Cursors},
    page::{BOOKMARK_RESERVE, TEXT_BUDGET, wire_bytes},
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
    cursor: Option<String>,
}

impl ReadRequest {
    pub fn validate(&self) -> Result<(), SearchError> {
        validate_path(&self.root)?;
        validate_path(&self.file)?;
        if self.start_line == 0
            || self.end_line < self.start_line
            || self.expected_generation == Some(0)
        {
            return Err(SearchError::Invalid(
                "require 1 <= startLine <= endLine and a positive expectedGeneration if specified",
            ));
        }
        if self
            .cursor
            .as_ref()
            .is_some_and(|c| c.len() > cursor::MAX_CURSOR)
        {
            return Err(SearchError::Cursor);
        }
        Ok(())
    }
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
    path: String,
    start_line: usize,
    end_line: usize,
    text: String,
    partial_line: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_byte: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_byte: Option<usize>,
    eof: bool,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

fn find<'a>(
    snapshot: &'a Snapshot,
    key: &Key,
    budget: &Budget<'_>,
) -> Result<&'a Document, SearchError> {
    let segments = &snapshot.segments;
    let i = segments.partition_point(|s| &s.docs.last().unwrap().key < key);
    if let Some(segment) = segments.get(i)
        && let Ok(j) = segment.docs.binary_search_by(|d| d.key.cmp(key))
    {
        return Ok(&segment.docs[j]);
    }
    // Raw path order is not ASCII-folded order. Prefer the exact spelling from
    // search_source, otherwise allow a unique folded match in this root/tier.
    let mut found = None;
    for s in segments
        .iter()
        .filter(|s| s.docs[0].key.group() == key.group())
    {
        budget.check()?;
        for doc in &s.docs {
            if doc.key.path.eq_ignore_ascii_case(&key.path) {
                if found.is_some() {
                    return Err(SearchError::Ambiguous);
                }
                found = Some(doc.as_ref());
            }
        }
    }
    found.ok_or(SearchError::NotIndexed)
}

// No retained line table. The cursor points into the original (possibly CRLF) text.
#[derive(Clone, Copy, Hash)]
struct Position {
    line: usize,
    offset: usize,
    byte: usize,
}

impl Position {
    fn encode(&self, cursors: &Cursors, binding: u64) -> String {
        format!(
            "r.{:x}.{:x}.{:x}.{:x}",
            self.line,
            self.offset,
            self.byte,
            cursors.binding(self, binding)
        )
    }

    fn parse(raw: &str, cursors: &Cursors, binding: u64) -> Result<Self, SearchError> {
        let mut parts = raw.split('.').skip(1);
        let mut field = || {
            usize::from_str_radix(parts.next().ok_or(SearchError::Cursor)?, 16)
                .map_err(|_| SearchError::Cursor)
        };
        let pos = Self {
            line: field()?,
            offset: field()?,
            byte: field()?,
        };
        if pos.encode(cursors, binding) != raw {
            return Err(SearchError::Cursor);
        }
        Ok(pos)
    }

    fn first(text: &str, line: usize, budget: &Budget<'_>) -> Result<Self, SearchError> {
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
        if offset >= text.len() {
            return Err(SearchError::Invalid(
                "startLine is past the end of the indexed file",
            ));
        }
        Ok(Self {
            line,
            offset,
            byte: 0,
        })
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
    let resume = token
        .map(|c| Position::parse(&c, cursors, binding))
        .transpose()?;
    let root = root_id(config, &request.root)?;
    let key = Key::new(
        root,
        config.roots[root].engine,
        &request.file.replace('\\', "/"),
    );
    let doc = find(snapshot, &key, budget)?;
    let start = match resume {
        Some(pos) => pos,
        None => Position::first(&doc.text, request.start_line, budget)?,
    };
    let mut page = ReadPage {
        generation: stats.generation,
        updating: true,
        coverage: (stats.coverage != Coverage::default()).then_some(stats.coverage),
        root: config.roots[root].name.clone(),
        path: doc.key.path.to_string(),
        start_line: start.line,
        end_line: request.end_line,
        text: String::new(),
        partial_line: false,
        start_byte: Some(start.byte),
        end_byte: Some(doc.text.len()),
        eof: false,
        has_more: false,
        next_cursor: None,
    };
    // Size the largest possible metadata (including updating and byte offsets)
    // before adding source. The service sets the real updating state afterwards.
    let available = TEXT_BUDGET.saturating_sub(wire_bytes(&page) + BOOKMARK_RESERVE);
    let source = doc.text.get(start.offset..).ok_or(SearchError::Cursor)?;
    let next = advance(source, start, request.end_line, available)?;
    page.text = doc.text[start.offset..next.offset].replace("\r\n", "\n");
    page.end_line = if next.byte == 0 {
        next.line - 1
    } else {
        next.line
    };
    page.partial_line = start.byte != 0 || next.byte != 0;
    if page.partial_line {
        // A partial line is always alone on its page, including its last fragment.
        let body = page.text.strip_suffix('\n').unwrap_or(&page.text);
        page.end_byte = Some(start.byte + body.len());
    } else {
        page.start_byte = None;
        page.end_byte = None;
    }
    page.eof = next.offset == doc.text.len();
    page.has_more = !page.eof && next.line <= request.end_line;
    page.next_cursor = page.has_more.then(|| next.encode(cursors, binding));
    debug_assert!(wire_bytes(&page) <= TEXT_BUDGET);
    Ok(page)
}

/// Advance in original bytes while charging for the LF-normalized wire text.
/// Inspect at most one page of input, even for a single enormous line.
fn advance(
    source: &str,
    mut pos: Position,
    end_line: usize,
    mut left: usize,
) -> Result<Position, SearchError> {
    let empty = wire_bytes(&"");
    let cost = |s: &str| wire_bytes(&s) - empty;
    let lf = cost("\n");
    let start = pos.offset;
    let prefix = &source[..source.floor_char_boundary(TEXT_BUDGET.min(source.len()))];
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
