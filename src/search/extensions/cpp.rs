//! C++ conditional compilation hints. No macro expansion or truth evaluation.
use super::{Budget, SearchError};
use crate::search::ResponseBudget;
use memchr::{memchr, memchr_iter, memchr2, memchr2_iter, memchr3_iter, memrchr};
use std::ops::Range;

pub(super) fn supports(path: &str) -> bool {
    const SUFFIXES: &[&str] = &[
        "cc", "cpp", "cppm", "cxx", "h", "hh", "hpp", "hxx", "inc", "inl", "ipp", "ixx", "tpp",
    ];
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| SUFFIXES.iter().any(|s| ext.eq_ignore_ascii_case(s)))
}

const WINDOW: usize = 64 * 1024;

#[derive(Default)]
pub(in crate::search) struct Guards {
    response_budget: ResponseBudget,
    offset: usize,
    line: usize,
    mode: Mode,
    prefix: Prefix,
    // Each open level saves where to truncate the flattened branch history.
    levels: Vec<usize>,
    lines: Vec<usize>,
    excess_depth: usize,
}

#[derive(Default)]
enum Mode {
    #[default]
    Code,
    // A two-character opener can straddle a backslash-newline.
    Pending(u8),
    BlockComment {
        star: bool,
    },
    LineComment,
    Quoted {
        end: u8,
        escaped: bool,
    },
    Raw(Range<usize>),
}

#[derive(Default)]
enum Prefix {
    #[default]
    Start,
    // Keep a split keyword across splices. Even 'elifndef' fits eight bytes.
    Hash {
        line: usize,
        name: [u8; 8],
        len: usize,
    },
    Body,
}

impl Guards {
    pub(super) fn new(response_budget: ResponseBudget) -> Self {
        Self {
            response_budget,
            ..Self::default()
        }
    }

    fn directive(&mut self, line: usize, name: &[u8]) {
        // Even one digit and a comma per entry exhaust this page's text budget.
        // Keep enough to force whole-hint omission, then count deeper levels only.
        let max_lines = self.response_budget.text_bytes() / 2;
        match name {
            b"if" | b"ifdef" | b"ifndef" => {
                if self.lines.len() == max_lines {
                    self.excess_depth += 1;
                } else {
                    self.levels.push(self.lines.len());
                    self.lines.push(line);
                }
            }
            b"elif" | b"elifdef" | b"elifndef" | b"else" => {
                if !self.levels.is_empty() && self.lines.len() < max_lines {
                    self.lines.push(line);
                }
            }
            b"endif" => {
                if self.excess_depth > 0 {
                    self.excess_depth -= 1;
                } else if let Some(start) = self.levels.pop() {
                    self.lines.truncate(start);
                }
            }
            _ => {}
        }
    }

    /// The prefix ends just before the hit's physical line. In a given file
    /// hits arrive in increasing order, including across per-file rounds.
    pub(super) fn before(
        &mut self,
        source: &[u8],
        budget: &Budget<'_>,
    ) -> Result<&[usize], SearchError> {
        while self.offset < source.len() {
            budget.check()?;
            let start = self.offset;
            let limit = source.len().min(start + WINDOW);
            // Only directives, splices, block comments and raw strings can
            // change the state of a later line. Cache the next marker so that
            // many intervening comments cannot cause repeated suffix scans.
            let mut markers = memchr3_iter(b'#', b'%', b'\\', &source[start..limit])
                .map(|at| start + at)
                .peekable();
            while self.offset < limit {
                if matches!(self.mode, Mode::Code) && matches!(self.prefix, Prefix::Start) {
                    while markers.next_if(|&at| at < self.offset).is_some() {}
                    let next = markers.peek().copied().unwrap_or(limit);
                    let rest = &source[self.offset..next];
                    let stop = memchr2_iter(b'/', b'R', rest)
                        .find(|&i| rest[i..].starts_with(b"/*") || rest[i..].starts_with(b"R\""))
                        .unwrap_or(rest.len());
                    if let Some(last) = memrchr(b'\n', &rest[..stop]) {
                        self.line += memchr_iter(b'\n', &rest[..=last]).count();
                        self.offset += last + 1;
                        if self.offset == limit {
                            break;
                        }
                    }
                }
                let end = memchr(b'\n', &source[self.offset..limit])
                    .map_or(limit, |n| self.offset + n + 1);
                self.scan(source, end, budget)?;
            }
        }
        Ok(&self.lines)
    }

