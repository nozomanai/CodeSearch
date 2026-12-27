//! Persistent index settings and the single, in-process index owner.
//! No filesystem operations or potentially long teardown on the window thread.
use anyhow::{Context, Result, bail, ensure};
use codesearch::{Config, IgnoreRules, IndexReport, IndexStatus, Service, mcp::shared::LocalHost};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

pub const PIPE: &str = "desktop";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Directory {
    pub path: PathBuf,
    #[serde(default)]
    pub engine: bool,
    #[serde(skip)]
    pub root: Option<usize>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Settings {
    directories: Vec<Directory>,
    // Omit overrides that match the defaults so upgrades can add new types.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extensions: Vec<String>,
    // An explicitly empty list is different from following the defaults.
    #[serde(default, skip_serializing_if = "default_ignore_rules")]
    ignore_rules: IgnoreRules,
    #[serde(default)]
    stopped: bool,
}

fn default_ignore_rules(rules: &IgnoreRules) -> bool {
    *rules == IgnoreRules::default()
}

pub fn parse_ignore_rules(directories: &str, patterns: &str) -> IgnoreRules {
    fn unique<'a>(entries: impl Iterator<Item = &'a str>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        entries.map(str::trim).filter(|s| !s.is_empty())
            .map(|s| s.replace('\\', "/"))
            .filter(|s| seen.insert(s.to_ascii_lowercase()))
            .collect()
    }
    IgnoreRules {
        directories: unique(directories.split(['\n', '\r', ',', '，', ';', '；', '、'])),
        // Commas and spaces can be part of a glob, e.g. Source/{A,B}/My File.h.
        patterns: unique(patterns.lines()),
    }
}

pub fn parse_extensions(text: &str) -> Result<Vec<String>> {
    let mut extensions = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || ",，;；、".contains(c)).filter(|s| !s.is_empty()) {
        let invalid = || anyhow::anyhow!("无效的文件后缀「{token}」。请只填写后缀，例如 cpp、h、ini。");
        ensure!(!token.contains([':', '<', '>', '"', '|']), invalid());
        extensions.push(Config::normalize_extension(token).map_err(|_| invalid())?);
    }
    ensure!(!extensions.is_empty(), "请至少填写一个文件后缀，或点击「恢复默认」。");
    extensions.sort_unstable();
    extensions.dedup();
    Ok(extensions)
}

pub enum Change {
    Restore,
    Add(Vec<PathBuf>, bool),
    Remove(usize),
    SwitchType(usize),
    Extensions(Vec<String>),
    IgnoreRules(IgnoreRules),
    Stop,
    Rebuild,
}

impl Settings {
    fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => {
                let mut settings: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("配置格式有误，请检查 {}", path.display()))?;
                if !settings.extensions.is_empty() {
                    settings.extensions = parse_extensions(&settings.extensions.join(" "))
                        .with_context(|| format!("请检查 {} 中的文件后缀。", path.display()))?;
                }
                settings.ignore_rules.validate_relative()
                    .with_context(|| format!("请检查 {} 中的忽略规则。", path.display()))?;
                Ok(settings)
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("无法读取 {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path.parent().context("无效的配置路径")?)?;
        let tmp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)?;
        Ok(())
    }

    fn change(&mut self, change: Change) -> Result<()> {
        match change {
            Change::Restore => {}
            Change::Add(paths, engine) => {
                ensure!(!paths.is_empty(), "请选择文件夹。");
                for path in paths {
                    ensure!(path.is_dir(), "请选择有效的文件夹。\n{}", path.display());
                    let path = dunce::canonicalize(&path)?;
                    ensure!(path.to_str().is_some(), "目录名称无法保存为 UTF-8。");
                    self.directories.push(Directory { path, engine, root: None });
                }
                self.stopped = false;
            }
            Change::Remove(i) => {
                ensure!(i < self.directories.len(), "目录已移除。");
                self.directories.remove(i);
                self.stopped &= !self.directories.is_empty();
            }
            Change::SwitchType(i) => {
                let dir = self.directories.get_mut(i).context("目录已移除。")?;
                dir.engine = !dir.engine;
            }
            Change::Extensions(extensions) => {
                self.extensions = if extensions == Config::DEFAULT_EXTENSIONS { Vec::new() } else { extensions };
            }
            Change::IgnoreRules(rules) => {
                // Compile user globs on the controller thread before saving, even if stopped.
                rules.validate_relative().context("忽略规则无效。目录栏仅填目录名，路径栏请填写相对路径或通配符。")?;
                self.ignore_rules = rules;
            }
            Change::Stop => self.stopped = true,
            Change::Rebuild => self.stopped = false,
        }
        self.directories.sort_by_key(|dir| dir.engine);
        Ok(())
    }

    fn prepare(&mut self) -> Result<Option<Config>> {
        let mut projects = Vec::new();
        let mut engines = Vec::new();
        let mut seen: Vec<PathBuf> = Vec::new();
        for dir in &mut self.directories {
            dir.root = None;
            ensure!(dir.path.is_absolute(), "目录必须是绝对路径。\n{}", dir.path.display());
            let key = PathBuf::from(dir.path.to_string_lossy().to_lowercase());
            ensure!(
                !seen.iter().any(|p| key.starts_with(p) || p.starts_with(&key)),
                "目录已添加，或与已有目录存在包含关系。\n{}", dir.path.display()
            );
            seen.push(key);
            // Disconnected drives must not make the other directories unusable.
            if !dir.path.is_dir() {
                continue;
            }
            dir.root = Some(projects.len() + engines.len());
            let dest = if dir.engine { &mut engines } else { &mut projects };
            dest.push(dir.path.clone());
        }
        // Config::new([], []) defaults to cwd for CLI use only.
        if self.stopped || projects.is_empty() && engines.is_empty() {
            return Ok(None);
        }
        let config = Config::new(projects, engines).context("无法载入目录，请检查路径和访问权限。")?;
        let mut config = config.extensions(&self.extensions)?;
        if !default_ignore_rules(&self.ignore_rules) {
            config = config.ignore_rules(self.ignore_rules.clone())?;
        }
        Ok(Some(config))
    }
}

