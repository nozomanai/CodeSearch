use super::*;

impl Scene<'_, '_> {
    pub(super) fn search(&mut self) {
        let x = self.margin;
        let w = self.w - 2. * x;
        let compact = self.h < 620.;
        let y = if compact { 83. } else { 94. };
        self.c
            .text(rect(x, y, 110., 38.), "搜索测试", Bold(24), INK, Left);
        let tag = rect(x + 114., y + 7., 126., 25.);
        self.c.fill(tag, 6., SKY);
        self.c.text(tag, "search_source", Mono(14), BLUE, Center);
        self.dropdown(
            Action::ProtocolMenu,
            rect(x + w - 134., y, 134., 38.),
            "MCP 协议测试",
        );
        let top = y + if compact { 50. } else { 60. };
        let h = self.h - top - FOOT - if compact { 14. } else { 22. };
        let split = (w * 0.34).round().clamp(292., 380.);
        let gap = if self.w < 900. { 14. } else { 20. };
        self.search_form(rect(x, top, split, h));
        self.search_output(rect(x + split + gap, top, w - split - gap, h));
    }

    fn dropdown(&mut self, action: Action, r: Rect, text: &str) {
        let hover = self.target(action, r, text);
        self.c
            .border(r, 7., WHITE, if hover { BLUE } else { BORDER });
        self.c.text(
            rect(r.x + 11., r.y, r.w - 36., r.h),
            text,
            Ui(13),
            TEXT,
            Left,
        );
        self.c
            .icon(Icon::Down, r.x + r.w - 23., r.y + r.h / 2. - 7., 14., GRAY);
    }

    fn option(&mut self, action: Action, r: Rect, name: &str, checked: bool) {
        let state = if checked { "已选中" } else { "未选中" };
        let hover = self.target(action, r, format!("{name}，{state}"));
        let check = rect(r.x, r.y + r.h / 2. - 8., 16., 16.);
        if checked {
            self.c.fill(check, 4., BLUE);
            self.c
                .icon(Icon::Check, check.x + 1., check.y + 1., 14., WHITE);
        } else {
            self.c
                .border(check, 4., WHITE, if hover { BLUE } else { LIGHT });
        }
        self.c.text(
            rect(r.x + 23., r.y, r.w - 23., r.h),
            name,
            Ui(13),
            if hover { BLUE } else { TEXT },
            Left,
        );
    }

    fn input(&mut self, field: Field, area: Rect) {
        let f = &self.v.probe.form;
        let value = match field {
            Field::Query => &f.query,
            Field::Path => &f.path,
            Field::Limit => &f.limit,
            Field::PerFile => &f.per_file,
            Field::Context => &f.context,
            Field::Cursor => &f.cursor,
            Field::Output | Field::Extensions | Field::IgnoreDirs | Field::IgnorePatterns => return,
        };
        let border = if self.v.focus == Some(field) {
            BLUE
        } else {
            BORDER
        };
        self.c.border(area, 7., WHITE, border);
        let mut edit = area.inset(10., (area.h - 20.) / 2.);
        if field == Field::Query {
            self.c.icon(
                Icon::Search,
                area.x + 11.,
                area.y + area.h / 2. - 9.,
                18.,
                GRAY,
            );
            edit.x += 26.;
            edit.w -= 26.;
        }
        self.target(Action::Edit(field), edit, value.clone());
    }

