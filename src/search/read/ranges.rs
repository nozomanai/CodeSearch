//! Ordered reads sharing one snapshot, deadline and response budget.
use super::{
    BOOKMARK_RESERVE, Bookmark, Budget, Config, Coverage, Cursors, Document, Fragment, Position,
    ResponseBudget, SearchError, Snapshot, find, root_id, validate_range, validate_read,
    wire_bytes,
};
use serde::{Deserialize, Serialize};

pub(crate) const MAX_RANGES: usize = 8;

#[derive(Deserialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Range {
    file: String,
    start_line: usize,
    end_line: usize,
}

#[derive(Deserialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RangesRequest {
    root: String,
    ranges: Vec<Range>,
    expected_generation: Option<u64>,
    #[serde(default)]
    pub(crate) max_response_bytes: ResponseBudget,
    cursor: Option<String>,
}

impl RangesRequest {
    pub fn validate(&self) -> Result<(), SearchError> {
        validate_read(&self.root, self.expected_generation, self.cursor.as_deref())?;
        if !(1..=MAX_RANGES).contains(&self.ranges.len()) {
            return Err(SearchError::Invalid("ranges must contain 1..8 ranges"));
        }
        for range in &self.ranges {
            validate_range(&range.file, range.start_line, range.end_line)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RangesPage {
    generation: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Coverage>,
    root: String,
    parts: Vec<Part>,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourcePart {
    range_id: usize,
    range_complete: bool,
    #[serde(flatten)]
    fragment: Fragment,
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Part {
    Source(SourcePart),
    Error {
        range_id: usize,
        range_complete: bool,
        error: &'static str,
    },
}

impl Part {
    fn error(range_id: usize, error: &'static str) -> Self {
        Self::Error {
            range_id,
            range_complete: true,
            error,
        }
    }

    fn read(
        doc: Result<&Document, SearchError>,
        range: &Range,
        bookmark: &mut Bookmark,
        available: usize,
        empty_page: bool,
        budget: &Budget<'_>,
    ) -> Result<Self, SearchError> {
        let range_id = bookmark.index + 1;
        let doc = match doc {
            Ok(doc) => doc,
            Err(SearchError::NotIndexed) => return Ok(Self::error(range_id, "not_in_index")),
            Err(SearchError::Ambiguous) => return Ok(Self::error(range_id, "ambiguous")),
            Err(e) => return Err(e),
        };
        let start = match bookmark.position {
            Some(pos) => pos,
            None => {
                let Some(pos) = Position::first(&doc.text, range.start_line, budget)? else {
                    return Ok(Self::error(range_id, "out_of_range"));
                };
                pos
            }
        };
        // Keep the located offset even if the first line must wait for the next page.
        bookmark.position = Some(start);
        let mut part = SourcePart {
            range_id,
            range_complete: false,
            fragment: Fragment::new(doc, start, range.end_line),
        };
        let space = available.saturating_sub(wire_bytes(&part));
        let next = part.fragment.fill(doc, start, space, empty_page)?;
        if part.fragment.partial_line == Some(false) {
            part.fragment.partial_line = None;
        }
        part.range_complete = next.offset == doc.text.len() || next.line > range.end_line;
        bookmark.position = Some(next);
        Ok(Self::Source(part))
    }
}

pub(crate) fn run(
    snapshot: &Snapshot,
    config: &Config,
    cursors: &Cursors,
    mut request: RangesRequest,
    budget: &Budget<'_>,
) -> Result<RangesPage, SearchError> {
    budget.check()?;
    let stats = &snapshot.stats;
    if request
        .expected_generation
        .is_some_and(|g| g != stats.generation)
    {
        return Err(SearchError::StaleGeneration);
    }
    let token = request.cursor.take();
    let binding = cursors.binding(&("read_ranges", &request), stats.generation);
    let mut bookmark = Bookmark::parse(token.as_deref(), cursors, binding)?;
    let root = root_id(config, &request.root)?;
    let mut page = RangesPage {
        generation: stats.generation,
        updating: true,
        coverage: (stats.coverage != Coverage::default()).then_some(stats.coverage),
        root: config.roots[root].name.clone(),
        parts: Vec::new(),
        has_more: false,
        next_cursor: None,
    };
    let text_budget = request.max_response_bytes.text_bytes();
    let mut left = text_budget.saturating_sub(wire_bytes(&page) + BOOKMARK_RESERVE);
    while let Some(range) = request.ranges.get(bookmark.index) {
        budget.check()?;
        let doc = find(snapshot, config, root, &range.file, budget);
        let part = match Part::read(
            doc,
            range,
            &mut bookmark,
            left,
            page.parts.is_empty(),
            budget,
        ) {
            Ok(part) => part,
            Err(SearchError::TooLarge) if !page.parts.is_empty() => break,
            Err(e) => return Err(e),
        };
        // The two outer quotes in wire_bytes cover the comma between parts.
        let size = wire_bytes(&part);
        if size > left {
            if page.parts.is_empty() {
                return Err(SearchError::TooLarge);
            }
            break;
        }
        left -= size;
        let incomplete = matches!(&part, Part::Source(p) if !p.range_complete);
        page.parts.push(part);
        if incomplete {
            break;
        }
        bookmark.index += 1;
        bookmark.position = None;
    }
    page.has_more = bookmark.index < request.ranges.len();
    page.next_cursor = page.has_more.then(|| bookmark.encode(cursors, binding));
    debug_assert!(wire_bytes(&page) <= text_budget);
    Ok(page)
}
