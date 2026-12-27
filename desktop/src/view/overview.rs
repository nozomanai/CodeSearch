use super::*;

impl Scene<'_, '_> {
    pub(super) fn overview(&mut self) {
        let x = self.margin;
        let width = self.w - x * 2.;
        let short = self.h < 620.;
        let y = if short { 83. } else { 94. };
        self.c.text(rect(x, y, 130., 38.), "索引概览", Bold(24), INK, Left);
        let has_dirs = !self.v.controller.directories().is_empty();
        let start = self.w - x - 142.;
        self.pick_button(rect(start, y, 142., 38.), if has_dirs { "添加目录" } else { "创建索引" });
        let mut info_end = start - 16.;
        if has_dirs && !self.v.controller.busy() {
            let active = self.v.controller.running();
            let restart = active || !self.v.controller.stopped();
            self.button(Action::Rebuild, rect(start - 122., y, 110., 38.),
                if restart { Icon::Refresh } else { Icon::Play },
                if restart { "重建索引" } else { "启动索引" }, false);
            info_end -= 122.;
            if active {
                self.button(Action::Stop, rect(start - 244., y, 110., 38.), Icon::Stop, "停止索引", false);
                info_end -= 122.;
            }
        }
        let controller = &self.v.controller;
        let (detail, color) = if controller.busy() {
            ("正在应用索引配置…".to_owned(), BLUE)
        } else if controller.directories().iter().any(|d| d.root.is_none()) {
            ("存在不可用目录，恢复后请重建索引".to_owned(), GOLD)
        } else {
            match &controller.status {
                Some(IndexStatus::Scanning { found }) => (format!("扫描中，已发现 {} 个文件", grouped(*found)), BLUE),
                Some(IndexStatus::Reading { done, total }) => (format!("正在读取   {} / {}", grouped(*done), grouped(*total)), BLUE),
                Some(IndexStatus::Building { done, total }) => (format!("正在建库   {} / {}", grouped(*done), grouped(*total)), BLUE),
                Some(IndexStatus::Ready(report)) if report.updating => ("正在同步文件变更…".to_owned(), BLUE),
                Some(IndexStatus::Ready(report)) => {
                    let seconds = report.published.elapsed().unwrap_or_default().as_secs();
                    let ago = match seconds {
                        0..=59 => "刚刚更新".to_owned(),
                        60..=3599 => format!("{} 分钟前更新", seconds / 60),
                        3600..=86399 => format!("{} 小时前更新", seconds / 3600),
                        _ => format!("{} 天前更新", seconds / 86400),
                    };
                    (ago, GRAY)
                }
                Some(IndexStatus::Failed) => ("索引异常，请尝试重建".to_owned(), RED),
                None if controller.stopped() => ("已停止监听并释放索引".to_owned(), GRAY),
                None => (String::new(), GRAY),
            }
        };
        self.c.text(rect(x + 114., y + 3., info_end - x - 114., 36.), detail, Ui(13), color, Left);
        let metrics_y = y + if short { 51. } else { 60. };
        let metrics_h = if short { 89. } else { 107. };
        let gap = if self.w < 900. { 12. } else { 16. };
        let col = (width - 3. * gap) / 4.;
        let report = controller.report();
        let memory = self.v.history.back().map(|(_, m)| bytes(m.working)).unwrap_or_else(|| "—".to_owned());
        let cards = [
            ("索引目录", grouped(controller.directories().len()), Icon::Folder, BLUE, SKY),
            ("收录文件", grouped(report.map_or(0, |r| r.stats.files)), Icon::Files, TEAL, MINT),
            ("索引内存", bytes(report.map_or(0, |r| r.payload_bytes())), Icon::Layers, VIOLET, LILAC),
            ("进程工作集", memory, Icon::Chip, GOLD, SAND),
        ];
        for (i, (title, value, icon, fg, bg)) in cards.into_iter().enumerate() {
            let area = rect(x + i as f32 * (col + gap), metrics_y, col, metrics_h);
            self.card(area);
            let padding = if col < 205. { 15. } else { 20. };
            let icon_y = area.y + if short { 12. } else { 17. };
            let left = area.x + padding;
            self.c.fill(rect(area.x + col - padding - 34., icon_y, 34., 34.), 10., bg);
            self.c.icon(icon, area.x + col - padding - 27., icon_y + 7., 20., fg);
            self.c.text(rect(left, icon_y, col - 2. * padding - 37., 26.), title, Ui(14), GRAY, Left);
            let font_size = if col < 205. || short { 25 } else { 30 };
            self.c.text(rect(left, area.y + metrics_h - if short { 47. } else { 57. },
                col - 2. * padding, 39.), value, Number(font_size), INK, Left);
        }
        let top = metrics_y + metrics_h + if short { 15. } else { 22. };
        let area = rect(x, top, width, self.h - top - FOOT - if short { 14. } else { 22. });
        self.card(area);
        if self.v.draft.is_some() && !self.v.saving_settings {
            self.settings_editor(area);
        } else {
            let height = if short { 60. } else { 68. };
            let half = width * 0.5;
            let extensions = self.v.controller.extensions();
            self.setting_summary(rect(x, top, half, height), Action::EditExtensions,
                "文件后缀", extensions.len(), extensions.join(", "));
            let rules = self.v.controller.ignore_rules();
            let count = rules.directories.len() + rules.patterns.len();
            let preview = if count == 0 {
                "未设置目录名或路径规则".to_owned()
            } else {
                rules.directories.iter().take(2).chain(&rules.patterns)
                    .chain(rules.directories.iter().skip(2))
                    .take(12).map(String::as_str).collect::<Vec<_>>().join(", ")
            };
            self.setting_summary(rect(x + half, top, half, height), Action::EditIgnoreRules,
                "忽略规则", count, preview);
            self.c.fill(rect(x + half, top + 12., 1., height - 24.), 0., LINE);
            self.c.fill(rect(x + 20., top + height - 1., width - 40., 1.), 0., LINE);
            self.table(rect(x, top + height, width, area.h - height));
        }
    }

