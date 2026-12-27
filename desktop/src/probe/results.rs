//! One plain-text representation for the clipboard and native result view.
use super::{Document, Report, highlight};
use codesearch::{FileHits, Page, ScopeStatus, SearchRequest};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Style {
    Path,
    File,
    Count,
    Location,
    Number,
    Divider,
    Context,
    Keyword,
    Terms,
    Guard,
    Notice,
    Empty,
    Hint,
    Gap,
    JsonKey,
    JsonString(usize),
    JsonNumber,
    JsonLiteral,
    JsonPunctuation,
}

#[derive(Default, PartialEq)]
pub struct Layout {
    pub json_lines: Option<usize>,
    pub matches: usize,
    pub files: usize,
    pub gutter: usize,
    pub spans: Vec<(Range<usize>, Style)>,
}

impl Layout {
    pub fn show_empty_icon(&self) -> bool {
        // Keep the full viewport when there are also index warnings.
        matches!(self.spans.first(), Some((_, Style::Empty)))
    }
}

#[derive(Default)]
struct Writer {
    text: String,
    layout: Layout,
    offset: usize,
    line_width: usize,
    column_width: usize,
}

impl Writer {
    fn push(&mut self, text: &str, style: Option<Style>) {
        let start = self.offset;
        self.text.push_str(text);
        self.offset += text.encode_utf16().count();
        if let Some(style) = style.filter(|_| start < self.offset) {
            self.layout.spans.push((start..self.offset, style));
        }
    }

    fn newline(&mut self, gap: bool) {
        if !self.text.is_empty() {
            // Rich Edit counts CRLF as a single character in selection ranges.
            self.text.push_str("\r\n");
            self.offset += 1;
            if gap {
                self.layout
                    .spans
                    .push((self.offset..self.offset + 1, Style::Gap));
                self.text.push_str("\r\n");
                self.offset += 1;
            }
        }
    }

    fn message(&mut self, text: &str, style: Style) {
        self.newline(false);
        self.push(text, Some(style));
    }

    fn heading(&mut self, file: &FileHits) {
        self.newline(true);
        let count = file.matches.len() + file.blocks.iter().map(|b| b.hits.len()).sum::<usize>();
        self.push(&format!(" {count} 行 "), Some(Style::Count));
        self.push(" ", None);
        let path = format!("{}/{}", file.root, file.path);
        let split = path.rfind('/').unwrap() + 1;
        self.push(&path[..split], Some(Style::Path));
        self.push(&path[split..], Some(Style::File));
    }

    fn row(&mut self, line: usize, column: Option<usize>, gap: bool) {
        self.newline(gap);
        let (l, c) = (self.line_width, self.column_width);
        if let Some(col) = column {
            self.push(&format!("› {line:>l$}:{col:<c$}"), Some(Style::Location));
        } else {
            self.push(&format!("  {line:>l$} {:c$}", ""), Some(Style::Number));
        }
        self.push(" │ ", Some(Style::Divider));
    }

    fn hit(&mut self, text: &str, args: &SearchRequest, ids: &[usize], guards: &[usize]) {
        let mut at = 0;
        for range in highlight::ranges(text, args, ids) {
            self.push(&text[at..range.start], None);
            at = range.end;
            self.push(&text[range], Some(Style::Keyword));
        }
        self.push(&text[at..], None);
        if !ids.is_empty() {
            self.push("  ", None);
            self.push(&format!("{ids:?}"), Some(Style::Terms));
        }
        if !guards.is_empty() {
            self.push("  ", None);
            self.push(&format!("待核对条件行 {guards:?}"), Some(Style::Guard));
        }
    }

    fn file(&mut self, file: &FileHits, args: &SearchRequest) {
        self.heading(file);
        for (n, block) in file.blocks.iter().enumerate() {
            let mut hits = block.hits.iter().peekable();
            for (i, text) in block.text.split('\n').enumerate() {
                let line = block.start_line + i;
                let hit = hits.next_if(|hit| hit.line == line);
                self.row(line, hit.map(|h| h.column), n > 0 && i == 0);
                if let Some(hit) = hit {
                    self.hit(text, args, &hit.query_ids, &hit.guard_lines);
                } else {
                    self.push(text, Some(Style::Context));
                }
            }
        }
        for (n, hit) in file.matches.iter().enumerate() {
            let gap = n > 0 && args.context_lines > 0;
            for (i, text) in hit.before.iter().enumerate() {
                self.row(hit.line - hit.before.len() + i, None, gap && i == 0);
                self.push(text, Some(Style::Context));
            }
            self.row(hit.line, Some(hit.column), gap && hit.before.is_empty());
            self.hit(&hit.text, args, &hit.query_ids, &hit.guard_lines);
            for (i, text) in hit.after.iter().enumerate() {
                self.row(hit.line + i + 1, None, false);
                self.push(text, Some(Style::Context));
            }
        }
    }
}