    fn search_form(&mut self, r: Rect) {
        self.card(r);
        let pad = if r.w < 320. { 16. } else { 20. };
        let x = r.x + pad;
        let w = r.w - 2. * pad;
        let gap = ((r.h - 2. * pad - 260.) / 6.).clamp(6., 28.);
        let mut y = r.y + pad;
        self.input(Field::Query, rect(x, y, w - 88., 38.));
        self.option(
            Action::MultiQuery,
            rect(x + w - 78., y, 78., 38.),
            "多词 OR",
            self.v.probe.form.multi_query,
        );
        y += 38. + gap;
        self.option(
            Action::CaseSensitive,
            rect(x, y, w * 0.35, 26.),
            "区分大小写",
            self.v.probe.form.case_sensitive,
        );
        self.option(
            Action::WholeWord,
            rect(x + w * 0.35, y, w * 0.30, 26.),
            "整词匹配",
            self.v.probe.form.whole_word,
        );
        self.option(
            Action::MergeContext,
            rect(x + w * 0.65, y, w * 0.35, 26.),
            "合并上下文",
            self.v.probe.form.blocks,
        );
        y += 26. + gap;
        self.c
            .text(rect(x, y, 54., 34.), "根目录", Ui(13), TEXT, Left);
        let root = self
            .v
            .probe
            .form
            .root
            .clone()
            .unwrap_or_else(|| "全部目录".into());
        self.dropdown(Action::RootMenu, rect(x + 58., y, w - 58., 34.), &root);
        y += 34. + gap;
        let exact = self.v.probe.form.exact;
        self.dropdown(
            Action::PathMenu,
            rect(x, y, 94., 34.),
            if exact {
                "指定文件"
            } else {
                "通配路径"
            },
        );
        self.input(Field::Path, rect(x + 102., y, w - 102., 34.));
        y += 34. + gap;
        let col = (w - 16.) / 3.;
        for (i, (field, name)) in [
            (Field::Limit, "每页行数"),
            (Field::PerFile, "每文件每轮"),
            (Field::Context, "上下文行数"),
        ]
        .into_iter()
        .enumerate()
        {
            let left = x + i as f32 * (col + 8.);
            self.c
                .text(rect(left, y, col, 20.), name, Ui(12), GRAY, Left);
            self.input(field, rect(left, y + 24., col, 34.));
        }
        y += 58. + gap;
        self.c
            .text(rect(x, y, 54., 34.), "游标", Ui(13), TEXT, Left);
        self.input(Field::Cursor, rect(x + 58., y, w - 58., 34.));
        y += 34. + gap;
        self.button(
            Action::ResetTest,
            rect(x, y, 90., 36.),
            Icon::Refresh,
            "重置",
            false,
        );
        let run = rect(x + 100., y, w - 100., 36.);
        if self.v.probe.busy() || self.v.controller.busy() {
            self.c.fill(run, 8., SKY);
            self.c.text(run, "请稍候…", Ui(14), BLUE, Center);
        } else {
            self.button(Action::Test(Call::Search), run, Icon::Search, "搜索", true);
        }
    }

