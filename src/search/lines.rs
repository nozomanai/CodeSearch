use super::{Budget, SearchError, SearchRequest};
use memchr::{memchr, memchr_iter, memmem::Finder, memrchr};

// Only the case-insensitive path needs a scratch buffer. Bound its size even
// for a single very large source file and many concurrent clients.
const FOLD_WINDOW: usize = 64 * 1024;
const _: () = assert!(FOLD_WINDOW > super::MAX_QUERY);

pub(super) struct Matcher {
    find: Finder<'static>,
    fold: bool,
    whole: bool,
}

pub(super) struct Lines<'a> {
    matcher: &'a Matcher,
    original: &'a str,
    folded: Vec<u8>,
    folded_from: usize,
    offset: usize,
    line: usize,
}

pub(super) struct Hit<'a> {
    pub source: &'a str,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub at: usize,
    pub length: usize,
}

impl Matcher {
    pub fn new(request: &SearchRequest) -> Self {
        let fold =
            !request.case_sensitive && request.query.bytes().any(|b| b.is_ascii_alphabetic());
        let mut needle = request.query.clone();
        if fold {
            needle.make_ascii_lowercase();
        }
        Self {
            find: Finder::new(&needle).into_owned(),
            whole: request.whole_word,
            fold,
        }
    }

    pub fn lines<'a>(&'a self, original: &'a str) -> Lines<'a> {
        Lines {
            matcher: self,
            original,
            folded: Vec::new(),
            folded_from: 0,
            offset: 0,
            line: 1,
        }
    }
}

fn ident(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

impl<'a> Lines<'a> {
    fn locate(
        &mut self,
        mut from: usize,
        budget: &Budget<'_>,
    ) -> Result<Option<usize>, SearchError> {
        let data = self.original.as_bytes();
        let find = &self.matcher.find;
        if !self.matcher.fold {
            return Ok(find.find(&data[from..]).map(|offset| from + offset));
        }

        let length = find.needle().len();
        while from + length <= data.len() {
            if from + length > self.folded_from + self.folded.len() {
                budget.check()?;
                self.folded_from = from;
                self.folded.clear();
                self.folded
                    .extend_from_slice(&data[from..data.len().min(from + FOLD_WINDOW)]);
                self.folded.make_ascii_lowercase();
            }
            if let Some(offset) = find.find(&self.folded[from - self.folded_from..]) {
                return Ok(Some(from + offset));
            }
            // Retain length - 1 bytes of overlap for a cross-window hit.
            from = self.folded_from + self.folded.len() - length + 1;
        }
        Ok(None)
    }

    /// Find the first qualifying occurrence on each LF/CRLF line. Byte offsets
    /// remain valid under ASCII folding. No per-line allocation for misses.
    pub fn next_hit(&mut self, budget: &Budget<'_>) -> Result<Option<Hit<'a>>, SearchError> {
        let mut from = self.offset;
        let mut rejected = 0u32;
        let data = self.original.as_bytes();
        let length = self.matcher.find.needle().len();
        while from < data.len() {
            if rejected & 1023 == 0 {
                budget.check()?;
            }
            let Some(at) = self.locate(from, budget)? else {
                break;
            };
            if self.matcher.whole
                && ((at != 0 && ident(data[at - 1]))
                    || data.get(at + length).copied().is_some_and(ident))
            {
                // Do not discard overlapping matches after a boundary failure.
                from = at + 1;
                rejected += 1;
                continue;
            }
            let skipped = &data[self.offset..at];
            self.line += memchr_iter(b'\n', skipped).count();
            let start = memrchr(b'\n', skipped).map_or(self.offset, |i| self.offset + i + 1);
            let end = memchr(b'\n', &data[at..]).map_or(data.len(), |i| at + i);
            let hit = Hit {
                source: self.original,
                line: self.line,
                start,
                end,
                at,
                length,
            };
            self.offset = end.saturating_add(1);
            self.line += 1;
            return Ok(Some(hit));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    #[test]
    fn folded_matches_cross_windows_without_skips_or_duplicates() {
        let mut request = SearchRequest::new("Needle");
        request.case_sensitive = false;
        request.whole_word = true;
        let matcher = Matcher::new(&request);
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        for overlap in 0..=request.query.len() {
            let pad = " ".repeat(FOLD_WINDOW - overlap);
            let source = format!("{pad}nEEdle\r\nxNEEDLE Needle\n{pad}NEEDLE");
            let mut lines = matcher.lines(&source);
            for (number, offset) in [(1, pad.len()), (2, 8), (3, pad.len())] {
                let hit = lines.next_hit(&budget).unwrap().unwrap();
                assert_eq!((hit.line, hit.at - hit.start), (number, offset));
            }
            assert!(lines.next_hit(&budget).unwrap().is_none());
            assert!(lines.folded.len() <= FOLD_WINDOW);
        }
    }
}