    fn scan(
        &mut self,
        source: &[u8],
        limit: usize,
        budget: &Budget<'_>,
    ) -> Result<(), SearchError> {
        let mut i = self.offset;
        while i < limit {
            let rest = &source[i..];
            let byte = rest[0];
            // Splicing precedes token recognition. Even a comment delimiter
            // or the directive name itself can straddle a physical newline.
            if byte == b'\\'
                && !matches!(self.mode, Mode::Raw(_))
                && let Some(n) = splice(rest, budget)?
            {
                self.line += 1;
                i += n;
                continue;
            }
            if matches!(self.mode, Mode::Code) && self.keyword_byte(rest) {
                i += 1;
            } else if byte == b'\n' {
                self.line += 1;
                match &mut self.mode {
                    Mode::Raw(_) => {}
                    Mode::BlockComment { star } => *star = false,
                    _ => {
                        self.mode = Mode::Code;
                        self.prefix = Prefix::Start;
                    }
                }
                i += 1;
            } else {
                i += self.token(source, i, limit);
            }
        }
        self.offset = i;
        Ok(())
    }

    /// Accept only a complete directive name. Leave the terminating byte
    /// for the lexer, since it can start a comment or end the logical line.
    fn keyword_byte(&mut self, rest: &[u8]) -> bool {
        let Prefix::Hash { line, name, len } = &mut self.prefix else {
            return false;
        };
        if identifier(rest[0]) {
            if let Some(slot) = name.get_mut(*len) {
                *slot = rest[0];
                *len += 1;
            } else {
                self.prefix = Prefix::Body;
            }
            return true;
        }
        if rest.starts_with(b"\\u") || rest.starts_with(b"\\U") {
            self.prefix = Prefix::Body;
        } else if *len > 0 {
            let (line, name, len) = (*line, *name, *len);
            self.directive(line, &name[..len]);
            self.prefix = Prefix::Body;
        }
        false
    }

    fn token(&mut self, source: &[u8], i: usize, limit: usize) -> usize {
        let rest = &source[i..];
        let byte = rest[0];
        let skip_to =
            |needle| memchr2(b'\n', needle, &source[i + 1..limit]).map_or(limit - i, |n| n + 1);
        match &mut self.mode {
            Mode::Pending(first) => {
                self.mode = match (*first, byte) {
                    (b'/', b'/') => Mode::LineComment,
                    (b'/', b'*') => Mode::BlockComment { star: false },
                    (b'%', b':') => Mode::Code,
                    (b'R', b'"') => {
                        if let Some(end) = raw_delimiter(rest) {
                            self.mode = Mode::Raw(i + 1..i + end);
                            return end + 1;
                        }
                        Mode::Quoted {
                            end: b'"',
                            escaped: false,
                        }
                    }
                    _ => {
                        // The previous character was an ordinary token.
                        // Revisit this byte as the start of the next one.
                        self.mode = Mode::Code;
                        self.prefix = Prefix::Body;
                        return 0;
                    }
                };
            }
            Mode::LineComment => return skip_to(b'\\'),
            Mode::BlockComment { star } => {
                if *star && byte == b'/' {
                    self.mode = Mode::Code;
                } else {
                    *star = byte == b'*';
                    if !*star {
                        return skip_to(b'*');
                    }
                }
            }
            Mode::Raw(delimiter) => {
                let suffix = &source[delimiter.clone()];
                if byte == b')'
                    && rest[1..].starts_with(suffix)
                    && rest.get(1 + suffix.len()) == Some(&b'"')
                {
                    self.mode = Mode::Code;
                    return 2 + suffix.len();
                }
                return skip_to(b')');
            }
            Mode::Quoted { end, escaped } => {
                if *escaped {
                    *escaped = false;
                } else if byte == *end {
                    self.mode = Mode::Code;
                } else if byte == b'\\' {
                    *escaped = true;
                }
            }
            Mode::Code if byte == b'/' => self.mode = Mode::Pending(byte),
            Mode::Code if matches!(byte, b' ' | b'\t' | b'\r' | 11 | 12) => {}
            Mode::Code if matches!(self.prefix, Prefix::Start) && matches!(byte, b'#' | b'%') => {
                self.prefix = Prefix::Hash {
                    line: self.line + 1,
                    name: [0; 8],
                    len: 0,
                };
                if byte == b'%' {
                    self.mode = Mode::Pending(byte);
                }
            }
            Mode::Code => {
                self.prefix = Prefix::Body;
                if byte == b'R' && raw_prefix(&source[..i]) {
                    self.mode = Mode::Pending(byte);
                } else if byte == b'"' || (byte == b'\'' && !digit_separator(source, i)) {
                    self.mode = Mode::Quoted {
                        end: byte,
                        escaped: false,
                    };
                }
            }
        }
        1
    }
}

