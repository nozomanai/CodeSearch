//! Bounded, literal source search. No knowledge of stdio or the filesystem.
pub(crate) mod cursor;
mod extensions;
pub(crate) mod files;
pub(crate) mod info;
mod lines;
mod page;
pub(crate) mod read;

use crate::{
    config::{Config, pattern_matcher},
    index::{Candidates, Filter, Snapshot},
};
use cursor::{Cursor, Cursors};
use extensions::FileExtension;
use globset::GlobMatcher;
use lines::Matcher;
use page::PageBuilder;
pub(crate) use page::fitting_strings;
pub use page::{Block, BlockHit, FileHits, Line, Page, ResponseBudget, ScopeStatus};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use thiserror::Error;

pub const DEFAULT_LIMIT: usize = 10;
pub const DEFAULT_PER_FILE: usize = 2;
pub const MAX_LIMIT: usize = 50;
pub const MAX_CONTEXT: usize = 3;
pub const MAX_QUERY: usize = 256;
pub const MAX_QUERIES: usize = 8;
pub const MAX_PATH: usize = 1024;
const MAX_EXTRA_SCAN: Duration = Duration::from_millis(25);

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Hash, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum SearchFormat {
    #[default]
    Matches,
    Blocks,
}

impl SearchFormat {
    fn is_default(&self) -> bool {
        *self == Self::Matches
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchRequest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries: Vec<String>,
    #[serde(default = "yes")]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_pattern: Option<String>,
    /// Inclusive, one-based bounds. Supply both for a unique root + file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    /// Reject any snapshot other than this generation, even for broad searches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Complete MCP response size including framing. Defaults to 4096 bytes.
    #[serde(default, skip_serializing_if = "ResponseBudget::is_default")]
    pub max_response_bytes: ResponseBudget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_file: Option<usize>,
    #[serde(default)]
    pub context_lines: usize,
    #[serde(default, skip_serializing_if = "SearchFormat::is_default")]
    pub format: SearchFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

fn yes() -> bool {
    true
}
fn default_limit() -> usize {
    DEFAULT_LIMIT
}

impl SearchRequest {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            queries: Vec::new(),
            case_sensitive: true,
            whole_word: false,
            root: None,
            file: None,
            file_pattern: None,
            start_line: None,
            end_line: None,
            expected_generation: None,
            limit: DEFAULT_LIMIT,
            max_response_bytes: ResponseBudget::DEFAULT,
            per_file: None,
            context_lines: 0,
            format: SearchFormat::default(),
            cursor: None,
        }
    }

    /// Search the union of these literals. IDs in the response are one-based.
    pub fn any(queries: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            queries: queries.into_iter().map(Into::into).collect(),
            ..Self::new("")
        }
    }

    fn terms(&self) -> &[String] {
        if self.queries.is_empty() {
            std::slice::from_ref(&self.query)
        } else {
            &self.queries
        }
    }

    pub(crate) fn validate(&self) -> Result<(), SearchError> {
        if self.query.is_empty() == self.queries.is_empty() {
            return Err(SearchError::Invalid(
                "provide exactly one of query or queries",
            ));
        }
        if self.queries.len() > MAX_QUERIES {
            return Err(SearchError::Invalid("queries must contain 1..8 literals"));
        }
        if self
            .terms()
            .iter()
            .any(|q| q.trim().is_empty() || q.contains(['\r', '\n', '\0']) || q.len() > MAX_QUERY)
        {
            return Err(SearchError::Invalid(
                "each query must be a non-blank single line of at most 256 UTF-8 bytes",
            ));
        }
        if !(1..=MAX_LIMIT).contains(&self.limit)
            || self.per_file.is_some_and(|n| !(1..=MAX_LIMIT).contains(&n))
        {
            return Err(SearchError::Invalid("limit and perFile must be 1..50"));
        }
        if self.context_lines > MAX_CONTEXT {
            return Err(SearchError::Invalid("contextLines must be 0..3"));
        }
        if self.file.is_some() && self.file_pattern.is_some() {
            return Err(SearchError::Invalid(
                "choose only one of file or filePattern",
            ));
        }
        match (self.start_line, self.end_line) {
            (None, None) => {}
            (Some(start), Some(end)) if self.root.is_some() && self.file.is_some() => {
                validate_lines(start, end)?;
            }
            _ => {
                return Err(SearchError::Invalid(
                    "a line range requires root, file, startLine and endLine",
                ));
            }
        }
        validate_generation(self.expected_generation)?;
        for p in [&self.file, &self.file_pattern, &self.root]
            .into_iter()
            .flatten()
        {
            validate_path(p)?;
        }
        if self
            .cursor
            .as_ref()
            .is_some_and(|s| s.len() > cursor::MAX_CURSOR)
        {
            return Err(SearchError::Cursor);
        }
        Ok(())
    }
}

