//! Logical Windows pixels throughout. This module produces both the display
//! and the locations/names of the real, keyboard-accessible Win32 buttons.
use crate::{
    canvas::{Align::*, Canvas, Font::*, Rect, rect},
    icons::Icon,
    model::{self, Controller, Directory},
    probe::{Call, Field, Output, Probe, results::Layout},
};
use codesearch::{IndexStatus, mcp::shared::MAX_CLIENTS};
use std::{collections::VecDeque, sync::Arc, time::{Duration, Instant}};

mod details;
mod overview;
mod search;

const BG: u32 = 0xf5f7fb;
const WHITE: u32 = 0xffffff;
pub const JSON_BG: u32 = 0xf7f9fd;
const INK: u32 = 0x16223b;
const TEXT: u32 = 0x34415b;
const GRAY: u32 = 0x63718b;
const LIGHT: u32 = 0x8491a8;
const BORDER: u32 = 0xdee5ef;
const LINE: u32 = 0xe9edf4;
const BLUE: u32 = 0x345eeb;
const HOVER: u32 = 0xf1f5ff;
const SKY: u32 = 0xeaf1ff;
const TEAL: u32 = 0x008b78;
const MINT: u32 = 0xe2f8f2;
const VIOLET: u32 = 0x7954db;
const LILAC: u32 = 0xf1ecff;
const GOLD: u32 = 0xb66a11;
const SAND: u32 = 0xfff3de;
const RED: u32 = 0xc83c50;
const HEAD: f32 = 68.;
const FOOT: f32 = 42.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Index,
    Resources,
    Connection,
    Search,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Projects,
    Engines,
}

impl Filter {
    fn matches(self, dir: &Directory) -> bool {
        self == Self::All || dir.engine == (self == Self::Engines)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Page(Page),
    ServiceMenu,
    Pick(bool),
    PickMenu,
    Stop,
    Rebuild,
    EditExtensions,
    EditIgnoreRules,
    ResetSettings,
    CancelSettings,
    SaveSettings,
    Row(usize),
    Filter(Filter),
    Previous,
    Next,
    Format(bool),
    CopyConfig,
    Edit(Field),
    MultiQuery,
    CaseSensitive,
    WholeWord,
    MergeContext,
    RootMenu,
    PathMenu,
    ProtocolMenu,
    Test(Call),
    ResetTest,
    Output(Output),
    PayloadOnly,
    CopyOutput,
    Problem,
}

#[derive(PartialEq, Clone)]
pub struct Target {
    pub action: Action,
    pub area: Rect,
    pub label: String,
    pub layout: Option<Arc<Layout>>,
}

#[derive(Clone, Copy, Default)]
pub struct Memory {
    pub working: usize,
    pub private: usize,
}

pub enum SettingsDraft {
    Extensions(String),
    Ignore { directories: String, patterns: String },
}

impl SettingsDraft {
    pub fn ignore(rules: &codesearch::IgnoreRules) -> Self {
        Self::Ignore {
            directories: rules.directories.join(", "),
            patterns: rules.patterns.join("\r\n"),
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Extensions(_) => "文件后缀",
            Self::Ignore { .. } => "忽略规则",
        }
    }

    pub fn first_field(&self) -> Field {
        match self {
            Self::Extensions(_) => Field::Extensions,
            Self::Ignore { .. } => Field::IgnoreDirs,
        }
    }
}

#[derive(Default)]
pub struct View {
    pub controller: Controller,
    pub page: Page,
    pub filter: Filter,
    pub first: usize,
    pub page_size: usize,
    pub draft: Option<SettingsDraft>,
    pub saving_settings: bool,
    pub toml: bool,
    pub probe: Probe,
    pub focus: Option<Field>,
    pub hover: Option<Action>,
    pub notice: Option<(String, Instant)>,
    pub history: VecDeque<(Instant, Memory)>,
    pub tray: bool,
}

impl View {
    pub fn sample(&mut self, value: Memory) {
        let now = Instant::now();
        if self.history.back().is_some_and(|(last, _)| now.duration_since(*last) < Duration::from_millis(900)) {
            return;
        }
        while self.history.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(60)) {
            self.history.pop_front();
        }
        self.history.push_back((now, value));
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now() + Duration::from_secs(4)));
    }

    pub fn select(&mut self, page: Page) {
        self.page = page;
        self.focus = match page {
            Page::Search => Some(Field::Query),
            Page::Index => self.draft.as_ref().map(SettingsDraft::first_field),
            _ => None,
        };
        self.hover = None;
    }

    pub fn edit_settings(&mut self, draft: SettingsDraft) {
        self.focus = Some(draft.first_field());
        self.draft = Some(draft);
    }

    pub fn close_settings(&mut self) {
        self.draft = None;
        if self.focus.is_some_and(Field::is_setting) {
            self.focus = None;
        }
    }

    pub fn count(&self) -> usize {
        self.controller.directories().iter().filter(|d| self.filter.matches(d)).count()
    }

    pub fn turn_page(&mut self, next: bool) {
        if self.page == Page::Index && self.draft.is_none() {
            if next {
                if self.first + self.page_size < self.count() { self.first += self.page_size; }
            } else {
                self.first = self.first.saturating_sub(self.page_size);
            }
        }
    }

    pub fn render(&mut self, c: &mut Canvas<'_>) -> Vec<Target> {
        let (w, h) = c.size();
        let margin = if w < 900. { 22. } else { 32. };
        let mut scene = Scene { c, v: self, w, h, margin, targets: Vec::new() };
        scene.c.clear(BG);
        scene.header();
        match scene.v.page {
            Page::Index => scene.overview(),
            Page::Resources => scene.resources(),
            Page::Connection => scene.connection(),
            Page::Search => scene.search(),
        }
        scene.footer();
        scene.targets
    }
}

