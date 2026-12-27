//! Manual tests use the same named pipe, JSON-RPC dispatcher and index as MCP clients.
mod highlight;
mod json_style;
pub mod results;

use anyhow::{Context, Result};
use codesearch::{Page, SearchFormat, SearchRequest, mcp::shared::LocalHost};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

pub const METHODS: &[(&str, &str)] = &[
    ("initialize", "初始化握手"),
    ("server/discover", "服务发现"),
    ("ping", "连通性"),
    ("tools/list", "工具列表"),
    ("resources/list", "资源列表"),
    ("resources/templates/list", "资源模板"),
    ("prompts/list", "提示词列表"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    Search,
    Next,
    Previous,
    Protocol(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Output {
    #[default]
    Result,
    Request,
    Response,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Extensions,
    IgnoreDirs,
    IgnorePatterns,
    Query,
    Path,
    Limit,
    PerFile,
    Context,
    Cursor,
    Output,
}

impl Field {
    pub fn is_setting(self) -> bool {
        matches!(
            self,
            Self::Extensions | Self::IgnoreDirs | Self::IgnorePatterns
        )
    }
}

pub struct Form {
    pub query: String,
    pub multi_query: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub blocks: bool,
    pub root: Option<String>,
    pub exact: bool,
    pub path: String,
    pub limit: String,
    pub per_file: String,
    pub context: String,
    pub cursor: String,
}

impl Default for Form {
    fn default() -> Self {
        let defaults = SearchRequest::new("");
        Self {
            query: String::new(),
            multi_query: false,
            case_sensitive: defaults.case_sensitive,
            whole_word: defaults.whole_word,
            blocks: false,
            root: None,
            exact: false,
            path: String::new(),
            limit: defaults.limit.to_string(),
            per_file: String::new(),
            context: defaults.context_lines.to_string(),
            cursor: String::new(),
        }
    }
}

impl Form {
    fn request(&self) -> Result<Value> {
        let mut args = if self.multi_query {
            SearchRequest::any(self.query.split('|').map(str::trim))
        } else {
            SearchRequest::new(&self.query)
        };
        args.case_sensitive = self.case_sensitive;
        args.whole_word = self.whole_word;
        if self.blocks {
            args.format = SearchFormat::Blocks;
        }
        args.root = self.root.clone();
        if !self.path.is_empty() {
            if self.exact {
                args.file = Some(self.path.clone());
            } else {
                args.file_pattern = Some(self.path.clone());
            }
        }
        if !self.limit.is_empty() {
            args.limit = self.limit.parse().context("每页行数应为 1–50 的整数。")?;
        }
        if !self.per_file.is_empty() {
            args.per_file = Some(
                self.per_file
                    .parse()
                    .context("每文件每轮应为 1–50 的整数。")?,
            );
        }
        if !self.context.is_empty() {
            args.context_lines = self.context.parse().context("上下文应为 0–3 的整数。")?;
        }
        args.cursor = (!self.cursor.is_empty()).then(|| self.cursor.clone());
        Ok(rpc(
            "tools/call",
            json!({"name":"search_source", "arguments":args}),
        ))
    }
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params})
}

fn protocol(method: &str) -> Value {
    let params = match method {
        "initialize" => json!({
            "protocolVersion":"2025-11-25",
            "capabilities":{},
            "clientInfo":{"name":"codesearch-panel", "version":env!("CARGO_PKG_VERSION")}
        }),
        "server/discover" => json!({"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        }}),
        _ => json!({}),
    };
    rpc(method, params)
}

#[derive(Default)]
pub struct Probe {
    pub form: Form,
    pub output: Output,
    pub report: Option<Report>,
    pub payload_only: bool,
    previous: Vec<String>,
    pending: Option<Receiver<Report>>,
}

impl Probe {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn page(&self) -> usize {
        self.previous.len() + 1
    }

    pub fn document(&self) -> Option<&Document> {
        let report = self.report.as_ref()?;
        Some(match self.output {
            Output::Result => &report.body,
            Output::Request => &report.request,
            Output::Response if self.payload_only => {
                report.payload.as_ref().unwrap_or(&report.response)
            }
            Output::Response => &report.response,
        })
    }

    pub fn text(&self) -> &str {
        self.document().map_or("", |doc| &doc.text)
    }

    /// A cursor belongs to one exact set of arguments and one index. Dropping
    /// the receiver also prevents late replies from replacing newer results.
    pub fn changed(&mut self) {
        self.pending = None;
        self.report = None;
        self.previous.clear();
        self.form.cursor.clear();
        self.output = Output::Result;
    }

    pub fn input(&mut self, field: Field, text: String) {
        self.changed();
        let dest = match field {
            Field::Query => &mut self.form.query,
            Field::Path => &mut self.form.path,
            Field::Limit => &mut self.form.limit,
            Field::PerFile => &mut self.form.per_file,
            Field::Context => &mut self.form.context,
            Field::Cursor => &mut self.form.cursor,
            Field::Output | Field::Extensions | Field::IgnoreDirs | Field::IgnorePatterns => return,
        };
        *dest = text;
    }

    pub fn start(&mut self, host: Option<Arc<LocalHost>>, call: Call) {
        if self.busy() {
            return;
        }
        match call {
            Call::Next => {
                let Some(next) = self.report.as_ref().and_then(|r| r.next.clone()) else {
                    return;
                };
                self.previous
                    .push(std::mem::replace(&mut self.form.cursor, next));
            }
            Call::Previous => {
                let Some(prev) = self.previous.pop() else {
                    return;
                };
                self.form.cursor = prev;
            }
            Call::Protocol(_) => {
                // Keep any manually entered starting cursor, but don't turn
                // an automatically filled later page into a new first page.
                if let Some(first) = self.previous.first() {
                    self.form.cursor.clone_from(first);
                    self.previous.clear();
                }
            }
            Call::Search => {}
        }
        self.output = Output::Result;
        self.report = None;
        let request = match call {
            Call::Protocol(method) => Ok(protocol(method)),
            _ => self.form.request(),
        };
        let request = match request {
            Ok(value) => value,
            Err(e) => {
                self.report = Some(Report::error("参数格式错误", e.to_string()));
                return;
            }
        };
        let (tx, rx) = mpsc::sync_channel(1);
        match thread::Builder::new()
            .name("codesearch-probe".into())
            .spawn(move || {
                let _ = tx.send(Report::run(host, request));
            }) {
            Ok(_) => self.pending = Some(rx),
            Err(e) => self.report = Some(Report::error("无法启动测试", e.to_string())),
        }
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        self.report = Some(match rx.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Report::error("测试中断", "后台线程已退出。".into()),
        });
        self.pending = None;
    }
}

#[derive(Clone, Default)]
pub struct Document {
    pub text: String,
    pub layout: Option<Arc<results::Layout>>,
}

impl Document {
    // Compute ranges once on the probe thread, including for large tools/list replies.
    fn json(value: &impl serde::Serialize) -> Self {
        let text = pretty(value);
        let layout = Some(Arc::new(json_style::layout(&text)));
        Self { text, layout }
    }
}

#[derive(Default)]
pub struct Report {
    pub title: String,
    pub failed: bool,
    pub elapsed: Option<Duration>,
    pub next: Option<String>,
    pub generation: Option<u64>,
    body: Document,
    request: Document,
    response: Document,
    pub payload: Option<Document>,
}

fn pretty(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value)
        .expect("serializing a JSON value or search page")
        .replace('\n', "\r\n")
}

impl Report {
    fn error(title: &str, body: String) -> Self {
        Self {
            title: title.into(),
            body: Document {
                text: body,
                layout: None,
            },
            failed: true,
            ..Default::default()
        }
    }

    fn run(host: Option<Arc<LocalHost>>, request: Value) -> Self {
        let start = Instant::now();
        let response = host
            .context("面板的 MCP 管道不可用，请检查服务状态。")
            .and_then(|host| {
                host.request(&request)
                    .context("请检查本机管道和 MCP 连接数。")
            });
        let elapsed = start.elapsed();
        let mut report = match response {
            Ok(reply) => {
                let mut report = Self::decode(&request, &reply)
                    .unwrap_or_else(|e| Self::error("响应解析失败", format!("{e:#}")));
                report.response = Document::json(&reply);
                report
            }
            Err(e) => Self::error("MCP 连接失败", format!("{e:#}")),
        };
        report.request = Document::json(&request);
        report.elapsed = Some(elapsed);
        report
    }

    fn decode(request: &Value, reply: &Value) -> Result<Self> {
        if let Some(error) = reply.get("error") {
            return Ok(Self {
                title: "JSON-RPC 错误".into(),
                failed: true,
                body: Document::json(error),
                ..Default::default()
            });
        }
        let result = reply.get("result").context("缺少 result")?;
        let method = request["method"].as_str().unwrap_or_default();
        if method != "tools/call" {
            return Ok(Self {
                title: format!("{method} 成功"),
                body: Document::json(result),
                ..Default::default()
            });
        }
        let text = result["content"][0]["text"]
            .as_str()
            .context("缺少工具返回文本")?;
        if result["isError"] == true {
            let value: Value = serde_json::from_str(text)?;
            let payload = Document::json(&value);
            let title = match value["error"].as_str() {
                Some("indexing") => "正在索引，请稍后重试",
                Some("unavailable") => "索引不可用，请在索引管理中检查目录或启动索引",
                Some("invalid_cursor") => "游标失效，请清空游标后重新搜索",
                Some("invalid_arguments") => "搜索参数有误",
                Some("timeout") => "搜索超时，请缩小范围",
                _ => "搜索失败",
            };
            return Ok(Self {
                title: title.into(),
                failed: true,
                body: payload.clone(),
                payload: Some(payload),
                ..Default::default()
            });
        }
        // Preserve the tool's field order (root and path precede long hit lists).
        let page: Page = serde_json::from_str(text)?;
        let payload = Document::json(&page);
        let args = serde_json::from_value(request["params"]["arguments"].clone())?;
        let mut report = results::report(page, &args);
        report.payload = Some(payload);
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codesearch::{Config, Service};
    use std::{fs, process};

    fn call(probe: &mut Probe, host: &Arc<LocalHost>, call: Call) -> Value {
        probe.start(Some(Arc::clone(host)), call);
        let start = Instant::now();
        while probe.busy() {
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(2));
            probe.poll();
        }
        let report = probe.report.as_ref().unwrap();
        assert!(!report.response.text.is_empty(), "{}", report.body.text);
        serde_json::from_str(&report.response.text).unwrap()
    }

    #[test]
    fn form_preserves_literals_and_uses_only_the_selected_path_filter() {
        let mut f = Form {
            query: "  fn 中文 ".into(),
            path: "src/**/*.rs".into(),
            ..Form::default()
        };
        assert_eq!(
            f.request().unwrap()["params"]["arguments"],
            json!({
                "query": "  fn 中文 ", "caseSensitive":true, "wholeWord":false,
                "limit":10, "filePattern":"src/**/*.rs", "contextLines":0,
            })
        );
        f.exact = true;
        let req = f.request().unwrap();
        let args = &req["params"]["arguments"];
        assert_eq!(args["file"], f.path);
        assert!(args.get("filePattern").is_none());
        f.limit = "bad".into();
        assert!(f.request().is_err());
    }

    #[test]
    fn search_pages_use_the_live_pipe_and_preserve_context_and_raw_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("示例");
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("角色.cpp"),
            "#if before\n中 Tick()\nTickComponent()\ntick()\nafter\n#endif",
        )
        .unwrap();
        fs::write(root.join("other.h"), "Tick").unwrap();
        let host = Arc::new(LocalHost::bind(&format!("probe-search-{}", process::id())).unwrap());
        let service = Arc::new(Service::start(Config::new(vec![root], vec![]).unwrap()).unwrap());
        service.wait_ready(Duration::from_secs(5)).unwrap();
        host.set_service(Some(service));
        let mut p = Probe::default();
        p.form.query = "tick".into();
        p.form.root = Some("示例".into());
        p.form.whole_word = true;
        p.form.case_sensitive = false;
        p.form.path = "*.cpp".into();
        p.form.limit = "1".into();
        p.form.per_file = "1".into();
        p.form.context = "1".into();
        let reply = call(&mut p, &host, Call::Search);
        assert_eq!(reply["result"]["isError"], false);
        assert!(p.text().contains("示例/角色.cpp"));
        assert_eq!(
            p.text().contains("待核对条件行 [1]"),
            cfg!(feature = "cpp-guards")
        );
        assert!(
            p.text().contains("2:5")
                && p.text().contains("before")
                && p.text().contains("TickComponent()")
        );
        let first = p.text().to_string();
        let cursor = p.report.as_ref().unwrap().next.clone().unwrap();
        call(&mut p, &host, Call::Next);
        assert_eq!(p.page(), 2);
        assert!(p.text().contains("4:1") && p.text().contains("after"));
        assert!(p.report.as_ref().unwrap().next.is_none());
        p.output = Output::Request;
        assert_eq!(
            serde_json::from_str::<Value>(p.text()).unwrap()["params"]["arguments"]["cursor"],
            cursor
        );
        p.output = Output::Response;
        let full = p.text().to_owned();
        let response: Value = serde_json::from_str(&full).unwrap();
        let payload: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        p.payload_only = true;
        assert_eq!(serde_json::from_str::<Value>(p.text()).unwrap(), payload);
        assert_eq!(payload["files"][0]["path"], "角色.cpp");
        let hit = &payload["files"][0]["matches"][0];
        assert_eq!(
            hit.get("guardLines").is_some(),
            cfg!(feature = "cpp-guards")
        );
        p.payload_only = false;
        assert_eq!(p.text(), full);
        call(&mut p, &host, Call::Previous);
        assert_eq!(p.page(), 1);
        assert_eq!(p.text(), first);
        call(&mut p, &host, Call::Next);
        p.input(Field::Path, "other.h".into());
        p.form.exact = true;
        assert!(p.form.cursor.is_empty() && p.report.is_none() && p.page() == 1);
        call(&mut p, &host, Call::Search);
        assert!(p.text().contains("other.h"));
        p.input(Field::Query, "missing".into());
        call(&mut p, &host, Call::Search);
        assert!(!p.report.as_ref().unwrap().failed && p.text().contains("已收录，但没有匹配行"));
        p.input(Field::Path, "typo.h".into());
        call(&mut p, &host, Call::Search);
        assert!(!p.report.as_ref().unwrap().failed && p.text().contains("未收录该路径"));
        for (field, value, code) in [
            (Field::Cursor, "stale", "invalid_cursor"),
            (Field::Context, "4", "invalid_arguments"),
        ] {
            p.input(field, value.into());
            call(&mut p, &host, Call::Search);
            assert!(p.report.as_ref().unwrap().failed && p.text().contains(code));
        }
    }

    #[test]
    fn protocol_tests_work_without_an_index_and_search_returns_a_tool_error() {
        let host = Arc::new(LocalHost::bind(&format!("probe-rpc-{}", process::id())).unwrap());
        let mut p = Probe {
            payload_only: true,
            ..Default::default()
        };
        for &(method, _) in METHODS {
            let reply = call(&mut p, &host, Call::Protocol(method));
            assert!(reply["result"].is_object(), "{method}: {reply}");
            assert!(!p.report.as_ref().unwrap().failed);
            assert!(p.report.as_ref().unwrap().payload.is_none());
            p.output = Output::Response;
            assert_eq!(serde_json::from_str::<Value>(p.text()).unwrap(), reply);
            if method == "tools/list" {
                assert_eq!(reply["result"]["tools"][0]["name"], "search_source");
            }
        }
        p.input(Field::Query, "test".into());
        let reply = call(&mut p, &host, Call::Search);
        assert_eq!(reply["result"]["isError"], true);
        assert!(p.report.as_ref().unwrap().failed && p.text().contains("unavailable"));
        p.output = Output::Response;
        assert_eq!(
            serde_json::from_str::<Value>(p.text()).unwrap()["error"],
            "unavailable"
        );
        p.start(Some(host), Call::Search);
        p.input(Field::Query, "new".into());
        p.poll();
        assert!(p.report.is_none() && !p.busy());
    }
}
