use super::{SearchError, SearchRequest};
use std::hash::{BuildHasher, RandomState};

pub(crate) const MAX_CURSOR: usize = 96;

/// Bookmarks are process-local. The checksum prevents accidental reuse across
/// queries or generations; no path or source text is kept in the token.
#[derive(Default, Clone, Copy, Hash)]
pub(super) struct Cursor {
    pub round: usize,
    pub segment: usize,
    pub file: usize,
    pub within: usize,
    pub overflow: bool,
}

#[derive(Default)]
pub(crate) struct Cursors(RandomState);

impl Cursors {
    pub fn binding(&self, request: &SearchRequest, generation: u64) -> u64 {
        self.0.hash_one((request, generation))
    }

    pub(super) fn encode(&self, c: Cursor, binding: u64) -> String {
        format!(
            "{:x}.{:x}.{:x}.{:x}.{}.{:x}",
            c.round,
            c.segment,
            c.file,
            c.within,
            u8::from(c.overflow),
            self.0.hash_one((c, binding))
        )
    }

    pub(super) fn parse(&self, raw: Option<&str>, binding: u64) -> Result<Cursor, SearchError> {
        let Some(raw) = raw else {
            return Ok(Cursor::default());
        };
        let mut parts = raw.split('.');
        let mut field = || {
            usize::from_str_radix(parts.next().ok_or(SearchError::Cursor)?, 16)
                .map_err(|_| SearchError::Cursor)
        };
        let c = Cursor {
            round: field()?,
            segment: field()?,
            file: field()?,
            within: field()?,
            overflow: field()? != 0,
        };
        if c.round > usize::MAX / super::MAX_LIMIT - 1
            || c.within > super::MAX_LIMIT
            || self.encode(c, binding) != raw
        {
            return Err(SearchError::Cursor);
        }
        Ok(c)
    }
}