    fn setting_summary(&mut self, area: Rect, action: Action, title: &str, count: usize, preview: String) {
        let x = area.x + 20.;
        let right = area.x + area.w - 20.;
        let mid = area.y + area.h * 0.5;
        self.c.text(rect(x, mid - 23., 72., 24.), title, Bold(15), INK, Left);
        let number = grouped(count);
        let badge = rect(x + 70., mid - 21., number.len() as f32 * 8. + 15., 20.);
        self.c.fill(badge, 7., SKY);
        self.c.text(badge, number, Number(13), BLUE, Center);
        self.c.text(rect(x, mid + 1., right - x - 92., 22.), preview, Ui(13), GRAY, Left);
        if !self.v.controller.busy() {
            self.button(action, rect(right - 80., mid - 16., 80., 32.), Icon::Edit, "编辑", false);
        }
    }

    fn settings_editor(&mut self, area: Rect) {
        let x = area.x + 20.;
        let w = area.w - 40.;
        let right = x + w;
        let bottom = area.y + area.h;
        let column = (w - 20.) * 0.5;
        let fields = match &self.v.draft {
            Some(SettingsDraft::Extensions(text)) => vec![
                (Field::Extensions, x, w, "编辑文件后缀", "用逗号、空格或换行分隔，可带点号，例如 .cpp, h, ini", text.clone()),
            ],
            Some(SettingsDraft::Ignore { directories, patterns }) => vec![
                (Field::IgnoreDirs, x, column, "忽略目录名", "任意层级，用逗号或换行分隔", directories.clone()),
                (Field::IgnorePatterns, x + column + 20., column, "忽略路径", "每行一个相对路径或通配符", patterns.clone()),
            ],
            None => return,
        };
        for (field, left, width, title, hint, text) in fields {
            self.c.text(rect(left, area.y, 110., 54.), title, Bold(16), INK, Left);
            self.c.text(rect(left + 110., area.y, width - 110., 54.), hint, Ui(13), GRAY,
                if width < 360. { Wrap } else { Right });
            let input = rect(left, area.y + 54., width, area.h - 152.);
            let border = if self.v.focus == Some(field) { BLUE } else { BORDER };
            self.c.border(input, 7., WHITE, border);
            self.target(Action::Edit(field), input.inset(12., 10.), text);
        }
        let hint = if self.v.controller.running() {
            "适用于全部项目和引擎目录。保存后将自动重建索引。"
        } else {
            "适用于全部项目和引擎目录。下次启动索引时生效。"
        };
        self.c.text(rect(x, bottom - 96., w, 36.), hint, Ui(13), GRAY, Left);
        let y = bottom - 54.;
        self.button(Action::ResetSettings, rect(x, y, 116., 36.), Icon::Refresh, "恢复默认", false);
        self.button(Action::CancelSettings, rect(right - 226., y, 84., 36.), Icon::Left, "取消", false);
        if self.v.controller.busy() {
            self.c.text(rect(right - 130., y, 130., 36.), "请稍候…", Ui(14), BLUE, Center);
        } else {
            self.button(Action::SaveSettings, rect(right - 130., y, 130., 36.), Icon::Check, "保存并应用", true);
        }
    }

