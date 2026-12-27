use codesearch::SearchRequest;
use std::ops::Range;

/// Original byte columns don't map directly to clipped snippets. Match the
/// visible text using the search engine's ASCII case and word rules.
pub(super) fn ranges(text: &str, args: &SearchRequest, ids: &[usize]) -> Vec<Range<usize>> {
    let terms = if args.queries.is_empty() {
        std::slice::from_ref(&args.query)
    } else {
        &args.queries
    };
    let ident_at = |i: usize| {
        text.as_bytes()
            .get(i)
            .is_some_and(|&b| b == b'_' || b.is_ascii_alphanumeric())
    };
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (start, _) in text.char_indices() {
        if args.whole_word && start > 0 && ident_at(start - 1) {
            continue;
        }
        for (i, term) in terms.iter().enumerate() {
            if term.is_empty() || (!args.queries.is_empty() && !ids.contains(&(i + 1))) {
                continue;
            }
            let end = start + term.len();
            let Some(candidate) = text.get(start..end) else {
                continue;
            };
            let matches = if args.case_sensitive {
                candidate == term
            } else {
                candidate.eq_ignore_ascii_case(term)
            };
            if !matches || (args.whole_word && ident_at(end)) {
                continue;
            }
            // Scanning every start keeps overlaps, including within one term.
            if let Some(last) = spans.last_mut()
                && start <= last.end
            {
                last.end = last.end.max(end);
            } else {
                spans.push(start..end);
            }
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_ranges_preserve_literal_spaces_and_utf8_offsets() {
        let args = SearchRequest::new(" 中文 ");
        assert_eq!(ranges("中文  中文 X 中文 ", &args, &[]), [7..15, 16..24]);
    }

    #[test]
    fn folded_whole_words_ignore_identifier_fragments() {
        let mut args = SearchRequest::new("tick");
        args.whole_word = true;
        args.case_sensitive = false;
        let text = "…猫Tick() _tick tick2 tick_ TICK…";
        let hits: Vec<_> = ranges(text, &args, &[])
            .into_iter()
            .map(|r| &text[r])
            .collect();
        assert_eq!(hits, ["Tick", "TICK"]);
    }

    #[test]
    fn only_reported_terms_contribute_to_merged_ranges() {
        let args = SearchRequest::any(["aba", "x", "aba", "bac"]);
        assert_eq!(
            ranges("ababac x ABA aba", &args, &[1, 3, 4]),
            [0..6, 13..16]
        );
    }
}