fn validate_lines(start: usize, end: usize) -> Result<(), SearchError> {
    if start == 0 || end < start {
        return Err(SearchError::Invalid("require 1 <= startLine <= endLine"));
    }
    Ok(())
}

fn validate_generation(expected: Option<u64>) -> Result<(), SearchError> {
    if expected == Some(0) {
        return Err(SearchError::Invalid("expectedGeneration must be positive"));
    }
    Ok(())
}

fn check_generation(expected: Option<u64>, actual: u64) -> Result<(), SearchError> {
    if expected.is_some_and(|g| g != actual) {
        return Err(SearchError::StaleGeneration);
    }
    Ok(())
}

fn validate_path(p: &str) -> Result<(), SearchError> {
    if p.trim().is_empty() || p.len() > MAX_PATH || p.contains(['\r', '\n', '\0']) {
        return Err(SearchError::Invalid("invalid path or root name"));
    }
    Ok(())
}

fn root_id(config: &Config, name: &str) -> Result<usize, SearchError> {
    config
        .roots
        .iter()
        .position(|r| r.name.eq_ignore_ascii_case(name))
        .ok_or(SearchError::UnknownRoot)
}

#[derive(Debug, Error)]
pub enum SearchError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Unknown root. Retry with a configured root alias.")]
    UnknownRoot,
    #[error("Invalid or stale cursor. Restart with the same arguments and no cursor.")]
    Cursor,
    #[error(
        "File is not in this index snapshot. Check the root and path returned by search_source."
    )]
    NotIndexed,
    #[error("Ambiguous file name. Search without a line range to inspect matching paths.")]
    Ambiguous,
    #[error("Index generation changed. Search again to refresh paths and line numbers.")]
    StaleGeneration,
    #[error("Request cancelled.")]
    Cancelled,
    #[error(
        "Search timed out. Narrow the root, filePattern or query and retry. No complete result was produced."
    )]
    Timeout,
    #[error("Index is still building. Retry shortly. This is not a zero-match result.")]
    Building,
    #[error("Index writer unavailable. See server stderr and restart.")]
    Unavailable,
    #[error("No active index. Add a directory or start indexing in the CodeSearch panel.")]
    Inactive,
    #[error("One result cannot fit the response budget. Shorten the path or query.")]
    TooLarge,
}

pub(crate) struct Budget<'a> {
    pub cancelled: &'a AtomicBool,
    pub deadline: Instant,
}

impl Budget<'_> {
    pub fn check(&self) -> Result<(), SearchError> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(SearchError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(SearchError::Timeout)
        } else {
            Ok(())
        }
    }
}

/// Resolve paths before applying any content filter. Keep the original
/// (segment, document) order so same-name files paginate like any other search.
fn file_locations(
    snapshot: &Snapshot,
    root: Option<usize>,
    path: &str,
    budget: &Budget<'_>,
) -> Result<Vec<(usize, usize)>, SearchError> {
    let folded = path.to_ascii_lowercase();
    let mut files = Vec::new();
    for (si, segment) in snapshot.segments.iter().enumerate() {
        budget.check()?;
        if root.is_none_or(|r| r == segment.root()) {
            files.extend(
                segment
                    .path_ids(&folded)
                    .iter()
                    .map(|&id| (si, usize::from(id))),
            );
        }
    }
    Ok(files)
}

enum Scope {
    File(Vec<(usize, usize)>),
    Broad(PathScope),
}