struct Scene<'a, 'b> {
    c: &'a mut Canvas<'b>,
    v: &'a mut View,
    w: f32,
    h: f32,
    margin: f32,
    targets: Vec<Target>,
}

impl Scene<'_, '_> {
    fn target(&mut self, action: Action, area: Rect, label: impl Into<String>) -> bool {
        self.targets.push(Target { action, area, label: label.into(), layout: None });
        self.v.hover == Some(action)
    }

    fn card(&mut self, area: Rect) {
        self.c.fill(rect(area.x, area.y + 2., area.w, area.h), 13., 0xeef1f7);
        self.c.border(area, 13., WHITE, BORDER);
    }

    fn button(&mut self, action: Action, area: Rect, icon: Icon, title: &str, primary: bool) {
        // Distinguish the two adjacent edit buttons for screen readers.
        let label = match action {
            Action::EditExtensions => "编辑文件后缀",
            Action::EditIgnoreRules => "编辑忽略规则",
            _ => title,
        };
        let hover = self.target(action, area, label);
        let ink = if primary { WHITE } else if hover { BLUE } else { TEXT };
        if primary {
            self.c.fill(area, 8., if hover { 0x234cd6 } else { BLUE });
        } else {
            let border = if hover { 0xafc3fc } else { 0xd4ddeb };
            self.c.border(area, 8., if hover { HOVER } else { WHITE }, border);
        }
        let lead = (area.w - 24. - title.chars().count() as f32 * 14.) * 0.5;
        self.c.icon(icon, area.x + lead, area.y + area.h / 2. - 8.5, 17., ink);
        self.c.text(rect(area.x + lead + 24., area.y, area.w - lead - 25., area.h),
            title, Ui(14), ink, Left);
    }

    fn segment(&mut self, area: Rect, items: &[(Action, &str)], active: Action) {
        self.c.fill(area, 8., 0xf0f3f8);
        let w = (area.w - 6.) / items.len() as f32;
        for (i, &(action, title)) in items.iter().enumerate() {
            let tab = rect(area.x + 3. + i as f32 * w, area.y + 3., w, area.h - 6.);
            let hover = self.target(action, tab, title);
            if active == action {
                self.c.border(tab, 6., WHITE, 0xe2e7ef);
            }
            self.c.text(tab, title, Ui(13), if active == action || hover { BLUE } else { GRAY }, Center);
        }
    }

    fn header(&mut self) {
        let left = self.margin;
        self.c.fill(rect(0., 0., self.w, HEAD), 0., WHITE);
        self.c.fill(rect(0., HEAD - 1., self.w, 1.), 0., BORDER);
        self.c.logo(left, 17., 34.);
        self.c.text(rect(left + 44., 0., 125., HEAD), "CodeSearch", Number(21), INK, Left);
        let compact = self.w < 870.;
        let start = left + if compact { 182. } else { 214. };
        let step = ((self.w - left - 133. - start) / 4.).min(128.);
        self.c.fill(rect(start - 16., 22., 1., 24.), 0., BORDER);
        for (i, (page, icon, title)) in [
            (Page::Index, Icon::Grid, "索引管理"),
            (Page::Resources, Icon::Pulse, "资源监控"),
            (Page::Connection, Icon::Link, "MCP 连接"),
            (Page::Search, Icon::Search, "搜索测试"),
        ].into_iter().enumerate() {
            let x = start + i as f32 * step;
            let area = rect(x, 10., step - 4., HEAD - 20.);
            let hover = self.target(Action::Page(page), area, title);
            let selected = self.v.page == page;
            if hover { self.c.fill(area.inset(1., 4.), 8., HOVER); }
            if selected {
                self.c.fill(rect(x + (step - 90.) * 0.5, HEAD - 3., 86., 3.), 1.5, BLUE);
            }
            let color = if selected || hover { BLUE } else { GRAY };
            let ix = x + (step - 89.) * 0.5;
            self.c.icon(icon, ix, 24.5, 19., color);
            self.c.text(rect(ix + 26., 0., step - 34., HEAD), title,
                if selected { Bold(14) } else { Ui(14) }, color, Left);
        }
        let (state, fg, bg) = status(&self.v.controller);
        let r = rect(self.w - left - 123., 17., 123., 34.);
        let hover = self.target(Action::ServiceMenu, r, format!("{state}，服务菜单"));
        self.c.border(r, 17., bg, if hover { fg } else { bg });
        self.c.dot(r.x + 16., r.y + 17., 3.8, fg);
        self.c.text(rect(r.x + 27., r.y, 71., r.h), state, Ui(13), fg, Center);
        self.c.icon(Icon::Down, r.x + 98., r.y + 10., 14., fg);
    }

