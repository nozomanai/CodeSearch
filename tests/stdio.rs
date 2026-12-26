//! Black-box tests go through real OS pipes and the installed CLI grammar.
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

struct Client {
    process: Child,
    output: Receiver<String>,
    _dir: Option<TempDir>,
}

impl Client {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("test.cpp"),
            "one\nTick()\nTickComponent()\nTick()\nTick()\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("角色.h"),
            format!("{}Quoted{}\n", "\"\\\t".repeat(256), "字".repeat(256)).repeat(120),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
        cmd.args(["--transport", "stdio", "--no-watch", "--project-root"])
            .arg(dir.path());
        Self::spawn(cmd, Some(dir))
    }

    fn spawn(mut cmd: Command, dir: Option<TempDir>) -> Self {
        let mut process = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = process.stdout.take().unwrap();
        let (tx, output) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            process,
            output,
            _dir: dir,
        }
    }

    fn write(&mut self, request: impl std::fmt::Display) {
        let stdin = self.process.stdin.as_mut().unwrap();
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
    }

    fn read(&self) -> Value {
        let line = self
            .output
            .recv_timeout(Duration::from_secs(5))
            .expect("server did not reply");
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["jsonrpc"], "2.0");
        if response["result"].get("content").is_some() {
            assert!(line.len() < 4096);
        }
        response
    }

    fn call(&mut self, id: Value, args: Value) -> Value {
        self.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"search_source","arguments":args}}));
        let reply = self.read();
        assert_eq!(reply["id"], id);
        reply
    }

    fn close(&mut self) {
        drop(self.process.stdin.take());
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < end, "server did not stop at EOF");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_shared_host_isolates_clients_and_tracks_edits_once() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("Source.cpp");
    fs::write(&file, "original").unwrap();
    let name = format!("test-{}", std::process::id());
    let exe = env!("CARGO_BIN_EXE_codesearch");
    let mut host_cmd = Command::new(exe);
    host_cmd
        .args(["host", &name, "--project-root"])
        .arg(dir.path());
    let mut host = Client::spawn(host_cmd, None);
    let stderr = host.process.stderr.take().unwrap();
    let (tx, ready) = channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            if line.unwrap().contains("ready in") {
                let _ = tx.send(());
            }
        }
    });
    ready
        .recv_timeout(Duration::from_secs(8))
        .expect("shared server readiness");
    let connect = || {
        let mut command = Command::new(exe);
        command.args(["connect", &name]);
        Client::spawn(command, None)
    };
    let mut a = connect();
    let mut b = connect();
    for (c, query) in [(&mut a, "original"), (&mut b, "replacement")] {
        c.write(json!({"jsonrpc":"2.0","id":10,"method":"tools/call",
            "params":{"name":"search_source","arguments":{"query":query}}}));
    }
    assert_eq!(content(&a.read())["returnedMatches"], 1);
    assert_eq!(content(&b.read())["returnedMatches"], 0);
    fs::write(&file, "replacement").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let updated = loop {
        let p = content(&b.call(json!(12), json!({"query":"replacement"})));
        if p["returnedMatches"] == 1 {
            break p;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(updated["generation"], 2);
    assert_eq!(
        updated["generation"],
        content(&a.call(json!(12), json!({"query":"replacement"})))["generation"]
    );
    a.close();
    assert_eq!(
        content(&b.call(json!(13), json!({"query":"original"})))["returnedMatches"],
        0
    );
    b.close();
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn content(reply: &Value) -> Value {
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn one_shot_commands_emit_only_json_and_leave_source_tree_untouched() {
    let root = tempdir().unwrap();
    let file = root.path().join("test.cpp");
    let original = "Tick()\nTickComponent()\ntICK()\n";
    fs::write(&file, original).unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_codesearch"))
            .current_dir(root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let stats = run(&["index"]);
    assert_eq!(stats["files"], 1);
    assert_eq!(stats["watching"], false);
    assert_eq!(stats["sourceBytes"], original.len());
    let first = run(&["search", "tick", "-i", "-w", "-n", "1", "-C", "1"]);
    assert_eq!(first["returnedMatches"], 1);
    assert_eq!(first["hasMore"], true);
    assert!(first.get("nextCursor").is_none());
    assert_eq!(
        first["files"][0]["matches"][0]["after"][0],
        "TickComponent()"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn handshake_list_query_paginate_and_close() {
    let mut client = Client::new();
    client.write(json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"test","version":"1"},"capabilities":{}}}));
    let handshake = client.read();
    assert_eq!(handshake["result"]["protocolVersion"], "2025-06-18");
    assert!(handshake["result"]["capabilities"]["tools"].is_object());
    client.write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    client.write(json!({"jsonrpc":"2.0","id":"list","method":"tools/list"}));
    let tools = client.read();
    assert_eq!(tools["id"], "list");
    assert!(tools["result"].get("ttlMs").is_none());
    assert!(tools["result"].get("cacheScope").is_none());
    let listed = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["name"], "search_source");
    assert_eq!(listed[0]["inputSchema"]["additionalProperties"], false);
    let mut args = json!({"query":"Tick","wholeWord":true});
    let first = content(&client.call(json!("first"), args.clone()));
    assert_eq!(first["files"][0]["matches"][0]["line"], 2);
    assert_eq!(first["returnedMatches"], 2);
    assert_eq!(first["hasMore"], true);
    args["cursor"] = first["nextCursor"].clone();
    let second = content(&client.call(json!("second"), args));
    assert_eq!(second["files"][0]["matches"][0]["line"], 5);
    assert_eq!(second["hasMore"], false);
    let empty = client.call(json!(4), json!({"query":"no_such_needle"}));
    assert_eq!(empty["result"]["isError"], false);
    assert_eq!(content(&empty)["returnedMatches"], 0);
    client.close();
}

#[test]
fn modern_discovery_and_version_errors() {
    let mut client = Client::new();
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{
        "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                 "io.modelcontextprotocol/clientCapabilities":{}}}});
    client.write(&request);
    let meta = client.read();
    assert_eq!(meta["result"]["resultType"], "complete");
    assert_eq!(meta["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(meta["result"]["ttlMs"], 0);
    assert_eq!(meta["result"]["cacheScope"], "private");
    assert_eq!(
        meta["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "codesearch"
    );
    request["method"] = json!("tools/list");
    client.write(&request);
    let tools = client.read();
    assert_eq!(tools["result"]["tools"][0]["name"], "search_source");
    assert_eq!(tools["result"]["ttlMs"], 0);
    assert_eq!(tools["result"]["cacheScope"], "private");
    request["method"] = json!("tools/call");
    request["params"]["name"] = json!("search_source");
    request["params"]["arguments"] = json!({"query":"one","wholeWord":true});
    client.write(&request);
    let reply = client.read();
    assert_eq!(reply["result"]["resultType"], "complete");
    assert!(reply["result"].get("ttlMs").is_none());
    assert!(reply["result"].get("cacheScope").is_none());
    assert_eq!(content(&reply)["returnedMatches"], 1);
    request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    client.write(&request);
    assert_eq!(client.read()["error"]["code"], -32022);
    client.close();
}

#[test]
fn errors_and_oversized_frames_do_not_break_next_call() {
    let mut client = Client::new();
    client.write("not json");
    assert_eq!(client.read()["error"]["code"], -32700);
    client.write("a".repeat(1_048_600));
    assert_eq!(client.read()["error"]["code"], -32600);
    client.write(json!({"jsonrpc":"2.0","id":1,"method":"xyz"}));
    assert_eq!(client.read()["error"]["code"], -32601);
    client.write(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"unknown"}}));
    assert_eq!(client.read()["error"]["code"], -32602);
    for args in [
        json!({"query":""}),
        json!({"query":"a","useRegex":true}),
        json!({"query":"a","limit":-1}),
        json!({"query":"test","cursor":"fake"}),
    ] {
        assert_eq!(client.call(json!(42), args)["result"]["isError"], true);
    }
    client.write(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42}}),
    );
    client.write(json!({"jsonrpc":"2.0","id":99,"method":"ping"}));
    assert_eq!(client.read()["result"], json!({}));
    client.close();
}