#[derive(Default, Clone)]
struct Session {
    settings: Settings,
    service: Option<Arc<Service>>,
    host: Option<Arc<LocalHost>>,
    problem: Option<String>,
}

impl Session {
    fn apply(mut self, path: &Path, pipe: &str, change: Change) -> Result<Self> {
        let restore = matches!(change, Change::Restore);
        if restore {
            self.settings = Settings::load(path)?;
        }
        let save = !restore && (!matches!(change, Change::Rebuild) || self.settings.stopped);
        self.settings.change(change)?;
        let config = self.settings.prepare()?;
        if save {
            self.settings.save(path)
                .with_context(|| format!("无法保存索引配置。\n{}", path.display()))?;
        }
        // Validation and persistence above are transactional with respect to
        // the running service. A bad selection must not interrupt searches.
        self.problem = None;
        if let Some(host) = &self.host {
            host.set_service(None);
        }
        if let Some(service) = self.service.take() {
            service.shutdown();
        }
        if self.host.as_ref().is_none_or(|h| !h.is_running()) {
            self.host = match LocalHost::bind(pipe) {
                Ok(host) => Some(Arc::new(host)),
                Err(err) => {
                    self.problem = Some(format!("MCP 管道不可用，请检查是否已被占用。\n{err:#}"));
                    None
                }
            };
        }
        if let Some(config) = config {
            match Service::start(config) {
                Ok(service) => {
                    let service = Arc::new(service);
                    if let Some(host) = &self.host {
                        host.set_service(Some(Arc::clone(&service)));
                    }
                    self.service = Some(service);
                }
                Err(err) => self.problem = Some(format!("索引启动失败。\n{err:#}")),
            }
        }
        Ok(self)
    }
}

#[derive(Default)]
pub struct Controller {
    session: Session,
    #[cfg(test)]
    test_endpoint: Option<(PathBuf, String)>,
    pending: Option<Receiver<Result<Session>>>,
    restore_failed: bool,
    pub status: Option<IndexStatus>,
    pub clients: usize,
}

