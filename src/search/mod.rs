//! Bounded, literal source search. No knowledge of stdio or the filesystem.
pub(crate) mod cursor;
mod lines;
mod page;
pub(crate) mod read;

use crate::{
    config::{Config, pattern_matcher},
    index::{Filter, Snapshot},
};
use cursor::{Cursor, Cursors};
use globset::GlobMatcher;
use lines::Matcher;
use page::PageBuilder;
pub use page::{FileHits, Line, Page};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use thiserror::Error;

pub const DEFAULT_LIMIT: usize = 10;
pub const DEFAULT_PER_FILE: usize = 2;
pub const MAX_LIMIT: usize = 50;
pub const MAX_CONTEXT: usize = 3;
pub const MAX_QUERY: usize = 256;
pub const MAX_PATH: usize = 1024;

#[derive(Debug, Clone, Deserialize, Serialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchRequest {
    pub query: String,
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
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_file: Option<usize>,
    #[serde(default)]
    pub context_lines: usize,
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
            case_sensitive: true,
            whole_word: false,
            root: None,
            file: None,
            file_pattern: None,
            limit: DEFAULT_LIMIT,
            per_file: None,
            context_lines: 0,
            cursor: None,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), SearchError> {
        if self.query.trim().is_empty()
            || self.query.contains(['\r', '\n', '\0'])
            || self.query.len() > MAX_QUERY
        {
            return Err(SearchError::Invalid(
                "query must be a non-blank single line of at most 256 UTF-8 bytes",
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
        .ok_or(SearchError::Invalid(
            "unknown root; see tools/list for configured root names",
        ))
}

#[derive(Debug, Error)]
pub enum SearchError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Invalid or stale cursor. Restart with the same arguments and no cursor.")]
    Cursor,
    #[error(
        "File is not in this index snapshot. Check the root and path returned by search_source."
    )]
    NotIndexed,
    #[error("Ambiguous file name. Use the exact spelling returned by search_source.")]
    Ambiguous,
    #[error("Index generation changed. Search again before reading.")]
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

struct Scope {
    root: Option<usize>,
    file: Option<String>,
    glob: Option<GlobMatcher>,
}

impl Scope {
    fn new(config: &Config, request: &SearchRequest) -> Result<Self, SearchError> {
        let root = request
            .root
            .as_ref()
            .map(|name| root_id(config, name))
            .transpose()?;
        let file = request.file.as_ref().map(|s| s.replace('\\', "/"));
        let glob = request
            .file_pattern
            .as_ref()
            .map(|p| pattern_matcher(p))
            .transpose()
            .map_err(|_| SearchError::Invalid("invalid filePattern glob"))?;
        Ok(Self { root, file, glob })
    }

    fn includes_path(&self, path: &str) -> bool {
        self.file
            .as_ref()
            .is_none_or(|f| f.eq_ignore_ascii_case(path))
            && self.glob.as_ref().is_none_or(|g| g.is_match(path))
    }
}

/// Search in rounds: take at most per_file hits from each matching file. The
/// cursor bookmarks the first unreturned hit plus any known overflow. Later
/// rounds replay immutable matches, avoiding unbounded per-client result sets.
pub(crate) fn run(
    snapshot: &Snapshot,
    config: &Config,
    cursors: &Cursors,
    mut request: SearchRequest,
    budget: &Budget<'_>,
) -> Result<Page, SearchError> {
    budget.check()?;
    let scope = Scope::new(config, &request)?;
    let token = request.cursor.take();
    let binding = cursors.binding(&request, snapshot.stats.generation);
    let position = cursors.parse(token.as_deref(), binding)?;
    let mut overflow = position.overflow;
    let per_file = request.per_file.unwrap_or(if request.file.is_some() {
        request.limit
    } else {
        DEFAULT_PER_FILE
    });
    let filter = Filter::new(&request.query);
    let matcher = Matcher::new(&request);
    let mut output = PageBuilder::new(&snapshot.stats, request.limit);
    let skip = position.round * per_file;

    for (si, segment) in snapshot.segments.iter().enumerate().skip(position.segment) {
        budget.check()?;
        if scope.root.is_some_and(|r| r != segment.root()) {
            continue;
        }
        let start = if si == position.segment {
            position.file
        } else {
            0
        };
        for id in segment.candidates(&filter, start) {
            let doc = &segment.docs[id];
            budget.check()?;
            if !scope.includes_path(&doc.key.path) {
                continue;
            }
            let mut lines = matcher.lines(&doc.text);
            let mut seen = 0;
            let within = if si == position.segment && id == position.file {
                position.within
            } else {
                0
            };
            while let Some(hit) = lines.next_hit(budget)? {
                if seen < skip + within {
                    seen += 1;
                    continue;
                }
                if seen == skip + per_file {
                    overflow = true;
                    break;
                }
                let root = &config.roots[doc.key.root].name;
                if !output.push(root, &doc.key.path, hit, request.context_lines)? {
                    let next = Cursor {
                        segment: si,
                        file: id,
                        within: seen - skip,
                        round: position.round,
                        overflow,
                    };
                    return Ok(output.finish(Some(cursors.encode(next, binding))));
                }
                seen += 1;
            }
        }
    }
    budget.check()?;
    let next = overflow.then(|| {
        cursors.encode(
            Cursor {
                round: position.round + 1,
                ..Cursor::default()
            },
            binding,
        )
    });
    Ok(output.finish(next))
}