    fn footer(&mut self) {
        let (x, y) = (self.margin, self.h - FOOT);
        self.c.fill(rect(0., y, self.w, FOOT), 0., WHITE);
        self.c.fill(rect(0., y, self.w, 1.), 0., BORDER);
        let area = rect(x, y, self.w - 2. * x - 254., FOOT);
        if let Some((msg, until)) = &self.v.notice && *until > Instant::now() {
            self.c.icon(Icon::Check, x, y + 13., 16., TEAL);
            self.c.text(rect(x + 23., y, area.w - 25., FOOT), msg, Ui(13), TEAL, Left);
        } else if let Some(err) = self.v.controller.problem() {
            let note = err.lines().next().unwrap_or_default().to_string();
            self.target(Action::Problem, area, "查看错误详情");
            self.c.text(area, format!("{note}   查看详情"), Ui(13), RED, Left);
        } else {
            let watching = self.v.controller.running();
            self.c.icon(Icon::Eye, x, y + 13., 16., if watching { TEAL } else { LIGHT });
            self.c.text(rect(x + 23., y, 100., FOOT), if watching { "自动监听中" } else { "未开启监听" },
                Ui(12), GRAY, Left);
            self.c.fill(rect(x + 104., y + 14., 1., 14.), 0., BORDER);
            self.c.icon(Icon::Link, x + 122., y + 13., 16., GRAY);
            let mcp = if self.v.controller.connected() {
                format!("MCP 连接   {}", self.v.controller.clients)
            } else { "MCP 未连接".into() };
            self.c.text(rect(x + 145., y, 112., FOOT), mcp, Ui(12), GRAY, Left);
            if let Some(report) = self.v.controller.report() {
                let coverage = report.stats.coverage;
                let skipped = coverage.unreadable + coverage.binary + coverage.too_large;
                if skipped + coverage.lossy > 0 {
                    self.c.text(rect(x + 248., y, area.w - 250., FOOT),
                        format!("跳过 {} 项  ·  有损解码 {} 项", grouped(skipped), grouped(coverage.lossy)),
                        Ui(12), GOLD, Left);
                }
            }
        }
        if self.v.tray {
            self.c.icon(Icon::Tray, self.w - x - 223., y + 13., 16., GRAY);
            self.c.text(rect(self.w - x - 202., y, 202., FOOT),
                "关闭窗口后将在系统托盘继续运行", Ui(12), GRAY, Right);
        } else {
            self.c.text(rect(self.w - x - 250., y, 250., FOOT), "托盘不可用，关闭时最小化到任务栏", Ui(12), GOLD, Right);
        }
    }
}

fn status(controller: &Controller) -> (&'static str, u32, u32) {
    if controller.busy() { return ("正在配置", BLUE, SKY); }
    match &controller.status {
        Some(IndexStatus::Ready(report)) if report.updating => ("正在更新", BLUE, SKY),
        Some(IndexStatus::Ready(_)) => ("服务运行中", TEAL, MINT),
        Some(IndexStatus::Failed) => ("索引异常", RED, 0xffedf0),
        Some(_) => ("正在索引", BLUE, SKY),
        None if controller.stopped() => ("索引已停止", GRAY, LINE),
        None if controller.directories().is_empty() => ("等待创建", GRAY, LINE),
        None => ("目录不可用", GOLD, SAND),
    }
}

fn grouped(n: impl ToString) -> String {
    let digits = n.to_string();
    let mut s = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) { s.push(','); }
        s.push(ch);
    }
    s
}

fn bytes(n: usize) -> String {
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024. && unit < 4 {
        value /= 1024.;
        unit += 1;
    }
    let suffix = ["B", "KiB", "MiB", "GiB", "TiB"][unit];
    let digits = if unit == 0 || value >= 100. { 0 } else if unit >= 3 { 2 } else { 1 };
    format!("{value:.digits$} {suffix}")
}