fn splice(rest: &[u8], budget: &Budget<'_>) -> Result<Option<usize>, SearchError> {
    let mut n = 1;
    while matches!(rest.get(n), Some(b' ' | b'\t' | b'\r' | 11 | 12)) {
        if n % WINDOW == 0 {
            budget.check()?;
        }
        n += 1;
    }
    Ok((rest.get(n) == Some(&b'\n')).then_some(n + 1))
}

fn digit_separator(source: &[u8], i: usize) -> bool {
    i > 0
        && source[i - 1].is_ascii_hexdigit()
        && !source[..i].ends_with(b"u8")
        && source.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
}

fn identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

// R, LR, uR, UR and u8R must start a token. A macro name ending in R can
// otherwise turn the adjacent ordinary string literal into a multiline one.
fn raw_prefix(before: &[u8]) -> bool {
    let leading = match before {
        [leading @ .., b'u', b'8'] | [leading @ .., b'L' | b'u' | b'U'] => leading,
        _ => before,
    };
    !leading.last().copied().is_some_and(identifier)
}

fn raw_delimiter(rest: &[u8]) -> Option<usize> {
    let start = &rest[1..];
    let len = memchr(b'(', &start[..start.len().min(17)])?;
    start[..len]
        .iter()
        .all(|&b| b.is_ascii_graphic() && !matches!(b, b')' | b'\\'))
        .then_some(1 + len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    #[test]
    fn long_rows_keep_lexical_state_and_physical_lines_across_windows() {
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        for at in WINDOW - 5..=WINDOW + 1 {
            let pad = " ".repeat(at);
            for (open, close) in [("/*", "*/"), ("R\"abc(", ")abc\"")] {
                let prefix = format!("{pad}{open}\n#if FAKE\n{pad}{close}\n#if REAL\n");
                let end = format!("{prefix}{pad}#endif\n");
                let mut guards = Guards::default();
                assert_eq!(guards.before(prefix.as_bytes(), &budget).unwrap(), [4]);
                assert!(guards.before(end.as_bytes(), &budget).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn raw_openers_need_a_token_boundary_and_can_be_spliced() {
        let budget = Budget {
            cancelled: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let rows = [
            "%\\",
            ":if FLAG",
            "u8R\\",
            "\"s(",
            "#endif",
            ")s\";",
            "MACRO_R\"(ordinary string\";",
            "%\\",
            ":endif",
        ];
        let mut guards = Guards::default();
        let mut prefix = String::new();
        for (index, row) in rows.into_iter().enumerate() {
            prefix.push_str(row);
            prefix.push('\n');
            let expected: &[usize] = if (1..8).contains(&index) { &[1] } else { &[] };
            assert_eq!(guards.before(prefix.as_bytes(), &budget).unwrap(), expected);
        }
    }

    #[test]
    fn scanning_respects_cancellation_and_the_current_round_deadline() {
        let source = "ordinary\n".repeat(WINDOW);
        for cancelled in [false, true] {
            let budget = Budget {
                cancelled: &AtomicBool::new(cancelled),
                deadline: Instant::now(),
            };
            let mut guards = Guards::default();
            let error = guards.before(source.as_bytes(), &budget).unwrap_err();
            assert!(matches!(
                (cancelled, error),
                (true, SearchError::Cancelled) | (false, SearchError::Timeout)
            ));
            assert_eq!(guards.offset, 0);
        }
    }
}