impl Controller {
    #[cfg(test)]
    pub fn with_test_directory(path: &Path) -> Result<Self> {
        let pipe = format!("panel-ui-test-{}", std::process::id());
        let file = path.join("test.json");
        let session = Session::default().apply(&file, &pipe, Change::Add(vec![path.into()], false))?;
        session.service.as_ref().context("test index")?.wait_ready(std::time::Duration::from_secs(5))?;
        let mut controller = Self { session, test_endpoint: Some((file, pipe)), ..Self::default() };
        controller.refresh()?;
        Ok(controller)
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn directories(&self) -> &[Directory] {
        &self.session.settings.directories
    }

    pub fn extensions(&self) -> Vec<&str> {
        let extensions = &self.session.settings.extensions;
        if extensions.is_empty() {
            Config::DEFAULT_EXTENSIONS.to_vec()
        } else {
            extensions.iter().map(String::as_str).collect()
        }
    }

    pub fn ignore_rules(&self) -> &IgnoreRules {
        &self.session.settings.ignore_rules
    }

    pub fn stopped(&self) -> bool {
        self.session.settings.stopped
    }

    pub fn running(&self) -> bool {
        self.session.service.is_some()
    }

    pub fn connected(&self) -> bool {
        self.session.host.as_ref().is_some_and(|host| host.is_running())
    }

    pub fn host(&self) -> Option<Arc<LocalHost>> {
        self.session.host.clone()
    }

    pub fn problem(&self) -> Option<&str> {
        self.session.problem.as_deref()
    }

    pub fn name(&self, dir: &Directory) -> String {
        let root = dir.root.and_then(|i| self.session.service.as_ref()?.roots().get(i));
        root.map(|r| r.name.clone()).unwrap_or_else(|| {
            dir.path.file_name().unwrap_or(dir.path.as_os_str()).to_string_lossy().into_owned()
        })
    }

    pub fn report(&self) -> Option<&IndexReport> {
        if let Some(IndexStatus::Ready(report)) = &self.status { Some(report) } else { None }
    }

    pub fn submit(&mut self, change: Change) -> Result<()> {
        ensure!(!self.busy(), "正在切换索引，请稍候。");
        if self.restore_failed && !matches!(change, Change::Restore) {
            bail!("为保留原有配置，请修复设置文件后重启面板。");
        }
        let session = self.session.clone();
        #[cfg(not(test))]
        let (path, pipe) = (
            PathBuf::from(env::var_os("LOCALAPPDATA").context("找不到本地应用数据目录。")?)
                .join("CodeSearch").join("panel.json"),
            PIPE.to_owned(),
        );
        #[cfg(test)]
        let (path, pipe) = self.test_endpoint.clone().context("missing test endpoint")?;
        let (tx, rx) = mpsc::sync_channel(1);
        self.restore_failed = matches!(change, Change::Restore);
        thread::Builder::new().name("codesearch-control".into()).spawn(move || {
            let _ = tx.send(session.apply(&path, &pipe, change));
        })?;
        self.pending = Some(rx);
        Ok(())
    }

    /// Called by a UI timer, disabled while the panel is in the notification area.
    pub fn refresh(&mut self) -> Result<()> {
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("索引管理线程已退出。")),
            };
            self.pending = None;
            self.session = result?;
            self.restore_failed = false;
        }
        self.status = self.session.service.as_ref().map(|s| s.status());
        self.clients = self.session.host.as_ref().map_or(0, |host| host.clients());
        Ok(())
    }
}

