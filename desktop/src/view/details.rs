use super::*;

impl Scene<'_, '_> {
    pub(super) fn resources(&mut self) {
        let x = self.margin;
        let compact = self.h < 620.;
        let top = if compact { 83. } else { 94. };
        let y = top + if compact { 50. } else { 60. };
        let w = self.w - 2. * x;
        let h = self.h - FOOT - y - if compact { 14. } else { 22. };
        self.c.text(rect(x, top, w * 0.5, 38.), "资源监控", Bold(24), INK, Left);
        self.c.text(rect(x + w * 0.5, top, w * 0.5, 38.), "窗口可见时每秒采样，收起后暂停", Ui(13), GRAY, Right);
        let gap = if compact { 14. } else { 20. };
        let split = (w * 0.55).round();
        let upper = (h * 0.57).round();
        self.history(rect(x, y, split - gap, upper));
        self.payload(rect(x + split, y, w - split, upper));
        let bottom = rect(x, y + upper + gap, w, h - upper - gap);
        self.card(bottom);
        let metrics = self.v.controller.report();
        let t = metrics.map(|r| r.initial_build.as_secs_f64()).unwrap_or(0.);
        let elapsed = if metrics.is_none() { "—".to_owned() }
            else if t < 1. { format!("{:.0} ms", t * 1000.) } else { format!("{t:.2} s") };
        let coverage = metrics.map(|r| r.stats.coverage).unwrap_or_default();
        let header_h = (bottom.h * 0.31).clamp(40., 62.);
        self.c.text(rect(x + 20., bottom.y, 180., header_h), "构建与收录情况", Bold(16), INK, Left);
        let detail = metrics.map(|r| format!("第 {} 版   ·   {} 个索引段", grouped(r.stats.generation),
            grouped(r.stats.segments))).unwrap_or_else(|| "暂无已发布的索引".into());
        self.c.text(rect(x + 206., bottom.y, w - 226., header_h), detail, Ui(13), GRAY, Right);
        self.c.fill(rect(x + 20., bottom.y + header_h, w - 40., 1.), 0., LINE);
        let items = [
            ("首次建库耗时", elapsed),
            ("无法读取", grouped(coverage.unreadable)),
            ("超出大小限制", grouped(coverage.too_large)),
            ("二进制文件", grouped(coverage.binary)),
            ("有损解码", grouped(coverage.lossy)),
        ];
        let step = w / items.len() as f32;
        let cy = bottom.y + (header_h + bottom.h) * 0.5;
        for (i, (title, value)) in items.iter().enumerate() {
            let xx = x + step * i as f32;
            if i != 0 { self.c.fill(rect(xx, cy - 20., 1., 40.), 0., LINE); }
            self.c.text(rect(xx, cy - 26., step, 24.), title, Ui(13), GRAY, Center);
            self.c.text(rect(xx, cy - 2., step, 31.), value, Number(21), INK, Center);
        }
    }