    fn pick_button(&mut self, area: Rect, title: &str) {
        let menu = rect(area.x + area.w - 34., area.y, 34., area.h);
        let pick = rect(area.x, area.y, area.w - 34., area.h);
        let left_hover = self.target(Action::Pick(false), pick, title);
        let right_hover = self.target(Action::PickMenu, menu, "选择项目或引擎目录");
        self.c.fill(area, 8., if left_hover || right_hover { 0x234cd6 } else { BLUE });
        self.c.icon(Icon::Plus, area.x + 13., area.y + 10., 18., WHITE);
        self.c.text(rect(area.x + 37., area.y, 68., area.h), title, Ui(14), WHITE, Left);
        self.c.fill(rect(menu.x, area.y + 9., 1., area.h - 18.), 0., 0x7895ff);
        self.c.icon(Icon::Down, menu.x + 9., menu.y + 11., 16., WHITE);
    }

    fn table(&mut self, area: Rect) {
        let compact = self.h < 620.;
        let title_h = if compact { 51. } else { 60. };
        let header_h = if compact { 32. } else { 36. };
        let (x, right) = (area.x + 20., area.x + area.w);
        let count = self.v.count();
        self.c.text(rect(x, area.y, 106., title_h), "目录列表", Bold(16), INK, Left);
        let number = grouped(count);
        let badge_width = (number.len() as f32 * 8. + 15.).max(26.);
        let badge = rect(x + 75., area.y + (title_h - 22.) / 2., badge_width, 22.);
        self.c.fill(badge, 7., SKY);
        self.c.text(badge, number, Number(13), BLUE, Center);
        let empty = self.v.controller.directories().is_empty();
        if !empty {
            self.segment(rect(right - 194., area.y + (title_h - 34.) / 2., 176., 34.),
                &[(Action::Filter(Filter::All), "全部"), (Action::Filter(Filter::Projects), "项目"),
                (Action::Filter(Filter::Engines), "引擎")], Action::Filter(self.v.filter));
        } else {
            self.c.text(rect(right - 310., area.y, 290., title_h), "支持拖入多个文件夹", Ui(13), GRAY, Right);
        }
        let y = area.y + title_h;
        self.c.fill(rect(area.x + 1., y, area.w - 2., header_h), 0., 0xf7f9fc);
        let cols = Columns::new(right, area.w);
        for (title, xx, w, align) in [
            ("目录名称与路径", x, cols.kind - x, Left),
            ("类型", cols.kind, 56., Center),
            ("文件数", cols.files - 96., 96., Right),
            ("索引内存", cols.memory - 102., 102., Right),
            ("状态", cols.state, 77., Left),
            ("操作", cols.more, 40., Center),
        ] {
            self.c.text(rect(xx, y, w, header_h), title, Ui(12), GRAY, align);
        }
        let top = y + header_h;
        let height = area.y + area.h - top - 1.;
        if count == 0 {
            self.empty_table(rect(x, top, area.w - 40., height), empty);
            return;
        }
        let row_h = if compact { 55. } else { 63. };
        let paginate = row_h * count as f32 > height;
        let page_h = if paginate { 40. } else { 0. };
        let per_page = ((height - page_h) / row_h).floor().max(1.) as usize;
        self.v.page_size = per_page;
        self.v.first = self.v.first.min(count - 1) / per_page * per_page;
        let first = self.v.first;
        let last = (first + per_page).min(count);
        let visible: Vec<usize> = self.v.controller.directories().iter().enumerate()
            .filter(|(_, d)| self.v.filter.matches(d)).skip(first).take(per_page).map(|(i, _)| i).collect();
        for (row, index) in visible.into_iter().enumerate() {
            let y = top + row as f32 * row_h;
            self.row(index, rect(area.x + 1., y, area.w - 2., row_h), &cols);
            if row + first + 1 < last {
                self.c.fill(rect(x, y + row_h - 1., area.w - 40., 1.), 0., LINE);
            }
        }
        if paginate {
            let y = area.y + area.h - page_h;
            self.c.fill(rect(x, y, area.w - 40., 1.), 0., LINE);
            let summary = format!("第 {} – {} 项，共 {} 项", grouped(first + 1), grouped(last), grouped(count));
            self.c.text(rect(x, y, 340., page_h), summary, Ui(12), GRAY, Left);
            for (xx, action, title, icon, enabled) in [
                (right - 86., Action::Previous, "上一页", Icon::Left, first != 0),
                (right - 50., Action::Next, "下一页", Icon::Right, last != count),
            ] {
                let button = rect(xx, y + 5., 30., 30.);
                if enabled && self.target(action, button, title) {
                    self.c.fill(button, 6., HOVER);
                }
                self.c.icon(icon, xx + 7., y + 12., 16., if enabled { BLUE } else { 0xc6cede });
            }
        }
    }

