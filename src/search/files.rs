//! List paths from one published root without consulting postings or source text.
use super::{
    Budget, MAX_LIMIT, PathScope, ResponseBudget, SearchError,
    cursor::{self, Cursor, Cursors},
    default_limit,
    page::{BOOKMARK_RESERVE, wire_bytes},
    root_id, validate_path,
};
use crate::{Config, index::Snapshot};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FilesRequest {
    root: String,
    file_pattern: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    cursor: Option<String>,
}

impl FilesRequest {
    pub fn validate(&self) -> Result<(), SearchError> {
        validate_path(&self.root)?;
        if let Some(pattern) = &self.file_pattern {
            validate_path(pattern)?;
        }
        if !(1..=MAX_LIMIT).contains(&self.limit) {
            return Err(SearchError::Invalid("limit must be 1..50"));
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilesPage {
    generation: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    root: String,
    paths: Vec<Arc<str>>,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

pub(crate) fn run(
    snapshot: &Snapshot,
    config: &Config,
    cursors: &Cursors,
    mut request: FilesRequest,
    budget: &Budget<'_>,
) -> Result<FilesPage, SearchError> {
    budget.check()?;
    let generation = snapshot.stats.generation;
    let token = request.cursor.take();
    let binding = cursors.binding(&("list_indexed_files", &request), generation);
    let position = cursors.parse(token.as_deref(), binding)?;
    let root = root_id(config, &request.root)?;
    let scope = PathScope::new(Some(root), request.file_pattern.as_deref())?;
    let mut page = FilesPage {
        generation,
        updating: true,
        root: config.roots[root].name.clone(),
        paths: Vec::new(),
        has_more: false,
        next_cursor: None,
    };
    let text_budget = ResponseBudget::DEFAULT.text_bytes();
    let mut used = wire_bytes(&page) + BOOKMARK_RESERVE;
    // Look ahead to the first matching path that would not fit. Resume on
    // that path so an exactly full last page never advertises an empty page.
    let next = scope.visit(snapshot, position, None, budget, |segment, file| {
        let path = &snapshot.segments[segment].docs[file].key.path;
        let cost = wire_bytes(path) - 2 + usize::from(!page.paths.is_empty());
        if page.paths.len() == request.limit || used + cost > text_budget {
            if page.paths.is_empty() {
                return Err(SearchError::TooLarge);
            }
            return Ok(Some(Cursor {
                segment,
                file,
                ..Cursor::default()
            }));
        }
        used += cost;
        page.paths.push(Arc::clone(path));
        Ok(None)
    })?;
    page.has_more = next.is_some();
    page.next_cursor = next.map(|cursor| cursors.encode(cursor, binding));
    debug_assert!(wire_bytes(&page) <= text_budget);
    Ok(page)
}