struct PathScope {
    root: Option<usize>,
    glob: Option<GlobMatcher>,
}

impl PathScope {
    fn new(root: Option<usize>, pattern: Option<&str>) -> Result<Self, SearchError> {
        let glob = pattern
            .map(pattern_matcher)
            .transpose()
            .map_err(|_| SearchError::Invalid("invalid filePattern glob"))?;
        Ok(Self { root, glob })
    }

    /// With no content filters, enumerate every indexed path in search order.
    fn visit(
        &self,
        snapshot: &Snapshot,
        position: Cursor,
        filters: Option<&[Filter]>,
        budget: &Budget<'_>,
        mut visit: impl FnMut(usize, usize) -> Result<Option<Cursor>, SearchError>,
    ) -> Result<Option<Cursor>, SearchError> {
        for (si, segment) in snapshot.segments.iter().enumerate().skip(position.segment) {
            budget.check()?;
            if self.root.is_some_and(|r| r != segment.root()) {
                continue;
            }
            let from = if si == position.segment {
                position.file
            } else {
                0
            };
            let candidates = match filters {
                Some(filters) => segment.candidates_any(filters, from),
                None => Candidates::All(from..segment.docs.len()),
            };
            for id in candidates {
                budget.check()?;
                if self
                    .glob
                    .as_ref()
                    .is_some_and(|g| !g.is_match(segment.docs[id].key.path.as_ref()))
                {
                    continue;
                }
                if let Some(next) = visit(si, id)? {
                    return Ok(Some(next));
                }
            }
        }
        Ok(None)
    }
}

impl Scope {
    fn new(
        snapshot: &Snapshot,
        config: &Config,
        request: &SearchRequest,
        budget: &Budget<'_>,
    ) -> Result<Self, SearchError> {
        let root = request
            .root
            .as_ref()
            .map(|name| root_id(config, name))
            .transpose()?;
        if let Some(file) = &request.file {
            return file_locations(snapshot, root, &file.replace('\\', "/"), budget)
                .map(Self::File);
        }
        PathScope::new(root, request.file_pattern.as_deref()).map(Self::Broad)
    }

    fn status(&self) -> Option<ScopeStatus> {
        match self {
            Self::Broad(_) => None,
            Self::File(files) => Some(match files.len() {
                0 => ScopeStatus::NotInIndex,
                1 => ScopeStatus::Indexed,
                _ => ScopeStatus::Ambiguous,
            }),
        }
    }
}

/// At most one lookahead per file that contributed a hit on this page.
/// Keep the matcher state only for the duration of this request.
struct Pending<'a> {
    segment: usize,
    id: usize,
    hit: lines::Hit<'a>,
    lines: lines::Lines<'a>,
    extension: FileExtension,
}

struct Scan<'a> {
    snapshot: &'a Snapshot,
    config: &'a Config,
    scope: Scope,
    window: Option<lines::LineWindow>,
    filters: Vec<Filter>,
    matcher: Matcher,
    per_file: usize,
    response_budget: ResponseBudget,
}

enum RoundEnd {
    Done,
    Full(Cursor),
    More(Cursor),
}

