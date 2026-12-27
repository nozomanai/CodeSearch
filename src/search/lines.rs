use super::{Budget, MAX_QUERIES, SearchError, SearchRequest};
use memchr::{memchr, memchr_iter, memmem::Finder, memrchr};

// All literals share one scan window. Only ASCII folding needs a scratch buffer.
const FOLD_WINDOW: usize = 64 * 1024;
const _: () = assert!(FOLD_WINDOW > super::MAX_QUERY);
const _: () = assert!(MAX_QUERIES <= u8::BITS as usize);

/// Byte offset after skipping whole lines, capped at EOF. A final LF does
/// not introduce an extra line. Reads and searches share this convention.
pub(super) fn skip_lines(
    text: &str,
    mut count: usize,
    budget: &Budget<'_>,
) -> Result<usize, SearchError> {
    if count == 0 {
        return Ok(0);
    }
    // Even a file made up entirely of newlines can't have more lines than bytes.
    if count >= text.len() {
        return Ok(text.len());
    }
    let mut offset = 0;
    for block in text.as_bytes().chunks(64 * 1024) {
        budget.check()?;
        let mut breaks = memchr_iter(b'\n', block);
        let n = breaks.clone().count();
        if n >= count {
            return Ok(offset + breaks.nth(count - 1).unwrap() + 1);
        }
        count -= n;
        offset += block.len();
    }
    Ok(text.len())
}

#[derive(Clone, Copy)]
pub(super) struct LineWindow {
    line: usize,
    start: usize,
    end: usize,
}

impl LineWindow {
    pub fn new(
        text: &str,
        first: usize,
        last: usize,
        budget: &Budget<'_>,
    ) -> Result<Self, SearchError> {
        let start = skip_lines(text, first - 1, budget)?;
        if start == text.len() {
            return Err(SearchError::Invalid(
                "startLine is past the end of the indexed file",
            ));
        }
        let end = start + skip_lines(&text[start..], last - first + 1, budget)?;
        Ok(Self {
            line: first,
            start,
            end,
        })
    }
}

pub(super) struct Matcher {
    finders: Vec<Finder<'static>>,
    longest: usize,
    report_ids: bool,
    fold: bool,
    whole: bool,
}

pub(super) struct Lines<'a> {
    matcher: &'a Matcher,
    original: &'a str,
    context_start: usize,
    folded: Vec<u8>,
    window_start: usize,
    window_end: usize,
    // First qualifying offset for each literal, or usize::MAX for a miss.
    next: [usize; MAX_QUERIES],
    offset: usize,
    line: usize,
}

pub(super) struct Hit<'a> {
    pub source: &'a str,
    pub context_start: usize,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub at: usize,
    pub length: usize,
    pub query_mask: u8,
}

impl Matcher {
    pub fn new(request: &SearchRequest) -> Self {
        let terms = request.terms();
        let fold = !request.case_sensitive
            && terms
                .iter()
                .any(|q| q.bytes().any(|b| b.is_ascii_alphabetic()));
        let finders = terms
            .iter()
            .map(|q| {
                if fold {
                    Finder::new(&q.to_ascii_lowercase()).into_owned()
                } else {
                    Finder::new(q).into_owned()
                }
            })
            .collect();
        Self {
            finders,
            longest: terms.iter().map(String::len).max().unwrap(),
            report_ids: !request.queries.is_empty(),
            whole: request.whole_word,
            fold,
        }
    }

    pub fn lines<'a>(&'a self, original: &'a str, window: Option<LineWindow>) -> Lines<'a> {
        let window = window.unwrap_or(LineWindow {
            line: 1,
            start: 0,
            end: original.len(),
        });
        Lines {
            matcher: self,
            // Keep the full prefix for guardLines and absolute byte offsets.
            // The matcher and trailing context can both stop at the new EOF.
            original: &original[..window.end],
            context_start: window.start,
            folded: Vec::new(),
            window_start: 0,
            window_end: 0,
            next: [0; MAX_QUERIES],
            offset: window.start,
            line: window.line,
        }
    }
}