pub(super) fn report(page: Page, args: &SearchRequest) -> Report {
    let mut out = Writer::default();
    if page.updating {
        out.message("索引正在更新，结果可能尚未包含最近的改动。", Style::Notice);
    }
    if let Some(c) = page.coverage {
        let notes: Vec<_> = [
            ("无法读取", c.unreadable),
            ("超出限制", c.too_large),
            ("二进制", c.binary),
            ("有损解码", c.lossy),
        ]
        .into_iter()
        .filter(|&(_, count)| count != 0)
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect();
        if !notes.is_empty() {
            out.message(&notes.join("  ·  "), Style::Notice);
        }
    }
    if page.scope_status == Some(ScopeStatus::Ambiguous) {
        out.message(
            "该路径对应多个已收录文件，搜索范围包含这些文件。可指定根目录缩小范围。",
            Style::Notice,
        );
    }
    if page.returned_matches == 0 {
        let (title, hint) = match page.scope_status {
            Some(ScopeStatus::NotInIndex) => {
                ("当前索引未收录该路径", "请检查根目录、相对路径和收录规则。")
            }
            Some(ScopeStatus::Ambiguous) => ("这些文件中没有匹配行", "请检查关键词或指定根目录。"),
            Some(ScopeStatus::Indexed) => {
                ("该文件已收录，但没有匹配行", "请检查大小写和整词匹配设置。")
            }
            None => ("当前索引中没有匹配行", "请检查大小写、整词匹配和路径范围。"),
        };
        out.message(title, Style::Empty);
        out.message(hint, Style::Hint);
    }

    // Round-robin pages may visit a file more than once. Keep first-seen
    // order and group by both root and relative path in this view only.
    let mut files: Vec<FileHits> = Vec::new();
    let (mut line, mut column) = (1, 1);
    for file in page.files {
        for hit in &file.matches {
            line = line.max(hit.line + hit.after.len());
            column = column.max(hit.column);
        }
        for block in &file.blocks {
            line = line.max(block.end_line);
            for hit in &block.hits {
                column = column.max(hit.column);
            }
        }
        if let Some(group) = files
            .iter_mut()
            .find(|f| f.root == file.root && f.path == file.path)
        {
            group.matches.extend(file.matches);
            group.blocks.extend(file.blocks);
        } else {
            files.push(file);
        }
    }
    out.line_width = line.to_string().len();
    out.column_width = column.to_string().len();
    // Account for the marker, colon and divider around the two numbers.
    out.layout.gutter = out.line_width + out.column_width + "› : │ ".chars().count();
    out.layout.files = files.len();
    out.layout.matches = page.returned_matches;
    for file in &files {
        out.file(file, args);
    }
    Report {
        body: Document {
            text: out.text,
            layout: Some(Arc::new(out.layout)),
        },
        next: page.next_cursor,
        generation: Some(page.generation),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guard_hints_remain_distinct_from_query_ids_and_context() {
        let page = serde_json::from_value(json!({
            "generation":1, "returnedMatches":2, "hasMore":false,
            "files":[
                {"root":"Game", "path":"A.h", "matches":[
                    {"line":9,"column":1,"text":"Tick","queryIds":[1],"guardLines":[2]}]},
                {"root":"Game", "path":"A.cpp", "blocks":[
                    {"startLine":5,"endLine":6,"text":"#else\nTick","hits":[
                        {"line":6,"column":1,"order":2,"queryIds":[1],"guardLines":[3,5]}]}]}
            ]
        }))
        .unwrap();
        let body = report(page, &SearchRequest::any(["Tick"])).body;
        assert!(body.text.contains("Tick  [1]  待核对条件行 [2]"));
        assert!(body.text.contains("Tick  [1]  待核对条件行 [3, 5]"));
        assert_eq!(body.text.matches("待核对条件行").count(), 2);
    }

    #[test]
    fn round_robin_groups_preserve_roots_columns_and_visible_highlights() {
        let page = serde_json::from_value(json!({
            "generation": 1, "returnedMatches": 3, "hasMore": false,
            "scopeStatus": "ambiguous", "updating": true,
            "coverage": {"unreadable": 1, "tooLarge": 0, "binary": 2, "lossy": 0},
            "files": [
                {"root":"A","path":"角色.cpp","matches":[
                    {"line":9,"column":541,"text":"…猫🦉Tick()","after":["    Tick()"]}]},
                {"root":"B","path":"角色.cpp","matches":[
                    {"line":1,"column":1,"text":"TICK()"}]},
                {"root":"A","path":"角色.cpp","matches":[
                    {"line":120,"column":2,"text":"\ttick()"}]}
            ]
        }))
        .unwrap();
        let mut args = SearchRequest::new("tick");
        args.case_sensitive = false;
        args.context_lines = 1;
        let output = report(page, &args).body;
        let layout = output.layout.unwrap();
        assert_eq!((layout.matches, layout.files), (3, 2));
        assert_eq!(output.text.matches("A/角色.cpp").count(), 1);
        assert!(output.text.find("120:2").unwrap() < output.text.find("B/角色.cpp").unwrap());
        assert!(output.text.contains("9:541") && output.text.contains("索引正在更新"));
        assert!(output.text.contains("多个已收录文件"));
        assert!(output.text.contains("无法读取 1  ·  二进制 2"));
        for (prefix, _) in output.text.lines().filter_map(|s| s.split_once("│ ")) {
            assert_eq!(prefix.chars().count() + 2, layout.gutter);
        }
        let units: Vec<_> = output.text.replace("\r\n", "\r").encode_utf16().collect();
        let highlights: Vec<_> = layout
            .spans
            .iter()
            .filter(|(_, style)| *style == Style::Keyword)
            .map(|(range, _)| String::from_utf16(&units[range.clone()]).unwrap())
            .collect();
        assert_eq!(highlights, ["Tick", "tick", "TICK"]);
    }
}
