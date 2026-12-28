//! The GUI-subsystem EXE must also support redirected MCP stdio with no UI.
#![cfg(windows)]

use codesearch::{Config, Service, mcp::shared::LocalHost};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

#[test]
fn panel_bridge_survives_late_start_restart_and_root_changes() {
    let name = format!("panel-test-{}", std::process::id());
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_codesearch-panel"))
        .args(["connect", &name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let output = BufReader::new(bridge.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in output.lines() {
            let line = line.unwrap();
            if tx
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let search = |root: &str| json!({"query":"SharedMarker","root":root});
    let mut rpc = |method: &str, args: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0", "id":9, "method":method,
            "params":{"name":"search_source","arguments":args}})
        )
        .unwrap();
        input.flush().unwrap();
        let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reply["id"], 9);
        let result = &reply["result"];
        match method {
            "tools/list" => {
                assert_eq!(result["tools"].as_array().unwrap().len(), 5);
                result["tools"][0]["inputSchema"]["properties"]["root"]["enum"].clone()
            }
            "tools/call" => {
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
            }
            _ => result.clone(),
        }
    };
    let check_unavailable = |error: Value| {
        assert_eq!(error["error"], "unavailable");
        assert!(error.get("availableRoots").is_none());
        assert!(error.get("rootsTruncated").is_none());
    };
    // Codex can finish discovery long before the UI creates its pipe.
    let handshake = rpc("initialize", json!({}));
    assert_eq!(handshake["serverInfo"]["name"], "codesearch");
    assert_eq!(handshake["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(rpc("tools/list", json!({})), Value::Null);
    check_unavailable(rpc("tools/call", search("unknown")));
    assert_eq!(rpc("ping", json!({})), json!({}));

    let host = LocalHost::bind(&name).unwrap();
    assert!(host.is_running());
    assert!(LocalHost::bind(&name).is_err());
    assert_eq!(rpc("tools/list", json!({})), Value::Null);
    check_unavailable(rpc("tools/call", search("unknown")));
    assert_eq!(host.clients(), 1);
    drop(host);
    check_unavailable(rpc("tools/call", search("unknown")));
    assert_eq!(rpc("tools/list", json!({})), Value::Null);

    let host = LocalHost::bind(&name).unwrap();
    let root = tempfile::tempdir().unwrap();
    let shared = root.path().join("Shared");
    fs::create_dir(&shared).unwrap();
    for (name, body, expected, stale) in [
        ("Project", "SharedMarker", 1, "unknown"),
        ("引擎", "other", 0, "Project"),
    ] {
        let path = root.path().join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("game.cpp"), format!("first\n{body}\nlast")).unwrap();
        let config = Config::new(vec![path], vec![shared.clone()]).unwrap();
        let service = Arc::new(Service::start(config).unwrap());
        service.wait_ready(Duration::from_secs(5)).unwrap();
        let weak = Arc::downgrade(&service);
        host.set_service(Some(service.clone()));
        // A cached offline schema must allow the first search without a fresh handshake.
        let error = rpc("tools/call", search(stale));
        assert_eq!(error["error"], "invalid_arguments");
        assert_eq!(error["availableRoots"], json!([name, "Shared"]));
        assert_eq!(error["rootsTruncated"], false);
        let alias = error["availableRoots"][0].as_str().unwrap();
        let full = rpc("tools/call", search(alias));
        assert_eq!(full["returnedMatches"], expected);
        assert_eq!(rpc("tools/call", json!({"query":"SharedMarker"})), full);
        let scoped = rpc(
            "tools/call",
            json!({"root":alias,"file":"game.cpp","query":"SharedMarker","contextLines":3,
                   "startLine":2,"endLine":2,"expectedGeneration":full["generation"]}),
        );
        assert_eq!(scoped["scopeStatus"], "indexed");
        assert_eq!(scoped["files"], full["files"]);
        assert_eq!(rpc("tools/list", json!({})), error["availableRoots"]);
        host.set_service(None);
        service.shutdown();
        drop(service);
        check_unavailable(rpc("tools/call", search(name)));
        assert!(weak.upgrade().is_none());
    }
    drop(input);
    let start = Instant::now();
    while bridge.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(bridge.wait().unwrap().success());
    reader.join().unwrap();
    assert_eq!(host.clients(), 0);
}