fn ident(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

impl<'a> Lines<'a> {
    fn locate(
        &self,
        finder: &Finder<'_>,
        mut pos: usize,
        budget: &Budget<'_>,
    ) -> Result<usize, SearchError> {
        let data = self.original.as_bytes();
        let window = if self.matcher.fold {
            &self.folded[..]
        } else {
            &data[self.window_start..data.len().min(self.window_start + FOLD_WINDOW)]
        };
        let mut rejected = 0u32;
        while let Some(delta) = finder.find(&window[pos - self.window_start..]) {
            let at = pos + delta;
            if !self.matcher.whole
                || ((at == 0 || !ident(data[at - 1]))
                    && !data
                        .get(at + finder.needle().len())
                        .copied()
                        .is_some_and(ident))
            {
                return Ok(at);
            }
            // A boundary failure can be followed by an overlapping match.
            pos = at + 1;
            rejected += 1;
            if rejected & 1023 == 0 {
                budget.check()?;
            }
        }
        Ok(usize::MAX)
    }

    /// Only commit starts for which even the longest needle fits. A shorter
    /// match in the overlap must not hide an earlier, longer match.
    fn scan_window(
        &mut self,
        from: usize,
        found: u8,
        budget: &Budget<'_>,
    ) -> Result<usize, SearchError> {
        budget.check()?;
        let data = self.original.as_bytes();
        if from >= self.window_end {
            self.window_start = from;
            let end = data.len().min(from + FOLD_WINDOW);
            self.window_end = if end == data.len() {
                end
            } else {
                end - self.matcher.longest + 1
            };
            self.next.fill(0);
            if self.matcher.fold {
                self.folded.clear();
                self.folded.extend_from_slice(&data[from..end]);
                self.folded.make_ascii_lowercase();
            }
        }
        let mut first = self.window_end;
        for (i, finder) in self.matcher.finders.iter().enumerate() {
            if found & (1 << i) != 0 {
                continue;
            }
            // Cache later hits and misses across lines in this window. A rare
            // term paired with a common one must not rescan the same suffix.
            if self.next[i] <= from {
                self.next[i] = self.locate(finder, from, budget)?;
            }
            first = first.min(self.next[i]);
        }
        Ok(first)
    }

    /// Emit each LF/CRLF line once, at its earliest valid byte column. Keep
    /// scanning a long line only while another literal could add a new ID.
    pub fn next_hit(&mut self, budget: &Budget<'_>) -> Result<Option<Hit<'a>>, SearchError> {
        let data = self.original.as_bytes();
        let mut from = self.offset;
        let at = loop {
            if from >= data.len() {
                return Ok(None);
            }
            let first = self.scan_window(from, 0, budget)?;
            if first < self.window_end {
                break first;
            }
            from = self.window_end;
        };
        let skipped = &data[self.offset..at];
        let line = self.line + memchr_iter(b'\n', skipped).count();
        let start = memrchr(b'\n', skipped).map_or(self.offset, |i| self.offset + i + 1);
        let end = memchr(b'\n', &data[at..]).map_or(data.len(), |i| at + i);
        let finders = &self.matcher.finders;
        let length = finders
            .iter()
            .zip(self.next)
            .filter(|(_, pos)| *pos == at)
            .map(|(finder, _)| finder.needle().len())
            .max()
            .unwrap();
        let mut query_mask = 0u8;
        if self.matcher.report_ids {
            loop {
                for (i, &pos) in self.next[..finders.len()].iter().enumerate() {
                    if pos < end.min(self.window_end) {
                        query_mask |= 1 << i;
                    }
                }
                if end <= self.window_end || query_mask.count_ones() as usize == finders.len() {
                    break;
                }
                self.scan_window(self.window_end, query_mask, budget)?;
            }
        }
        self.offset = end.saturating_add(1);
        self.line = line + 1;
        Ok(Some(Hit {
            source: self.original,
            context_start: self.context_start,
            line,
            start,
            end,
            at,
            length,
            query_mask,
        }))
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
    fn locating_either_range_boundary_observes_the_request_budget() {
        let text = "one\ntwo\nthree\n";
        for cancelled in [false, true] {
            let budget = Budget {
                cancelled: &AtomicBool::new(cancelled),
                deadline: Instant::now(),
            };
            for first in [1, 2] {
                assert!(matches!(
                    (cancelled, LineWindow::new(text, first, 2, &budget)),
                    (true, Err(SearchError::Cancelled)) | (false, Err(SearchError::Timeout))
                ));
            }
        }
    }

    #[test]
    fn all_ids_survive_window_edges_long_lines_and_cached_misses() {
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let mut request = SearchRequest::any(["e", "Needle", "Need", "尾", "never", "e"]);
        for case_sensitive in [false, true] {
            request.case_sensitive = case_sensitive;
            let matcher = Matcher::new(&request);
            for overlap in 0..=6 {
                let pad = " ".repeat(FOLD_WINDOW - overlap);
                let source = format!("{pad}Needle{pad}{pad}尾\r\ne\ne\n尾");
                let mut lines = matcher.lines(&source, None);
                let first = lines.next_hit(&budget).unwrap().unwrap();
                assert_eq!(
                    (first.at, first.length, first.query_mask),
                    (pad.len(), 6, 0b101111)
                );
                for (number, mask) in [(2, 0b100001), (3, 0b100001), (4, 0b001000)] {
                    let hit = lines.next_hit(&budget).unwrap().unwrap();
                    assert_eq!(
                        (hit.line, hit.at - hit.start, hit.query_mask),
                        (number, 0, mask)
                    );
                }
                assert!(lines.next_hit(&budget).unwrap().is_none());
                assert!(lines.folded.len() <= FOLD_WINDOW);
            }
        }
    }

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
            let mut lines = matcher.lines(&source, None);
            for (number, offset) in [(1, pad.len()), (2, 8), (3, pad.len())] {
                let hit = lines.next_hit(&budget).unwrap().unwrap();
                assert_eq!((hit.line, hit.at - hit.start), (number, offset));
            }
            assert!(lines.next_hit(&budget).unwrap().is_none());
            assert!(lines.folded.len() <= FOLD_WINDOW);
        }
    }
}