impl Scan<'_> {
    fn new<'a>(
        snapshot: &'a Snapshot,
        config: &'a Config,
        request: &SearchRequest,
        budget: &Budget<'_>,
    ) -> Result<Scan<'a>, SearchError> {
        let scope = Scope::new(snapshot, config, request, budget)?;
        // Validate the start even when the postings rule out every query term.
        let window = match (&scope, request.start_line.zip(request.end_line)) {
            (Scope::File(files), Some((start, end))) => match files.as_slice() {
                [] => None,
                &[(si, id)] => {
                    let doc = &snapshot.segments[si].docs[id];
                    Some(lines::LineWindow::new(&doc.text, start, end, budget)?)
                }
                _ => return Err(SearchError::Ambiguous),
            },
            _ => None,
        };
        Ok(Scan {
            snapshot,
            config,
            scope,
            window,
            filters: request.terms().iter().map(|q| Filter::new(q)).collect(),
            matcher: Matcher::new(request),
            response_budget: request.max_response_bytes,
            per_file: request.per_file.unwrap_or(if request.file.is_some() {
                request.limit
            } else {
                DEFAULT_PER_FILE
            }),
        })
    }

    fn visit_candidates(
        &self,
        position: Cursor,
        budget: &Budget<'_>,
        mut visit: impl FnMut(usize, usize) -> Result<Option<Cursor>, SearchError>,
    ) -> Result<Option<Cursor>, SearchError> {
        match &self.scope {
            Scope::File(files) => {
                let start = (position.segment, position.file);
                let first = files.partition_point(|&location| location < start);
                for &(si, id) in &files[first..] {
                    budget.check()?;
                    let segment = &self.snapshot.segments[si];
                    if self.filters.iter().any(|f| segment.is_candidate(f, id))
                        && let Some(next) = visit(si, id)?
                    {
                        return Ok(Some(next));
                    }
                }
            }
            Scope::Broad(scope) => {
                return scope.visit(self.snapshot, position, Some(&self.filters), budget, visit);
            }
        }
        Ok(None)
    }

    fn round<'a>(
        &'a self,
        position: Cursor,
        active: &mut Vec<Pending<'a>>,
        output: &mut PageBuilder,
        budget: &Budget<'_>,
    ) -> Result<RoundEnd, SearchError> {
        let mut pending = Vec::new();
        let mut take =
            |mut file: Pending<'a>, mut within: usize| -> Result<Option<Cursor>, SearchError> {
                let doc = &self.snapshot.segments[file.segment].docs[file.id];
                let root = &self.config.roots[doc.key.root].name;
                loop {
                    budget.check()?;
                    if !output.push(root, &doc.key.path, file.hit, &mut file.extension, budget)? {
                        return Ok(Some(Cursor {
                            segment: file.segment,
                            file: file.id,
                            within,
                            round: position.round,
                            overflow: position.overflow || !pending.is_empty(),
                        }));
                    }
                    let Some(hit) = file.lines.next_hit(budget)? else {
                        break;
                    };
                    file.hit = hit;
                    within += 1;
                    if within == self.per_file {
                        pending.push(file);
                        break;
                    }
                }
                Ok(None)
            };

        if active.is_empty() {
            let skip = position.round * self.per_file;
            let next = self.visit_candidates(position, budget, |si, id| {
                let doc = &self.snapshot.segments[si].docs[id];
                let within = if si == position.segment && id == position.file {
                    position.within
                } else {
                    0
                };
                let mut lines = self.matcher.lines(&doc.text, self.window);
                for _ in 0..skip + within {
                    if lines.next_hit(budget)?.is_none() {
                        return Ok(None);
                    }
                }
                let Some(hit) = lines.next_hit(budget)? else {
                    return Ok(None);
                };
                take(
                    Pending {
                        segment: si,
                        id,
                        lines,
                        hit,
                        extension: FileExtension::for_path(&doc.key.path, self.response_budget),
                    },
                    within,
                )
            })?;
            if let Some(next) = next {
                return Ok(RoundEnd::Full(next));
            }
        } else {
            for file in active.drain(..) {
                if let Some(next) = take(file, 0)? {
                    return Ok(RoundEnd::Full(next));
                }
            }
        }

        let mut next = Cursor {
            round: position.round + 1,
            ..Cursor::default()
        };
        if position.overflow {
            // A previous page saw overflow before our starting file. Its
            // iterators are gone, so reconstruct the next round from the index.
            active.clear();
        } else if let Some(first) = pending.first() {
            next.segment = first.segment;
            next.file = first.id;
            *active = pending;
        } else {
            return Ok(RoundEnd::Done);
        }
        Ok(RoundEnd::More(next))
    }

    fn fill(
        &self,
        mut position: Cursor,
        output: &mut PageBuilder,
        budget: &Budget<'_>,
        extra: Duration,
    ) -> Result<Option<Cursor>, SearchError> {
        let mut active = Vec::new();
        let mut fallback = None;
        let mut scan_budget = Budget {
            cancelled: budget.cancelled,
            deadline: budget.deadline,
        };
        loop {
            match self.round(position, &mut active, output, &scan_budget) {
                Ok(RoundEnd::Done) => return Ok(None),
                Ok(RoundEnd::Full(cursor)) => return Ok(Some(cursor)),
                Ok(RoundEnd::More(cursor)) => {
                    if output.full() {
                        return Ok(Some(cursor));
                    }
                    // Optional rounds share one time allowance. On a slow replay
                    // restore both the first complete round and its exact cursor.
                    if fallback.is_none() {
                        let now = Instant::now();
                        let remaining = budget.deadline.saturating_duration_since(now);
                        scan_budget.deadline = now + (remaining / 2).min(extra);
                        fallback = Some((output.clone(), cursor));
                    }
                    position = cursor;
                }
                Err(SearchError::Timeout) => {
                    let (first, cursor) = fallback.ok_or(SearchError::Timeout)?;
                    *output = first;
                    return Ok(Some(cursor));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub(crate) fn run(
    snapshot: &Snapshot,
    config: &Config,
    cursors: &Cursors,
    mut request: SearchRequest,
    budget: &Budget<'_>,
) -> Result<Page, SearchError> {
    budget.check()?;
    check_generation(request.expected_generation, snapshot.stats.generation)?;
    let token = request.cursor.take();
    let binding = cursors.binding(&request, snapshot.stats.generation);
    let position = cursors.parse(token.as_deref(), binding)?;
    let scan = Scan::new(snapshot, config, &request, budget)?;
    let mut output = PageBuilder::new(&snapshot.stats, &request, scan.scope.status());
    let next = scan.fill(position, &mut output, budget, MAX_EXTRA_SCAN)?;
    budget.check()?;
    Ok(output.finish(next.map(|cursor| cursors.encode(cursor, binding))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        service::Progress,
        source::{Document, Key},
    };
    use std::sync::Arc;

    #[test]
    fn a_line_range_rejects_folded_path_collisions_even_with_an_exact_spelling() {
        // Model a case-sensitive filesystem on every platform.
        let docs = ["File.h", "file.h"].map(|path| {
            Arc::new(Document {
                key: Key::new(0, false, path),
                text: "hit".into(),
            })
        });
        let snapshot =
            Snapshot::build(&docs, Default::default(), false, None, &Progress::default()).unwrap();
        let config = Config::new(vec![], vec![]).unwrap();
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let cursors = Cursors::default();
        let mut q = SearchRequest::new("hit");
        q.root = Some(config.roots[0].name.clone());
        q.file = Some("File.h".into());
        let page = run(&snapshot, &config, &cursors, q.clone(), &budget).unwrap();
        assert_eq!(page.scope_status, Some(ScopeStatus::Ambiguous));
        assert_eq!(page.returned_matches, 2);
        q.start_line = Some(1);
        q.end_line = Some(1);
        assert!(matches!(
            run(&snapshot, &config, &cursors, q, &budget),
            Err(SearchError::Ambiguous)
        ));
    }

    #[test]
    fn expired_extra_budget_returns_the_completed_round_and_resumes_in_order() {
        let docs = ["a.h", "b.h"].map(|path| {
            Arc::new(Document {
                key: Key::new(0, false, path),
                text: "hit\nhit\nhit\n".into(),
            })
        });
        let snapshot =
            Snapshot::build(&docs, Default::default(), false, None, &Progress::default()).unwrap();
        let config = Config::new(vec![], vec![]).unwrap();
        let q = SearchRequest::new("hit");
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let scan = Scan::new(&snapshot, &config, &q, &budget).unwrap();
        let mut first = PageBuilder::new(&snapshot.stats, &q, scan.scope.status());
        let next = scan
            .fill(Cursor::default(), &mut first, &budget, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert_eq!(first.finish(None).returned_matches, 4);
        let mut last = PageBuilder::new(&snapshot.stats, &q, scan.scope.status());
        assert!(
            scan.fill(next, &mut last, &budget, MAX_EXTRA_SCAN)
                .unwrap()
                .is_none()
        );
        let page = last.finish(None);
        assert_eq!(page.returned_matches, 2);
        assert_eq!(page.files[0].matches[0].line, 3);
        assert_eq!(page.files[1].matches[0].line, 3);
    }
}