#[test]
fn long_lines_and_context_fit_the_wire_limit_without_losing_matches() {
    let mut client = Client::new();
    let mut args = json!({"query":"Quoted","limit":50,"perFile":50,"contextLines":3});
    let mut collected = HashSet::new();
    loop {
        let response = client.call(json!("a".repeat(180)), args.clone());
        assert_eq!(response["result"]["isError"], false);
        let page = content(&response);
        for line in page["files"][0]["matches"].as_array().unwrap() {
            assert!(line["text"].as_str().unwrap().contains("Quoted"));
            assert!(collected.insert(line["line"].as_u64().unwrap()));
        }
        if page["hasMore"] == false {
            break;
        }
        args["cursor"] = page["nextCursor"].clone();
    }
    assert_eq!(collected.len(), 120);
    client.close();
}

#[test]
fn concurrent_searches_keep_their_ids_and_drain_at_eof() {
    let mut client = Client::new();
    for id in 0..20u64 {
        let query = if id.is_multiple_of(2) { "one" } else { "zzz" };
        client.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"search_source","arguments":{"query":query}}}));
    }
    client.close();
    let mut ids = HashSet::new();
    for _ in 0..20 {
        let reply = client.read();
        let id = reply["id"].as_u64().unwrap();
        assert!(ids.insert(id));
        assert_eq!(
            content(&reply)["returnedMatches"],
            // Both "one" and "TickComponent" contain this substring.
            if id.is_multiple_of(2) { 2 } else { 0 }
        );
    }
}
