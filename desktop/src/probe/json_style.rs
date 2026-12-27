//! Highlight serde_json's pretty-printed output without changing the copied JSON.
use super::results::{Layout, Style};

pub(super) fn layout(text: &str) -> Layout {
    // Rich Edit counts CRLF as one position and astral characters as two.
    let mut chars = text.chars().filter(|&c| c != '\r').peekable();
    let mut spans = Vec::new();
    let mut end = 0;
    let mut depth = 0;
    let mut lines = 1;
    while let Some(first) = chars.next() {
        let start = end;
        end += first.len_utf16();
        let style = match first {
            '"' => {
                let mut escaped = false;
                for c in chars.by_ref() {
                    end += c.len_utf16();
                    if !escaped && c == '"' {
                        break;
                    }
                    escaped = !escaped && c == '\\';
                }
                if chars.peek() == Some(&':') {
                    Style::JsonKey
                } else {
                    Style::JsonString(depth)
                }
            }
            'n' | 't' | 'f' => {
                while chars.next_if(char::is_ascii_lowercase).is_some() {
                    end += 1;
                }
                Style::JsonLiteral
            }
            '-' | '0'..='9' => {
                while chars
                    .next_if(|c| matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
                    .is_some()
                {
                    end += 1;
                }
                Style::JsonNumber
            }
            _ => {
                // Group separators, brackets and indentation into a single run.
                let mut c = first;
                loop {
                    match c {
                        '[' | '{' => depth += 1,
                        ']' | '}' => depth -= 1,
                        '\n' => lines += 1,
                        _ => {}
                    }
                    let Some(next) = chars
                        .next_if(|c| matches!(c, ' ' | '\n' | ':' | ',' | '[' | ']' | '{' | '}'))
                    else {
                        break;
                    };
                    c = next;
                    end += 1;
                }
                Style::JsonPunctuation
            }
        };
        spans.push((start..end, style));
    }
    Layout {
        json_lines: Some(lines),
        spans,
        ..Layout::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{Style::*, layout};
    use crate::probe::pretty;
    use serde_json::json;

    #[test]
    fn quoted_json_and_non_bmp_text_stay_inside_their_tokens() {
        let key = "角色🦉\"";
        let value = "{\"flag\":true}\n\\";
        let text = pretty(&json!({(key): [value, null, false, true, -1.2e-30]}));
        let units: Vec<_> = text.replace("\r\n", "\r").encode_utf16().collect();
        let mut tokens = Vec::new();
        let mut end = 0;
        for (range, style) in layout(&text).spans {
            assert_eq!(range.start, end);
            end = range.end;
            if style != JsonPunctuation {
                tokens.push((style, String::from_utf16(&units[range]).unwrap()));
            }
        }
        assert_eq!(end, units.len());
        assert_eq!(
            tokens,
            [
                (JsonKey, json!(key).to_string()),
                (JsonString(2), json!(value).to_string()),
                (JsonLiteral, "null".into()),
                (JsonLiteral, "false".into()),
                (JsonLiteral, "true".into()),
                (JsonNumber, "-1.2e-30".into()),
            ]
        );
    }

    #[test]
    fn nested_delimiters_and_long_strings_need_only_three_runs() {
        let text = pretty(&json!([[["🦉".repeat(40_000)]]]));
        let runs = layout(&text).spans;
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].0.len(), 80_002);
    }
}