    fn row(&mut self, index: usize, area: Rect, cols: &Columns) {
        let controller = &self.v.controller;
        let dir = &controller.directories()[index];
        let display = dir.path.display().to_string();
        let name = controller.name(dir);
        let mid = area.y + area.h / 2.;
        let (fg, bg, kind) = if dir.engine { (VIOLET, LILAC, "引擎") } else { (BLUE, SKY, "项目") };
        let stats = dir.root.and_then(|i| controller.report()?.roots.get(i));
        let (state, dot) = if dir.root.is_none() {
            ("不可用", RED)
        } else if controller.busy() {
            ("切换中", BLUE)
        } else if controller.stopped() {
            ("已停止", GRAY)
        } else if let Some(stats) = stats {
            if stats.files == 0 { ("无匹配", GOLD) } else { ("已就绪", TEAL) }
        } else if matches!(controller.status, Some(IndexStatus::Failed) | None) {
            ("异常", RED)
        } else {
            ("索引中", BLUE)
        };
        let file_count = stats.map(|s| grouped(s.files)).unwrap_or_else(|| "—".into());
        let size = stats.map(|s| bytes(s.payload_bytes())).unwrap_or_else(|| "—".into());
        let label = format!("{name}，{display}，{kind}，{file_count} 个文件，{size}，{state}，目录操作");
        let hover = self.target(Action::Row(index), area, label);
        if hover { self.c.fill(area.inset(3., 2.), 7., 0xf5f8ff); }
        let icon_x = area.x + 19.;
        self.c.fill(rect(icon_x, mid - 17., 34., 34.), 9., bg);
        self.c.icon(Icon::Folder, icon_x + 7., mid - 10., 20., fg);
        let left = icon_x + 46.;
        let space = cols.kind - left - 14.;
        self.c.text(rect(left, mid - 22., space, 22.), name, Bold(14), INK, Left);
        self.c.text(rect(left, mid + 1., space, 21.), display, Ui(12), GRAY, Path);
        let tag = rect(cols.kind + 4., mid - 12., 48., 24.);
        self.c.fill(tag, 6., bg);
        self.c.text(tag, kind, Ui(12), fg, Center);
        self.c.text(rect(cols.files - 99., area.y, 99., area.h), file_count, Number(15), TEXT, Right);
        self.c.text(rect(cols.memory - 105., area.y, 105., area.h), size, Number(15), TEXT, Right);
        self.c.dot(cols.state + 4., mid, 3.5, dot);
        self.c.text(rect(cols.state + 14., area.y, 63., area.h), state, Ui(13), dot, Left);
        self.c.icon(Icon::More, cols.more + 10., mid - 10., 20., if hover { BLUE } else { GRAY });
    }

    fn empty_table(&mut self, area: Rect, empty: bool) {
        let cx = area.x + area.w * 0.5;
        let large = area.h >= 205.;
        let hint = area.h >= 125.;
        let mid = area.y + area.h * 0.5;
        let start = mid - if large { 93. } else if hint { 54. } else { 37. };
        if large { self.c.empty_folder(cx, start + 39.); }
        let y = start + if large { 84. } else { 0. };
        let engine = self.v.filter == Filter::Engines;
        let title = if empty { "还没有索引目录" } else if engine { "还没有引擎目录" } else { "还没有项目目录" };
        self.c.text(rect(area.x, y, area.w, 26.), title, Bold(16), TEXT, Center);
        if hint {
            self.c.text(rect(area.x, y + 28., area.w, 23.), "选择或拖入源码文件夹，索引会随文件变更自动更新。",
                Ui(13), GRAY, Center);
        }
        let button = rect(cx - 66., y + if hint { 65. } else { 34. }, 132., 36.);
        self.button(Action::Pick(engine), button, Icon::Folder, "选择文件夹", false);
    }
}

struct Columns {
    kind: f32,
    files: f32,
    memory: f32,
    state: f32,
    more: f32,
}

impl Columns {
    fn new(right: f32, width: f32) -> Self {
        let more = right - 58.;
        let state = more - (width * 0.112).clamp(90., 130.);
        let memory = state - (width * 0.068).clamp(34., 90.);
        let files = memory - (width * 0.146).clamp(120., 200.);
        let kind = files - (width * 0.172).clamp(143., 220.);
        Self { kind, files, memory, state, more }
    }
}