pub fn client_config(toml: bool) -> String {
    let path = env::current_exe().unwrap_or_else(|_| "CodeSearchPanel.exe".into());
    let exe = dunce::simplified(&path).to_string_lossy().replace('\\', "/");
    let quoted = serde_json::Value::String(exe);
    if toml {
        format!("[mcp_servers.codesearch]\ncommand = {quoted}\nargs = [\"connect\", \"{PIPE}\"]")
    } else {
        format!(r#"{{
  "mcpServers": {{
    "codesearch": {{
      "command": {quoted},
      "args": ["connect", "{PIPE}"]
    }}
  }}
}}"#)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codesearch::SearchRequest;
    use std::time::Duration;
    use tempfile::tempdir;

    #[test]
    fn extension_input_normalizes_separators_case_and_duplicates() {
        assert_eq!(parse_extensions(" .CPP，H; ini\r\n.cpp、.INI；rs ").unwrap(), ["cpp", "h", "ini", "rs"]);
        for bad in ["", ", ; ", ".", "*.ini", "foo/bar", "foo\\bar", "file.h", "x:txt", "h | cpp"] {
            assert!(parse_extensions(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_extensions(&Config::DEFAULT_EXTENSIONS.join(", ")).unwrap(), Config::DEFAULT_EXTENSIONS);
    }

    #[test]
    fn ignore_input_preserves_spaces_and_glob_alternatives() {
        let rules = parse_ignore_rules(
            "Content，ThirdParty, Local Cache\ncontent；日志",
            "  Source\\{A,B}\\My File.cpp\r\n\nsource/{a,b}/my file.cpp\n*.generated.h",
        );
        assert_eq!(rules.directories, ["Content", "ThirdParty", "Local Cache", "日志"]);
        assert_eq!(rules.patterns, ["Source/{A,B}/My File.cpp", "*.generated.h"]);
        assert_eq!(parse_ignore_rules("", "\r\n"), IgnoreRules::empty());
        let mut settings = Settings::default();
        settings.change(Change::IgnoreRules(rules.clone())).unwrap();
        for bad in ["../Secret", r"C:\private", "/root", "[", "{ok,../secret}"] {
            assert!(settings.change(Change::IgnoreRules(parse_ignore_rules("", bad))).is_err(), "{bad}");
        }
        for bad in ["Source/Cache", r"Source\Tmp", "..", "*.cpp"] {
            assert!(settings.change(Change::IgnoreRules(parse_ignore_rules(bad, ""))).is_err(), "{bad}");
        }
        assert_eq!(settings.ignore_rules, rules);
    }

    #[test]
    fn empty_ignore_lists_survive_stop_restore_and_reset_with_legacy_settings() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("panel.json");
        let game = tmp.path().join("Game");
        fs::create_dir_all(game.join("Content")).unwrap();
        for name in ["Content/Keep.h", "Actor.generated.h", "Keep.h", "Other.cpp"] {
            fs::write(game.join(name), "Marker").unwrap();
        }
        fs::write(&file, r#"{"directories":[],"extensions":["h"]}"#).unwrap();
        let pipe = format!("ignore-test-{}", std::process::id());
        let apply = |s: Session, change| s.apply(&file, &pipe, change).unwrap();
        let count = |s: &Session| s.service.as_ref().unwrap().wait_ready(Duration::from_secs(5)).unwrap().files;
        let old = apply(Session::default(), Change::Restore);
        let active = apply(old, Change::Add(vec![game], false));
        assert_eq!(count(&active), 1);
        let before = fs::read(&file).unwrap();
        let invalid = Change::IgnoreRules(parse_ignore_rules("", "Source/["));
        assert!(active.clone().apply(&file, &pipe, invalid).is_err());
        assert_eq!(before, fs::read(&file).unwrap());
        assert_eq!(count(&active), 1);
        let stopped = apply(active, Change::Stop);
        let edited = apply(stopped, Change::IgnoreRules(IgnoreRules::empty()));
        let restored = apply(edited, Change::Restore);
        assert!(restored.service.is_none());
        assert_eq!(restored.settings.ignore_rules, IgnoreRules::empty());
        let resumed = apply(restored, Change::Rebuild);
        assert_eq!(count(&resumed), 3);
        let reset = apply(resumed, Change::IgnoreRules(IgnoreRules::default()));
        assert_eq!(count(&reset), 1);
        let saved = fs::read_to_string(file).unwrap();
        assert!(!saved.contains("ignore_rules"));
        assert!(saved.contains("extensions"));
    }

    #[test]
    fn extensions_follow_legacy_settings_stop_restore_and_reset() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("panel.json");
        let game = tmp.path().join("Game");
        fs::create_dir(&game).unwrap();
        for name in ["Game.uproject", "Task.uplugin", "Engine.ini", "code.cpp", "other.txt"] {
            fs::write(game.join(name), "Marker").unwrap();
        }
        fs::write(&file, r#"{"directories":[]}"#).unwrap();
        let pipe = format!("extension-test-{}", std::process::id());
        let apply = |s: Session, change| s.apply(&file, &pipe, change).unwrap();
        let count = |s: &Session| s.service.as_ref().unwrap().wait_ready(Duration::from_secs(5)).unwrap().files;
        let old = apply(Session::default(), Change::Restore);
        let active = apply(old, Change::Add(vec![game], false));
        assert_eq!(count(&active), 4);
        let stopped = apply(active, Change::Stop);
        let edited = apply(stopped, Change::Extensions(parse_extensions(".txt, ini").unwrap()));
        assert!(edited.settings.stopped && edited.service.is_none());
        let restored = apply(edited, Change::Restore);
        assert!(restored.service.is_none());
        let resumed = apply(restored, Change::Rebuild);
        assert_eq!(count(&resumed), 2);
        let reset = apply(resumed, Change::Extensions(parse_extensions(&Config::DEFAULT_EXTENSIONS.join(" ")).unwrap()));
        assert_eq!(count(&reset), 4);
        assert!(!fs::read_to_string(file).unwrap().contains("extensions"));
    }

    #[test]
    fn edit_restore_and_stop_only_persist_index_settings() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("app/panel.json");
        let game = tmp.path().join("角色 项目");
        let engine = tmp.path().join("engine");
        fs::create_dir(&game).unwrap();
        fs::create_dir(&engine).unwrap();
        fs::write(game.join("code.cpp"), "OnlyInMemory").unwrap();
        let pipe = format!("edit-test-{}", std::process::id());
        let apply = |s: Session, change| s.apply(&file, &pipe, change).unwrap();
        let initial = apply(Session::default(), Change::Restore);
        assert!(initial.service.is_none());
        assert!(!file.exists());
        let session = apply(initial, Change::Add(vec![engine.clone(), game.clone()], false));
        let session = apply(session, Change::SwitchType(0));
        let service = session.service.as_ref().unwrap();
        assert_eq!(service.wait_ready(Duration::from_secs(5)).unwrap().files, 1);
        assert!(!service.roots()[0].engine);
        assert!(service.roots()[1].engine);
        assert_eq!(service.roots()[0].name, "角色 项目");
        let before = fs::read_to_string(&file).unwrap();
        assert!(!before.contains("OnlyInMemory"));
        assert!(!before.contains("\"root\""));
        // Duplicate and nested directory edits fail before saving or teardown.
        for invalid in [game.clone(), tmp.path().into()] {
            assert!(session.clone().apply(&file, &pipe, Change::Add(vec![invalid], false)).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), before);
            assert_eq!(service.search(SearchRequest::new("OnlyInMemory")).unwrap().returned_matches, 1);
        }
        let stopped = apply(session, Change::Stop);
        assert!(stopped.service.is_none());
        assert!(Settings::load(&file).unwrap().stopped);
        let restored = apply(stopped, Change::Restore);
        assert!(restored.service.is_none());
        let resumed = apply(restored, Change::Rebuild);
        let service = resumed.service.as_ref().unwrap();
        assert_eq!(service.wait_ready(Duration::from_secs(5)).unwrap().files, 1);
        let restored = apply(resumed, Change::Restore);
        assert_eq!(restored.service.as_ref().unwrap().roots().len(), 2);
        let no_dirs = apply(apply(restored, Change::Remove(0)), Change::Remove(0));
        assert!(no_dirs.service.is_none());
        assert!(Settings::load(&file).unwrap().directories.is_empty());
        assert_eq!(fs::read_to_string(game.join("code.cpp")).unwrap(), "OnlyInMemory");
    }

    #[test]
    fn offline_drive_is_retained_without_falling_back_to_the_working_directory() {
        let tmp = tempdir().unwrap();
        let mut settings = Settings::default();
        let missing = tmp.path().join("offline");
        settings.directories.push(Directory {path: missing.clone(), engine:false, root:None});
        assert!(settings.prepare().unwrap().is_none());
        assert_eq!(settings.directories.len(), 1);
        let other = tmp.path().join("online");
        fs::create_dir(&other).unwrap();
        settings.change(Change::Add(vec![other], true)).unwrap();
        assert_eq!(settings.prepare().unwrap().unwrap().roots().len(), 1);
        assert_eq!(settings.directories[0].root, None);
        assert_eq!(settings.directories[1].root, Some(0));
        fs::create_dir(missing).unwrap();
        assert_eq!(settings.prepare().unwrap().unwrap().roots().len(), 2);
        assert_eq!(settings.directories[1].root, Some(1));
    }

    #[test]
    fn malformed_settings_cannot_replace_the_saved_file_on_restore() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("panel.json");
        fs::write(&file, "bad config").unwrap();
        assert!(Session::default().apply(&file, "test", Change::Restore).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "bad config");
    }

    #[test]
    fn json_and_toml_use_the_same_executable_and_endpoint() {
        let json: serde_json::Value = serde_json::from_str(&client_config(false)).unwrap();
        let entry = &json["mcpServers"]["codesearch"];
        assert_eq!(entry["args"], serde_json::json!(["connect", PIPE]));
        assert!(Path::new(entry["command"].as_str().unwrap()).is_file());
        let toml = client_config(true);
        assert!(toml.contains(&format!("command = {}", entry["command"])));
        assert!(toml.contains(&format!("args = [\"connect\", \"{PIPE}\"]")));
    }
}
