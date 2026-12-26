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
fn existing_panel_bridge_follows_edited_roots_and_releases_old_services() {
    let name = format!("panel-test-{}", std::process::id());
    let host = LocalHost::bind(&name).unwrap();
    assert!(host.is_running());
    assert!(LocalHost::bind(&name).is_err());
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_codesearch-panel"))
        .args(["connect", &name]).stdin(Stdio::piped()).stdout(Stdio::piped())
        .spawn().unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let output = BufReader::new(bridge.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in output.lines() {
            let line = line.unwrap();
            if tx.send(serde_json::from_str::<Value>(&line).unwrap()).is_err() { break; }
        }
    });
    let mut rpc = |method: &str| {
        writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":9, "method":method,
            "params":{"name":"search_source","arguments":{"query":"SharedMarker"}}})).unwrap();
        input.flush().unwrap();
        let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reply["id"], 9);
        let result = &reply["result"];
        if method == "tools/list" {
            result["tools"][0]["inputSchema"]["properties"]["root"]["enum"].clone()
        } else {
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
        }
    };
    assert_eq!(rpc("tools/list"), Value::Null);
    assert_eq!(rpc("tools/call")["error"], "unavailable");
    assert_eq!(host.clients(), 1);
    let root = tempfile::tempdir().unwrap();
    for (name, body, expected) in [("Project", "SharedMarker", 1), ("引擎", "other", 0)] {
        let path = root.path().join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("game.cpp"), body).unwrap();
        let service = Arc::new(Service::start(Config::new(vec![path], vec![]).unwrap()).unwrap());
        service.wait_ready(Duration::from_secs(5)).unwrap();
        let weak = Arc::downgrade(&service);
        host.set_service(Some(service.clone()));
        assert_eq!(rpc("tools/list"), json!([name]));
        assert_eq!(rpc("tools/call")["returnedMatches"], expected);
        host.set_service(None);
        service.shutdown();
        drop(service);
        assert_eq!(rpc("tools/call")["error"], "unavailable");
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