    fn history(&mut self, area: Rect) {
        self.card(area);
        let (x, w, y) = (area.x + 20., area.w - 40., area.y);
        let history = &self.v.history;
        let compact = area.h < 250.;
        let mem = history.back().map(|(_, m)| *m).unwrap_or_default();
        self.c.text(rect(x, y + 11., w, 30.), "进程内存", Bold(16), INK, Left);
        self.c.text(rect(x, y + 11., w, 30.), "最近 60 秒", Ui(12), GRAY, Right);
        let row = if compact { 44. } else { 56. };
        for (i, (name, value, color)) in [
            ("工作集", mem.working, BLUE), ("私有提交", mem.private, VIOLET),
        ].into_iter().enumerate() {
            let left = x + i as f32 * (w * 0.5 + 4.);
            self.c.dot(left + 4., y + row + 11., 3.8, color);
            self.c.text(rect(left + 15., y + row, w * 0.5 - 15., 22.), name, Ui(13), GRAY, Left);
            self.c.text(rect(left, y + row + 20., w * 0.5, 33.), bytes(value), Number(22), INK, Left);
        }
        let baseline = y + area.h - 34.;
        let chart_h = (baseline - y - row - 63.).max(16.);
        let left = x + 62.;
        let width = w - 62.;
        let maximum = history.iter().map(|(_, m)| m.working.max(m.private)).max().unwrap_or(0);
        let max = (maximum + maximum / 5).max(1 << 20).div_ceil(1 << 20) << 20;
        for part in [0., 0.5, 1.] {
            let y = baseline - part * chart_h;
            self.c.fill(rect(left, y, width, 1.), 0., LINE);
            if part != 0.5 || chart_h > 55. {
                let label = if part == 0. { "0".to_owned() } else { bytes((max as f32 * part) as usize) };
                self.c.text(rect(x - 5., y - 10., 60., 20.), label, Number(11), GRAY, Right);
            }
        }
        self.c.text(rect(left, baseline + 4., 90., 22.), "60 秒前", Ui(11), GRAY, Left);
        self.c.text(rect(left + width - 60., baseline + 4., 60., 22.), "现在", Ui(11), GRAY, Right);
        if let Some(&(now, _)) = history.back() {
            for (private, color) in [(true, VIOLET), (false, BLUE)] {
                let points: Vec<_> = history.iter().map(|&(t, m)| {
                    let elapsed = now.duration_since(t).as_secs_f32().min(60.);
                    let used = if private { m.private } else { m.working };
                    (left + width * (1. - elapsed / 60.), baseline - chart_h * used as f32 / max as f32)
                }).collect();
                self.c.line(&points, color, 2.);
                if let Some(&(x, y)) = points.last() { self.c.dot(x, y, 3., color); }
            }
        }
    }

    fn payload(&mut self, area: Rect) {
        self.card(area);
        let (x, w, y) = (area.x + 20., area.w - 40., area.y);
        let report = self.v.controller.report();
        let total = report.map_or(0, |r| r.payload_bytes());
        self.c.text(rect(x, y + 11., w, 30.), "索引内存构成", Bold(16), INK, Left);
        self.c.text(rect(x, y + 11., w, 30.), bytes(total), Number(18), INK, Right);
        let items = [
            ("解码源码", report.map_or(0, |r| r.stats.source_bytes), BLUE),
            ("倒排表文件编号", report.map_or(0, |r| r.stats.posting_bytes), VIOLET),
            ("短词存在表", report.map_or(0, |r| r.roots.iter().map(|s| s.short_term_bytes).sum()), TEAL),
        ];
        let compact = area.h < 250.;
        let bar_y = y + if compact { 47. } else { 60. };
        let mut prev = x;
        self.c.fill(rect(x, bar_y, w, 11.), 5., LINE);
        let step = ((area.h - (bar_y - y) - 65.) / 3.).clamp(23., 52.);
        for (i, (title, amount, color)) in items.into_iter().enumerate() {
            if amount != 0 {
                let width = w * amount as f32 / total as f32;
                self.c.fill(rect(prev, bar_y, width, 11.), 2., color);
                prev += width;
            }
            let cy = bar_y + 22. + (i as f32 + 0.5) * step;
            self.c.fill(rect(x, cy - 4., 9., 9.), 2., color);
            self.c.text(rect(x + 18., cy - 12., w - 136., 24.), title, Ui(13), TEXT, Left);
            self.c.text(rect(x + w - 112., cy - 12., 112., 24.), bytes(amount), Number(15), INK, Right);
        }
        let bottom = y + area.h;
        self.c.fill(rect(x, bottom - 41., w, 1.), 0., LINE);
        self.c.text(rect(x, bottom - 38., w, 34.), "不含路径、字典、分配器和界面开销。", Ui(12), GRAY, Left);
    }