    fn search_output(&mut self, r: Rect) {
        self.card(r);
        let x = r.x + 16.;
        let w = r.w - 32.;
        let y = r.y + 14.;
        let bottom = r.y + r.h;
        let Some(report) = &self.v.probe.report else {
            let cy = r.y + r.h * 0.5;
            let (title, hint) = if self.v.probe.busy() {
                ("正在请求 MCP…", "等待本机服务响应")
            } else if !self.v.controller.running() {
                ("尚未启动索引", "请在「索引管理」中添加目录或启动索引。")
            } else if self.v.probe.form.multi_query {
                (
                    "用 | 分隔多个关键词",
                    "例如 Tick | BeginPlay，最多 8 个，匹配任意一个即可。",
                )
            } else {
                (
                    "输入关键词开始搜索",
                    "按 Enter 搜索单行文本，保留首尾空格。",
                )
            };
            self.c.dot(r.x + r.w / 2., cy - 38., 30., SKY);
            self.c
                .icon(Icon::Search, r.x + r.w / 2. - 15., cy - 53., 30., BLUE);
            self.c
                .text(rect(x, cy + 6., w, 27.), title, Bold(16), TEXT, Center);
            self.c
                .text(rect(x, cy + 36., w, 24.), hint, Ui(13), GRAY, Center);
            return;
        };
        let color = if report.failed { RED } else { TEAL };
        let title = report.title.clone();
        let output = self.v.probe.output;
        let layout = self.v.probe.document().and_then(|doc| doc.layout.clone());
        let json_lines = layout.as_ref().and_then(|layout| layout.json_lines);
        let can_decode = output == Output::Response && report.payload.is_some();
        let time = report
            .elapsed
            .map(|d| format!("{:.2} ms", d.as_secs_f64() * 1000.))
            .unwrap_or_default();
        let generation = report.generation;
        let next = report.next.is_some();
        let page = self.v.probe.page();
        self.segment(
            rect(x, y, (w - 94.).min(270.), 34.),
            &[
                (Action::Output(Output::Result), "结果"),
                (Action::Output(Output::Request), "请求 JSON"),
                (Action::Output(Output::Response), "响应 JSON"),
            ],
            Action::Output(output),
        );
        let text = self.v.probe.text().to_owned();
        if !text.is_empty() {
            self.button(
                Action::CopyOutput,
                rect(x + w - 84., y, 84., 34.),
                Icon::Copy,
                "复制",
                false,
            );
        }
        if let Some(lines) = json_lines.filter(|_| output != Output::Result) {
            let decoded = can_decode && self.v.probe.payload_only;
            let (label, width) = if decoded {
                ("content[0].text", 122.)
            } else {
                ("JSON-RPC 2.0", 102.)
            };
            let tag = rect(x, y + 45., width, 23.);
            self.c.fill(tag, 6., if decoded { MINT } else { SKY });
            self.c.text(
                tag,
                label,
                Mono(13),
                if decoded { TEAL } else { BLUE },
                Center,
            );
            let space = if can_decode { 134. } else { 0. };
            self.c.text(
                rect(x + width + 12., y + 35., w - width - 12. - space, 42.),
                format!("{} 行  ·  {}", grouped(lines), bytes(text.len())),
                Ui(12),
                GRAY,
                Left,
            );
            if can_decode {
                self.option(
                    Action::PayloadOnly,
                    rect(x + w - 128., y + 40., 128., 32.),
                    "仅看内层 JSON",
                    decoded,
                );
            }
        } else if let Some(stats) = layout.as_ref().filter(|_| json_lines.is_none()) {
            self.c.icon(Icon::Search, x + 1., y + 48., 16., BLUE);
            self.c.text(
                rect(x + 24., y + 35., 100., 42.),
                format!("本页匹配 {} 行", stats.matches),
                Bold(13),
                INK,
                Left,
            );
            self.c.fill(rect(x + 125., y + 49., 1., 14.), 0., BORDER);
            self.c.icon(Icon::Files, x + 140., y + 48., 16., GRAY);
            self.c.text(
                rect(x + 162., y + 35., 88., 42.),
                format!("{} 个文件", stats.files),
                Ui(13),
                TEXT,
                Left,
            );
            self.c.text(
                rect(x + w - 120., y + 35., 120., 42.),
                &time,
                Ui(13),
                GRAY,
                Right,
            );
        } else {
            self.c.dot(x + 5., y + 56., 3.5, color);
            self.c.text(
                rect(x + 16., y + 37., w - 16., 38.),
                &title,
                Ui(13),
                color,
                Left,
            );
        }
        let mut body = rect(x, y + 88., w, bottom - y - 146.);
        if json_lines.is_some() {
            let panel = rect(x, y + 77., w, bottom - y - 125.);
            self.c.border(panel, 8., JSON_BG, LINE);
            body = panel.inset(11., 8.);
        } else {
            self.c.fill(rect(x, y + 77., w, 1.), 0., LINE);
            self.c.fill(rect(x, bottom - 48., w, 1.), 0., LINE);
        }
        if layout
            .as_ref()
            .is_some_and(|layout| layout.show_empty_icon())
        {
            let cx = x + w / 2.;
            let cy = body.y + body.h / 2. - 35.;
            self.c.dot(cx, cy, 27., SKY);
            self.c.icon(Icon::Search, cx - 13., cy - 13., 26., BLUE);
            body.h = body.h / 2. - 10.;
            body.y = cy + 45.;
        }
        if text.is_empty() {
            self.c
                .text(body, "本次测试没有对应的 JSON。", Ui(13), GRAY, Center);
        } else {
            self.targets.push(Target {
                action: Action::Edit(Field::Output),
                area: body,
                label: text,
                layout,
            });
        }
        if let Some(g) = generation {
            self.c.icon(Icon::Layers, x + 1., bottom - 32., 16., GRAY);
            self.c.text(
                rect(x + 23., bottom - 48., w - 163., 48.),
                if json_lines.is_some() {
                    format!("索引 v{g}   ·   {time}")
                } else {
                    format!("索引 v{g}")
                },
                Ui(12),
                GRAY,
                Left,
            );
        } else if json_lines.is_some() && output != Output::Result {
            self.c.dot(x + 5., bottom - 24., 3.5, color);
            let right = if page > 1 { 140. } else { 0. };
            self.c.text(
                rect(x + 16., bottom - 48., w - right - 114., 48.),
                title,
                Ui(12),
                color,
                Left,
            );
            self.c.text(
                rect(x + w - right - 98., bottom - 48., 98., 48.),
                time,
                Ui(12),
                GRAY,
                Right,
            );
        } else {
            self.c.text(
                rect(x, bottom - 48., w - 140., 48.),
                time,
                Ui(12),
                GRAY,
                Left,
            );
        }
        if generation.is_some() || page > 1 {
            self.c.text(
                rect(x + w - 106., bottom - 48., 74., 48.),
                format!("第 {page} 页"),
                Ui(13),
                TEXT,
                Center,
            );
            for (xx, call, icon, title, enabled) in [
                (x + w - 138., Call::Previous, Icon::Left, "上一页", page > 1),
                (x + w - 32., Call::Next, Icon::Right, "下一页", next),
            ] {
                let area = rect(xx, bottom - 40., 32., 32.);
                if enabled {
                    let hover = self.target(Action::Test(call), area, title);
                    self.c.fill(area, 7., if hover { SKY } else { HOVER });
                }
                self.c.icon(
                    icon,
                    xx + 7.,
                    bottom - 33.,
                    18.,
                    if enabled { BLUE } else { 0xc6cede },
                );
            }
        }
    }
}