    pub(super) fn connection(&mut self) {
        let x = self.margin;
        let compact = self.h < 620.;
        let y = if compact { 83. } else { 94. };
        let w = self.w - 2. * x;
        self.c.text(rect(x, y, w * 0.5, 38.), "MCP 连接", Bold(24), INK, Left);
        self.button(Action::CopyConfig, rect(x + w - 122., y, 122., 38.), Icon::Copy, "复制配置", true);
        let top = y + if compact { 50. } else { 60. };
        let h = self.h - top - FOOT - if compact { 14. } else { 22. };
        let split = (w * 0.33).clamp(239., 355.);
        let gap = if self.w < 900. { 14. } else { 20. };
        let left = rect(x, top, w - split - gap, h);
        let right = rect(x + w - split, top, split, h);
        self.card(left);
        self.card(right);
        self.c.text(rect(x + 20., top, 160., 62.), "客户端配置", Bold(16), INK, Left);
        self.segment(rect(left.x + left.w - 214., top + 14., 194., 34.),
            &[(Action::Format(false), "JSON"), (Action::Format(true), "Codex TOML")], Action::Format(self.v.toml));
        let code = rect(x + 18., top + 64., left.w - 36., h - 120.);
        self.c.fill(code, 10., 0x182338);
        let config = model::client_config(self.v.toml);
        let size = if code.w < 500. { 12 } else { 14 };
        let columns = ((code.w - 34.) / (size as f32 * 0.60)).max(12.) as usize;
        let lines = code_lines(&config, columns);
        let line_height = ((code.h - 20.) / lines.len() as f32).clamp(size as f32 + 2., 25.);
        for (i, (line, command)) in lines.iter().enumerate() {
            let color = if *command { 0x8cdec7 } else { 0xe0eaff };
            let r = rect(code.x + 15., code.y + 10. + i as f32 * line_height, code.w - 30., line_height);
            if r.y + r.h + line_height > code.y + code.h && i + 1 < lines.len() {
                self.c.text(r, "…", Mono(size), color, Left);
                break;
            }
            self.c.text(r, line, Mono(size), color, Left);
        }
        self.c.text(rect(x + 20., top + h - 52., left.w - 40., 44.), "合并到客户端现有配置中，保留其他服务。", Ui(13), GRAY, Left);
        let (xx, ww) = (right.x + 20., right.w - 40.);
        self.c.text(rect(xx, top, ww, 62.), "本机共享服务", Bold(16), INK, Left);
        let online = self.v.controller.connected();
        let items = [
            ("管道状态", if online { "正在监听".to_owned() } else { "不可用".to_owned() }),
            ("管道名称", model::PIPE.to_owned()),
            ("已连接会话", format!("{} / {}", self.v.controller.clients, MAX_CLIENTS)),
        ];
        let step = if compact { 35. } else { 46. };
        for (i, (title, value)) in items.iter().enumerate() {
            let y = top + 56. + i as f32 * step;
            self.c.text(rect(xx, y, ww, step), title, Ui(13), GRAY, Left);
            let fg = if i == 0 { if online { TEAL } else { RED } } else { INK };
            self.c.text(rect(xx, y, ww, step), value, if i == 0 { Ui(13) } else { Number(15) }, fg, Right);
        }
        let rule_y = top + 68. + 3. * step;
        self.c.fill(rect(xx, rule_y, ww, 1.), 0., LINE);
        self.c.text(rect(xx, rule_y + 11., ww, 30.), "连接说明", Bold(14), INK, Left);
        for (i, line) in [
            "客户端可先于面板启动。",
            "关闭窗口后仍可继续检索。",
            "重开面板后，下次调用自动重连。",
            "仅在可信电脑上共享源码。",
        ].into_iter().enumerate() {
            let y = rule_y + 43. + i as f32 * if compact { 23. } else { 30. };
            self.c.text(rect(xx, y, ww, 22.), line, Ui(13), GRAY, Left);
        }
    }
}

/// Soft wrap long install paths, leaving the actual clipboard data untouched.
fn code_lines(text: &str, columns: usize) -> Vec<(String, bool)> {
    let mut result = Vec::new();
    for line in text.lines() {
        let command = line.contains("command");
        let mut current = String::new();
        let mut width = 0;
        for ch in line.chars() {
            let used = if ch.is_ascii() { 1 } else { 2 };
            if width + used > columns {
                result.push((current, command));
                current = "        ".to_owned();
                width = 8;
            }
            current.push(ch);
            width += used;
        }
        result.push((current, command));
    }
    result
}
