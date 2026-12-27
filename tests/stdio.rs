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
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || tx.send(line).is_err() {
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
        self.read_with_limit(4096)
    }

    fn read_with_limit(&self, limit: usize) -> Value {
        let line = self
            .output
            .recv_timeout(Duration::from_secs(5))
            .expect("server did not reply");
        assert!(line.ends_with('\n'));
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["jsonrpc"], "2.0");
        if response["result"].get("content").is_some() {
            assert!(line.len() <= limit, "{} bytes exceed {limit}", line.len());
        }
        response
    }

    fn call(&mut self, id: Value, args: Value) -> Value {
        self.tool(id, "search_source", args)
    }

    fn tool(&mut self, id: Value, name: &str, args: Value) -> Value {
        self.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":args}}));
        let limit = match (name, args["maxResponseBytes"].as_u64()) {
            ("search_source" | "read_source" | "read_ranges", Some(n @ (8192 | 16384))) => {
                n as usize
            }
            _ => 4096,
        };
        let reply = self.read_with_limit(limit);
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
fn windows_bridge_handles_a_partial_reply_and_cancel_on_disconnect() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt},
        net::windows::named_pipe::ServerOptions,
        runtime::Builder,
        time::timeout,
    };

    let name = format!("interrupted-{}", std::process::id());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["connect", &name]);
    let mut client = Client::spawn(cmd, None);
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                      "io.modelcontextprotocol/clientCapabilities":{}});
    for method in ["server/discover", "tools/list"] {
        client.write(json!({"jsonrpc":"2.0","id":method,"method":method,"params":{"_meta":meta}}));
        let reply = client.read();
        assert_eq!(reply["id"], method);
        assert_eq!(reply["result"]["ttlMs"], 0);
        assert_eq!(reply["result"]["resultType"], "complete");
    }

    // Simulate a host that receives concurrent requests but exits mid-response.
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(format!(r"\\.\pipe\CodeSearch-v1-{name}"))
            .unwrap();
        for id in ["cancelled", "interrupted"] {
            client.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"_meta":meta,"name":"search_source","arguments":{"query":"needle"}}}));
        }
        client.write(json!({"jsonrpc":"2.0","method":"notifications/cancelled",
                            "params":{"requestId":"cancelled"}}));
        timeout(Duration::from_secs(5), async {
            server.connect().await.unwrap();
            let mut lines = tokio::io::BufReader::new(&mut server).lines();
            for method in ["tools/call", "tools/call", "notifications/cancelled"] {
                let line = lines.next_line().await.unwrap().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["method"],
                    method
                );
            }
            server
                .write_all(br#"{"jsonrpc":"2.0","id":"interrupted","result":"#)
                .await
                .unwrap();
        })
        .await
        .unwrap();
    });
    // Release the outstanding Windows I/O handles before waiting for EOF.
    drop(rt);
    let reply = client.read();
    assert_eq!(reply["id"], "interrupted");
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(reply["result"]["resultType"], "complete");
    assert_eq!(content(&reply)["error"], "unavailable");
    client.write(json!({"jsonrpc":"2.0","method":"ping","id":3}));
    assert_eq!(client.read()["id"], 3);
    client.close();
}

#[cfg(windows)]
#[test]
fn windows_shared_host_isolates_clients_and_tracks_edits_once() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("Source.cpp");
    fs::write(
        &file,
        format!("#if FIRST\noriginal\n#endif\n{}", "a\n".repeat(1998)),
    )
    .unwrap();
    fs::write(
        dir.path().join("Source.h"),
        format!("needle {}\n", "字".repeat(63)).repeat(60),
    )
    .unwrap();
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
    let original = content(&a.read());
    assert_eq!(original["returnedMatches"], 1);
    #[cfg(feature = "cpp-guards")]
    assert_eq!(original["files"][0]["matches"][0]["guardLines"], json!([1]));
    assert_eq!(content(&b.read())["returnedMatches"], 0);
    let window = json!({"root":original["files"][0]["root"],"file":"Source.cpp",
        "query":"original","startLine":2,"endLine":2,"contextLines":3,
        "expectedGeneration":original["generation"]});
    let scoped = content(&a.call(json!(20), window.clone()));
    assert_eq!(scoped["scopeStatus"], "indexed");
    assert_eq!(scoped["files"], original["files"]);
    // Both the bridge and the index owner parse the request. Exercise actual
    // frames larger than the preceding tier through the named pipe.
    for bytes in [8192, 16384] {
        let args = json!({"query":"needle","file":"Source.h","limit":50,"maxResponseBytes":bytes});
        let reply = a.call(json!(bytes), args);
        assert_eq!(reply["result"]["isError"], false);
        assert!(serde_json::to_vec(&reply).unwrap().len() > bytes / 2);
        let page = content(&reply);
        assert_eq!(page["hasMore"], true);
        assert_eq!(page["files"][0]["matches"][0]["line"], 1);
    }
    let mut read = json!({"root":original["files"][0]["root"],"file":"Source.cpp",
                          "startLine":1,"endLine":2001});
    let first = content(&a.tool(json!(11), "read_source", read.clone()));
    assert_eq!(first["hasMore"], true);
    read["cursor"] = first["nextCursor"].clone();
    let mut ranges = json!({"root":read["root"],"expectedGeneration":original["generation"],
        "maxResponseBytes":8192,
        "ranges":[{"file":"Source.cpp","startLine":1,"endLine":2001}]});
    let batch = content(&a.tool(json!(15), "read_ranges", ranges.clone()));
    assert_eq!(batch["hasMore"], true);
    assert!(batch["parts"][0]["endLine"].as_u64().unwrap() > 1000);
    ranges["cursor"] = batch["nextCursor"].clone();
    let mut files = json!({"root":read["root"],"limit":1});
    let first = content(&a.tool(json!(18), "list_indexed_files", files.clone()));
    assert_eq!(first["paths"], json!(["Source.cpp"]));
    files["cursor"] = first["nextCursor"].clone();
    fs::write(&file, "#if SECOND\n#else\nreplacement\n#endif\n").unwrap();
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
    #[cfg(feature = "cpp-guards")]
    assert_eq!(
        updated["files"][0]["matches"][0]["guardLines"],
        json!([1, 2])
    );
    let info = content(&a.tool(json!(17), "index_info", json!({"root":read["root"]})));
    assert_eq!(info["generation"], updated["generation"]);
    assert_eq!(
        content(&a.call(json!(21), window))["error"],
        "stale_generation"
    );
    assert_eq!(
        content(&a.tool(json!(19), "list_indexed_files", files))["error"],
        "invalid_cursor"
    );
    assert_eq!(
        content(&a.tool(json!(16), "read_ranges", ranges))["error"],
        "stale_generation"
    );
    assert_eq!(
        content(&a.tool(json!(12), "read_source", read.clone()))["error"],
        "invalid_cursor"
    );
    read.as_object_mut().unwrap().remove("cursor");
    read["expectedGeneration"] = original["generation"].clone();
    assert_eq!(
        content(&a.tool(json!(13), "read_source", read))["error"],
        "stale_generation"
    );
    assert_eq!(
        updated["generation"],
        content(&a.call(json!(14), json!({"query":"replacement"})))["generation"]
    );
    a.close();
    assert_eq!(
        content(&b.call(json!(13), json!({"query":"original"})))["returnedMatches"],
        0
    );
    for id in 20..40 {
        b.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"search_source","arguments":{"query":"replacement"}}}));
    }
    b.close();
    let mut ids = HashSet::new();
    for _ in 20..40 {
        let reply = b.read();
        assert!(ids.insert(reply["id"].as_u64().unwrap()));
        assert_eq!(content(&reply)["returnedMatches"], 1);
    }
    assert_eq!(ids, (20..40).collect());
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
    let merged = run(&[
        "search", "tick", "-i", "-w", "-C", "1", "--format", "blocks",
    ]);
    assert_eq!(merged["returnedMatches"], 2);
    assert_eq!(
        merged["files"][0]["blocks"][0]["text"],
        "Tick()\nTickComponent()\ntICK()"
    );
    let multi = run(&[
        "search",
        "TickComponent",
        "--or",
        "Tick",
        "--or",
        "missing",
        "-w",
    ]);
    assert_eq!(multi["returnedMatches"], 2);
    assert_eq!(multi["files"][0]["matches"][0]["queryIds"], json!([2]));
    assert_eq!(multi["files"][0]["matches"][1]["queryIds"], json!([1]));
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
    assert_eq!(listed.len(), 5);
    let search = listed
        .iter()
        .find(|t| t["name"] == "search_source")
        .unwrap();
    let description = search["description"].as_str().unwrap();
    for hint in [
        "ClassName::FunctionName",
        "next line",
        "_Implementation",
        "_Validate",
    ] {
        assert!(description.contains(hint));
    }
    assert_eq!(
        description.contains("guardLines"),
        cfg!(feature = "cpp-guards")
    );
    if cfg!(feature = "cpp-guards") {
        assert!(description.contains("wrapper macro definitions"));
        assert!(description.contains("read_ranges"));
        assert!(
            description.contains("Missing guardLines does not establish unconditional compilation")
        );
    }
    let schema = &search["inputSchema"];
    assert_eq!(
        schema["oneOf"],
        json!([{"required":["query"]},{"required":["queries"]}])
    );
    let queries = &schema["properties"]["queries"];
    assert_eq!(queries["minItems"], 1);
    assert_eq!(queries["maxItems"], 8);
    assert_eq!(queries["items"]["maxLength"], 256);
    let format = &schema["properties"]["format"];
    assert_eq!(format["enum"], json!(["matches", "blocks"]));
    assert_eq!(format["default"], "matches");
    for key in ["startLine", "endLine", "expectedGeneration"] {
        assert_eq!(schema["properties"][key]["type"], "integer");
        assert_eq!(schema["properties"][key]["minimum"], 1);
    }
    assert_eq!(
        schema["dependentRequired"],
        json!({"startLine":["root","file","endLine"],"endLine":["root","file","startLine"]})
    );
    assert_eq!(schema["not"]["required"], json!(["file", "filePattern"]));
    let batch = listed.iter().find(|t| t["name"] == "read_ranges").unwrap();
    let schema = &batch["inputSchema"];
    assert_eq!(schema["required"], json!(["root", "ranges"]));
    let ranges = &schema["properties"]["ranges"];
    assert_eq!(ranges["minItems"], 1);
    assert_eq!(ranges["maxItems"], 8);
    assert_eq!(ranges["items"]["additionalProperties"], false);
    assert_eq!(
        ranges["items"]["required"],
        json!(["file", "startLine", "endLine"])
    );
    let info = listed.iter().find(|t| t["name"] == "index_info").unwrap();
    let schema = &info["inputSchema"];
    assert_eq!(schema["required"], json!(["root"]));
    assert_eq!(
        schema["properties"]["root"],
        batch["inputSchema"]["properties"]["root"]
    );
    let files = listed
        .iter()
        .find(|t| t["name"] == "list_indexed_files")
        .unwrap();
    let schema = &files["inputSchema"];
    assert_eq!(schema["required"], json!(["root"]));
    let props = &schema["properties"];
    assert_eq!(props["root"], info["inputSchema"]["properties"]["root"]);
    assert_eq!(props["filePattern"]["maxLength"], 1024);
    assert_eq!(props["limit"]["minimum"], 1);
    assert_eq!(props["limit"]["maximum"], 50);
    assert_eq!(props["limit"]["default"], 10);
    assert_eq!(props["cursor"]["maxLength"], 96);
    assert!(listed.iter().any(|t| t["name"] == "read_source"));
    for tool in listed {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let properties = &tool["inputSchema"]["properties"];
        if !matches!(
            tool["name"].as_str(),
            Some("search_source" | "read_source" | "read_ranges")
        ) {
            assert!(properties.get("maxResponseBytes").is_none());
        } else {
            let bytes = &properties["maxResponseBytes"];
            assert_eq!(bytes["type"], "integer");
            assert_eq!(bytes["enum"], json!([4096, 8192, 16384]));
            assert_eq!(bytes["default"], 4096);
        }
    }
    let mut args = json!({"query":"Tick","wholeWord":true,"limit":2});
    let first = content(&client.call(json!("first"), args.clone()));
    assert_eq!(first["files"][0]["matches"][0]["line"], 2);
    assert!(first["files"][0]["matches"][0].get("queryIds").is_none());
    assert!(first["files"][0]["matches"][0].get("guardLines").is_none());
    assert_eq!(first["returnedMatches"], 2);
    assert_eq!(first["hasMore"], true);
    args["cursor"] = first["nextCursor"].clone();
    let mut changed = args.clone();
    changed["format"] = json!("blocks");
    assert_eq!(
        content(&client.call(json!(3), changed))["error"],
        "invalid_cursor"
    );
    let second = content(&client.call(json!("second"), args));
    assert_eq!(second["files"][0]["matches"][0]["line"], 5);
    assert_eq!(second["hasMore"], false);
    let empty = client.call(json!(4), json!({"query":"no_such_needle"}));
    assert_eq!(empty["result"]["isError"], false);
    assert_eq!(content(&empty)["returnedMatches"], 0);
    client.close();
}

#[cfg(feature = "cpp-guards")]
#[test]
fn guard_lines_lead_to_the_same_snapshot_in_a_single_batch() {
    let dir = tempdir().unwrap();
    let body = format!(
        "#if WITH_EDITOR\r\n{}bool Demo::RequestLevel() {{}}\r\n#else\r\n// RequestLevel\r\n#endif\r\n",
        "// padding\r\n".repeat(120),
    );
    let path = dir.path().join("Demo.cpp");
    fs::write(&path, body).unwrap();
    fs::write(
        dir.path().join("Demo.h"),
        "#if WITH_EDITOR\nbool RequestLevel();\n#endif",
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let mut client = Client::spawn(cmd, Some(dir));
    let page = content(&client.call(json!(1), json!({"query":"RequestLevel","contextLines":1})));
    let files = &page["files"];
    let first = &files[0]["matches"][0];
    assert_eq!(first["line"], 122);
    assert_eq!(first["guardLines"], json!([1]));
    assert_eq!(files[0]["matches"][1]["guardLines"], json!([1, 123]));
    assert_eq!(files[1]["matches"][0]["guardLines"], json!([1]));
    let mut args = json!({
        "root":files[0]["root"], "expectedGeneration":page["generation"],
        "ranges":[
            {"file":files[0]["path"], "startLine":first["guardLines"][0], "endLine":1},
            {"file":files[0]["path"], "startLine":first["line"], "endLine":124},
            {"file":files[1]["path"], "startLine":files[1]["matches"][0]["guardLines"][0], "endLine":2}
        ]
    });
    fs::write(path, "changed").unwrap();
    let read = content(&client.tool(json!(2), "read_ranges", args.clone()));
    assert_eq!(read["generation"], page["generation"]);
    assert_eq!(read["hasMore"], false);
    assert_eq!(read["parts"][0]["text"], "#if WITH_EDITOR\n");
    assert_eq!(
        read["parts"][1]["text"],
        "bool Demo::RequestLevel() {}\n#else\n// RequestLevel\n"
    );
    assert_eq!(
        read["parts"][2]["text"],
        "#if WITH_EDITOR\nbool RequestLevel();\n"
    );
    args["expectedGeneration"] = json!(page["generation"].as_u64().unwrap() + 1);
    assert_eq!(
        content(&client.tool(json!(3), "read_ranges", args))["error"],
        "stale_generation"
    );
    client.close();
}

#[cfg(feature = "cpp-guards")]
#[test]
fn guard_chains_page_whole_then_yield_to_the_hit_under_the_modern_frame_limit() {
    let dir = tempdir().unwrap();
    let padding = format!("// {}\n", "\\\"\t".repeat(80)).repeat(3);
    let body = format!(
        "#if OUTER\n#if A\n{}{padding}hit1\nhit2\n{padding}#endif\n{}hit3\n{}hit4\n#endif\nhit5\n",
        "#elif B\n".repeat(500),
        "#if DEEP\n".repeat(2_000),
        "#endif\n".repeat(2_000),
    );
    fs::write(dir.path().join("Deep.cpp"), body).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let mut client = Client::spawn(cmd, Some(dir));
    let chain = json!((1..=502).collect::<Vec<_>>());
    let deep_chain = json!(std::iter::once(1).chain(512..=2511).collect::<Vec<_>>());
    for (format, context) in [("matches", 0), ("matches", 3), ("blocks", 0), ("blocks", 3)] {
        for bytes in [4096, 8192, 16384] {
            let mut request = json!({"jsonrpc":"2.0","id":"x".repeat(190),"method":"tools/call",
                "params":{"name":"search_source",
                    "arguments":{"queries":["hit","hit"],"format":format,"limit":50,
                                 "contextLines":context,"maxResponseBytes":bytes},
                    "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                             "io.modelcontextprotocol/clientCapabilities":{}}}});
            let mut lines = Vec::new();
            let mut pages = 0;
            loop {
                client.write(&request);
                let reply = client.read_with_limit(bytes); // checks the whole frame, including LF
                assert_eq!(reply["result"]["isError"], false);
                let page = content(&reply);
                let file = &page["files"][0];
                let hits: Vec<_> = if format == "blocks" {
                    file["blocks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|b| b["hits"].as_array().unwrap())
                        .collect()
                } else {
                    file["matches"].as_array().unwrap().iter().collect()
                };
                assert!(!hits.is_empty());
                assert_eq!(page["returnedMatches"], hits.len());
                pages += 1;
                for hit in hits {
                    assert_eq!(hit["queryIds"], json!([1, 2]));
                    lines.push(hit["line"].as_u64().unwrap());
                    match lines.len() {
                        1 | 2 => {
                            assert_eq!(hit["guardLines"], chain);
                            if bytes == 4096 {
                                assert_eq!(pages, lines.len());
                                assert!(hit.get("before").is_none() && hit.get("after").is_none());
                            }
                        }
                        3 if bytes == 16384 => assert_eq!(hit["guardLines"], deep_chain),
                        3 | 5 => assert!(hit.get("guardLines").is_none()),
                        4 => assert_eq!(hit["guardLines"], json!([1])),
                        _ => panic!("duplicate hit"),
                    }
                }
                if page["hasMore"] == false {
                    break;
                }
                request["params"]["arguments"]["cursor"] = page["nextCursor"].clone();
            }
            assert_eq!(lines, [506, 507, 2512, 4513, 4515]);
            if bytes == 4096 {
                assert!(pages >= 3);
            }
        }
    }
    client.close();
}

#[test]
fn list_indexed_files_filters_snapshot_paths_and_feeds_read_source() {
    let dir = tempdir().unwrap();
    let game = dir.path().join("Game");
    let engine = dir.path().join("Engine");
    let path = "Source/WorldPartition/WorldPartitionSubsystem.cpp";
    for root in [&game, &engine] {
        fs::create_dir_all(root.join("Source/WorldPartition")).unwrap();
        fs::write(root.join(path), "snapshot\n").unwrap();
    }
    fs::write(game.join("Empty.h"), "").unwrap();
    fs::write(game.join("Binary.cpp"), b"\0").unwrap();
    fs::write(game.join("Excluded.txt"), "hidden").unwrap();
    fs::write(engine.join("Other.cpp"), "other root").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"])
        .arg(&game)
        .arg("--engine-root")
        .arg(&engine);
    let mut client = Client::spawn(cmd, None);
    let all = content(&client.tool(json!(1), "list_indexed_files", json!({"root":"game"})));
    assert_eq!(all["root"], "Game");
    assert_eq!(all["paths"], json!(["Empty.h", path]));
    assert_eq!(all["hasMore"], false);
    fs::remove_file(game.join(path)).unwrap();
    fs::write(game.join("Later.cpp"), "new").unwrap();
    for pattern in [
        "Source/WorldPartition/**WorldPartitionSubsystem.cpp",
        r"source\*.CPP",
        "*.cpp",
    ] {
        let page = content(&client.tool(
            json!(2),
            "list_indexed_files",
            json!({"root":"Game","filePattern":pattern,"limit":1}),
        ));
        assert_eq!(page["paths"], json!([path]));
        assert_eq!(page["generation"], all["generation"]);
        assert_eq!(page["hasMore"], false);
        assert!(page.get("nextCursor").is_none());
    }
    let read = content(&client.tool(
        json!(3),
        "read_source",
        json!({
            "root":all["root"],"file":all["paths"][1],"expectedGeneration":all["generation"],
            "startLine":1,"endLine":1
        }),
    ));
    assert_eq!(read["text"], "snapshot\n");
    let miss = client.tool(json!(4), "list_indexed_files",
        json!({"root":"Game","filePattern":"Source/WorldPartition/**WorldPartitionSubSystemBad.cpp"}));
    assert_eq!(miss["result"]["isError"], false);
    let page = content(&miss);
    assert_eq!(page["paths"], json!([]));
    assert_eq!(page["hasMore"], false);
    assert!(page.get("nextCursor").is_none());
    client.close();
}

#[test]
fn list_indexed_files_pages_in_search_order_and_binds_the_request() {
    let dir = tempdir().unwrap();
    let game = dir.path().join("Game");
    let other = dir.path().join("Other");
    fs::create_dir_all(game.join("Plugins")).unwrap();
    fs::create_dir(game.join("ThirdParty")).unwrap();
    fs::create_dir(&other).unwrap();
    for path in [
        "Z.cpp",
        "B.cpp",
        "Plugins/A.cpp",
        "ThirdParty/A.cpp",
        "ThirdParty/Z.h",
    ] {
        fs::write(game.join(path), "hit").unwrap();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--no-default-excludes", "--project-root"])
        .arg(&game)
        .arg("--project-root")
        .arg(&other);
    let mut client = Client::spawn(cmd, None);
    let info = content(&client.tool(json!(0), "index_info", json!({"root":"Game"})));
    assert_eq!(info["excludedDirs"], json!([]));
    assert_eq!(info["excludePatterns"], json!([]));
    let mut args = json!({"root":"Game","filePattern":"*.cpp","limit":2});
    let first = content(&client.tool(json!(1), "list_indexed_files", args.clone()));
    assert_eq!(first["paths"], json!(["B.cpp", "Z.cpp"]));
    assert_eq!(first["hasMore"], true);
    args["cursor"] = first["nextCursor"].clone();
    for (key, value) in [
        ("root", json!("Other")),
        ("filePattern", json!("*.h")),
        ("limit", json!(3)),
        ("cursor", json!("fake")),
    ] {
        let mut invalid = args.clone();
        invalid[key] = value;
        assert_eq!(
            content(&client.tool(json!(2), "list_indexed_files", invalid))["error"],
            "invalid_cursor"
        );
    }
    let mut search = args.clone();
    search["query"] = json!("hit");
    assert_eq!(
        content(&client.call(json!(3), search))["error"],
        "invalid_cursor"
    );
    let second = content(&client.tool(json!(4), "list_indexed_files", args));
    assert_eq!(
        second["paths"],
        json!(["Plugins/A.cpp", "ThirdParty/A.cpp"])
    );
    assert_eq!(second["hasMore"], false);
    assert!(second.get("nextCursor").is_none());
    client.close();
}

#[test]
fn list_indexed_files_rejects_invalid_arguments() {
    let mut client = Client::new();
    let root = content(&client.call(json!(1), json!({"query":"one"})))["files"][0]["root"].clone();
    for args in [
        json!({}),
        json!([root, "*.cpp", 10, "bad"]),
        json!({"root":"  "}),
        json!({"root":"unknown"}),
        json!({"root":root,"query":"Tick"}),
        json!({"root":root,"maxResponseBytes":8192}),
        json!({"root":root,"limit":0}),
        json!({"root":root,"limit":51}),
        json!({"root":root,"filePattern":"["}),
        json!({"root":root,"filePattern":"  "}),
        json!({"root":root,"filePattern":null}),
        json!({"root":root,"filePattern":"字".repeat(342)}),
        json!({"root":root,"cursor":null}),
    ] {
        let reply = client.tool(json!(1), "list_indexed_files", args);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(content(&reply)["error"], "invalid_arguments");
    }
    client.close();
}

#[test]
fn list_indexed_files_resumes_whole_paths_under_the_modern_frame_limit() {
    let dir = tempdir().unwrap();
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let paths: Vec<_> = (0..40)
        .map(|n| format!("{n:02}-{}.h", "目录".repeat(30)))
        .collect();
    for path in &paths {
        fs::write(dir.path().join(path), "").unwrap();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let mut client = Client::spawn(cmd, None);
    let default = content(&client.tool(json!(1), "list_indexed_files", json!({"root":root})));
    assert_eq!(default["paths"], json!(paths[..10]));
    let mut request = json!({"jsonrpc":"2.0","id":"x".repeat(190),"method":"tools/call",
        "params":{"name":"list_indexed_files","arguments":{"root":root,"limit":50},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}});
    let mut offset = 0;
    loop {
        client.write(&request);
        let reply = client.read();
        assert_eq!(reply["result"]["resultType"], "complete");
        let page = content(&reply);
        let count = page["paths"].as_array().unwrap().len();
        assert!((1..paths.len()).contains(&count));
        assert_eq!(page["paths"], json!(paths[offset..offset + count]));
        offset += count;
        assert_eq!(page["hasMore"], offset < paths.len());
        if offset == paths.len() {
            break;
        }
        request["params"]["arguments"]["cursor"] = page["nextCursor"].clone();
    }
    client.close();
}

#[test]
fn unknown_root_lists_retryable_aliases_for_every_tool_even_without_hits() {
    let dir = tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.arg("--no-watch");
    for (flag, path) in [
        ("--project-root", "first/Game"),
        ("--project-root", "second/Game"),
        ("--engine-root", "引擎"),
        ("--engine-root", "third/Game"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(&path).unwrap();
        cmd.arg(flag).arg(path);
    }
    let mut client = Client::spawn(cmd, None);
    let aliases = json!(["Game", "Game-2", "引擎", "Game-3"]);
    let miss = content(&client.call(json!(1), json!({"query":"absent"})));
    assert_eq!(miss["returnedMatches"], 0);
    assert!(miss.get("availableRoots").is_none());

    let range = json!({"file":"Game.cpp","startLine":1,"endLine":1});
    let batch = json!({"ranges":[range]});
    for (name, mut args) in [
        ("index_info", json!({})),
        ("list_indexed_files", json!({})),
        ("search_source", json!({"query":"absent"})),
        ("read_source", range),
        ("read_ranges", batch),
    ] {
        args["root"] = json!(dir.path().join("first/Game"));
        let reply = client.tool(json!(name), name, args);
        assert_eq!(reply["result"]["isError"], true, "{name}");
        assert_eq!(
            content(&reply),
            json!({
                "error":"invalid_arguments",
                "message":"Unknown root. Retry with a configured root alias.",
                "availableRoots":aliases,
                "rootsTruncated":false
            }),
            "{name}"
        );
    }
    client.write(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let list = client.read();
    for tool in list["result"]["tools"].as_array().unwrap() {
        let root = &tool["inputSchema"]["properties"]["root"];
        assert_eq!(root["enum"], aliases);
        assert!(root["description"].as_str().unwrap().contains("alias"));
    }
    for alias in aliases.as_array().unwrap() {
        let info = client.tool(json!(3), "index_info", json!({"root":alias}));
        assert_eq!(content(&info)["root"], *alias);
    }
    client.close();
}

#[test]
fn index_info_reports_effective_rules_and_global_snapshot_coverage() {
    let dir = tempdir().unwrap();
    let game = dir.path().join("Game");
    let engine = dir.path().join("Engine");
    fs::create_dir_all(game.join("Private")).unwrap();
    fs::create_dir(&engine).unwrap();
    fs::write(game.join("Game.ini"), "Marker").unwrap();
    fs::write(game.join("Game.cpp"), "Marker").unwrap();
    fs::write(game.join("Private/Secret.ini"), "Marker").unwrap();
    fs::create_dir_all(game.join("Source/TempCache")).unwrap();
    fs::write(game.join("Source/TempCache/Skip.h"), "Marker").unwrap();
    fs::write(game.join("Test.generated.h"), "Marker").unwrap();
    fs::write(engine.join("Binary.h"), b"\0").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"])
        .arg(&game)
        .arg("--engine-root")
        .arg(&engine)
        .args([
            "--extensions",
            ".INI,h,ini",
            "--max-file-mib",
            "7",
            "--exclude-dir",
            "TempCache",
            "--exclude",
            r"Private\**",
            "--exclude",
            "**/Temp/**",
        ]);
    let mut client = Client::spawn(cmd, None);
    let page = content(&client.call(json!(1), json!({"query":"Marker"})));
    assert_eq!(page["returnedMatches"], 1);
    assert_eq!(page["files"][0]["path"], "Game.ini");
    fs::remove_file(engine.join("Binary.h")).unwrap();
    let reply = client.tool(json!(2), "index_info", json!({"root":"game"}));
    assert_eq!(reply["result"]["isError"], false);
    let info = content(&reply);
    assert_eq!(info["root"], "Game");
    assert_eq!(info["status"], "ready");
    assert_eq!(info["generation"], page["generation"]);
    assert_eq!(info["updating"], false);
    assert_eq!(info["serverVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["extensions"], json!(["h", "ini"]));
    assert_eq!(info["maxFileMiB"], 7);
    for name in ["Intermediate", "Content", "ThirdParty", "TempCache"] {
        assert!(
            info["excludedDirs"]
                .as_array()
                .unwrap()
                .contains(&json!(name))
        );
    }
    assert_eq!(
        info["excludePatterns"],
        json!([
            "*.generated.h",
            "**/generated.h",
            "Private/**",
            "**/Temp/**"
        ])
    );
    assert_eq!(info["rulesTruncated"], false);
    assert_eq!(info["coverageScope"], "global");
    assert_eq!(info["coverage"], page["coverage"]);
    assert_eq!(info["coverage"]["binary"], 1);
    assert!(
        !info
            .to_string()
            .contains(dir.path().file_name().unwrap().to_str().unwrap())
    );
    client.close();
}

#[test]
fn index_info_rejects_invalid_arguments_and_hides_non_relative_patterns() {
    let dir = tempdir().unwrap();
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    for pattern in [
        r"C:\private\**",
        "/private/**",
        r"\\host\private\**",
        "../private",
        "{public,/private}/**",
        "Local/**",
    ] {
        cmd.args(["--exclude", pattern]);
    }
    let mut client = Client::spawn(cmd, None);
    for args in [
        json!({}),
        json!([root]),
        json!({"root":null}),
        json!({"root":42}),
        json!({"root":"  "}),
        json!({"root":root,"cursor":"unexpected"}),
    ] {
        let reply = client.tool(json!(1), "index_info", args);
        assert_eq!(reply["result"]["isError"], true);
        let error = content(&reply);
        assert_eq!(error["error"], "invalid_arguments");
        assert!(error.get("availableRoots").is_none());
        assert!(error.get("rootsTruncated").is_none());
    }
    let info = content(&client.tool(json!(2), "index_info", json!({"root":root})));
    assert_eq!(
        info["excludePatterns"],
        json!(["*.generated.h", "**/generated.h", "Local/**"])
    );
    assert_eq!(info["rulesTruncated"], true);
    assert!(!info.to_string().contains("private"));
    client.close();
}

#[test]
fn index_info_keeps_whole_rules_within_the_modern_frame_budget() {
    let dir = tempdir().unwrap();
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--no-default-excludes", "--project-root"])
        .arg(dir.path());
    let patterns: Vec<_> = (0..60)
        .map(|i| format!("目录{i}/{}/*", "中文\"\t".repeat(8)))
        .collect();
    for pattern in &patterns {
        cmd.arg("--exclude").arg(pattern);
    }
    let mut client = Client::spawn(cmd, None);
    client.write(
        json!({"jsonrpc":"2.0", "id":"x".repeat(190), "method":"tools/call",
        "params":{"name":"index_info", "arguments":{"root":root},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}}),
    );
    let reply = client.read();
    assert_eq!(reply["result"]["resultType"], "complete");
    let info = content(&reply);
    assert_eq!(info["rulesTruncated"], true);
    let count = info["excludePatterns"].as_array().unwrap().len();
    assert!((1..patterns.len()).contains(&count));
    assert_eq!(info["excludePatterns"], json!(patterns[..count]));
    client.close();
}

#[test]
fn batch_or_reports_all_ids_once_and_keeps_literal_line_semantics() {
    let mut client = Client::new();
    let mut args = json!({"queries":["Component","Tick","one","Tick"],"file":"test.cpp","limit":3});
    let first = content(&client.call(json!(1), args.clone()));
    assert_eq!(first["returnedMatches"], 3);
    let hits = &first["files"][0]["matches"];
    assert_eq!(hits[0]["queryIds"], json!([3]));
    assert_eq!(hits[1]["queryIds"], json!([2, 4]));
    // "one" also occurs in "Component".
    assert_eq!(hits[2]["queryIds"], json!([1, 2, 3, 4]));
    assert_eq!(hits[2]["column"], 1);
    args["cursor"] = first["nextCursor"].clone();
    let last = content(&client.call(json!(2), args));
    assert_eq!(last["returnedMatches"], 2);
    assert_eq!(last["hasMore"], false);
    let block = content(&client.call(json!(3), json!({
        "queries":["Tick","TickComponent"], "wholeWord":true, "format":"blocks", "contextLines":1
    })));
    assert_eq!(block["returnedMatches"], 4);
    let hits = &block["files"][0]["blocks"][0]["hits"];
    assert_eq!(hits[0]["queryIds"], json!([1]));
    assert_eq!(hits[1]["queryIds"], json!([2]));
    let empty = content(&client.call(json!(4), json!({"queries":["oneTick","Tick()Tick"]})));
    assert_eq!(empty["returnedMatches"], 0);
    let long = content(&client.call(
        json!(5),
        json!({
            "queries":["absent","Quoted","字","uot","字字","Qu","\"","ed"],
            "file":"角色.h", "limit":50, "format":"blocks"
        }),
    ));
    assert_eq!(long["hasMore"], true);
    let hit = &long["files"][0]["blocks"][0]["hits"][0];
    assert_eq!(hit["column"], 1);
    assert_eq!(hit["queryIds"], json!([2, 3, 4, 5, 6, 7, 8]));
    client.close();
}

#[test]
fn exact_file_status_is_independent_of_matches_and_disk_state() {
    let dir = tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.arg("--no-watch");
    for root in ["Game", "Engine"] {
        let base = dir.path().join(root);
        fs::create_dir_all(base.join("Plugins")).unwrap();
        fs::write(base.join("Plugins/Task.cpp"), format!("{root}\nTick()")).unwrap();
        fs::write(base.join("Plugins/Task.txt"), "FileVersion").unwrap();
        for file in ["Plugins/Task.uplugin", "Game.uproject", "DefaultEngine.INI"] {
            fs::write(base.join(file), "FileVersion").unwrap();
        }
        cmd.arg("--project-root").arg(base);
    }
    let mut client = Client::spawn(cmd, None);
    for (file, query, status) in [
        ("Plugins/Task.cpp", "NoSuchAbility_4755XYZ", "indexed"),
        ("Plugins/Task_TYPO.cpp", "Tick", "not_in_index"),
        ("Plugins/Task.txt", "FileVersion", "not_in_index"),
    ] {
        let args = json!({"query":query,"root":"game","file":file});
        let reply = client.call(json!(1), args);
        assert_eq!(reply["result"]["isError"], false);
        let page = content(&reply);
        assert_eq!(page["returnedMatches"], 0);
        assert_eq!(page["files"], json!([]));
        assert_eq!(page["hasMore"], false);
        assert_eq!(page["scopeStatus"], status, "{file}");
    }
    for file in ["Plugins/Task.uplugin", "Game.uproject", "DefaultEngine.INI"] {
        let args = json!({"query":"FileVersion","root":"game","file":file});
        let page = content(&client.call(json!(1), args));
        assert_eq!(page["scopeStatus"], "indexed", "{file}");
        assert_eq!(page["returnedMatches"], 1);
    }

    fs::remove_file(dir.path().join("Game/Plugins/Task.cpp")).unwrap();
    let args = json!({"query":"Game","file":"plugins\\TASK.cpp"});
    let page = content(&client.call(json!(2), args));
    assert_eq!(page["scopeStatus"], "ambiguous");
    assert_eq!(page["returnedMatches"], 1);
    assert_eq!(page["files"][0]["root"], "Game");
    for args in [
        json!({"query":"missing"}),
        json!({"query":"missing","filePattern":"Plugins/*.cpp"}),
    ] {
        let page = content(&client.call(json!(3), args));
        assert!(page.get("scopeStatus").is_none());
    }
    client.close();
}

#[test]
fn line_range_search_clips_context_and_binds_bounds_and_generation_to_the_cursor() {
    let mut client = Client::new();
    let all = content(&client.call(json!(1), json!({"query":"Tick"})));
    let mut args = json!({"root":all["files"][0]["root"],"file":"TEST.cpp",
        "queries":["Component","Tick"],"startLine":3,"endLine":4,
        "expectedGeneration":all["generation"],"contextLines":3,"limit":1});
    let page = content(&client.call(json!(2), args.clone()));
    assert_eq!(page["scopeStatus"], "indexed");
    assert_eq!(page["returnedMatches"], 1);
    let hit = &page["files"][0]["matches"][0];
    assert_eq!(hit["line"], 3);
    assert_eq!(hit["queryIds"], json!([1, 2]));
    assert!(hit.get("before").is_none());
    assert_eq!(hit["after"], json!(["Tick()"]));
    args["cursor"] = page["nextCursor"].clone();
    assert!(args["cursor"].is_string());
    let mut start = args.clone();
    start["startLine"] = json!(2);
    let mut end = args.clone();
    end["endLine"] = json!(5);
    let mut full = args.clone();
    full.as_object_mut().unwrap().remove("startLine");
    full.as_object_mut().unwrap().remove("endLine");
    let mut unpinned = args.clone();
    unpinned
        .as_object_mut()
        .unwrap()
        .remove("expectedGeneration");
    for changed in [start, end, full, unpinned] {
        assert_eq!(
            content(&client.call(json!(3), changed))["error"],
            "invalid_cursor"
        );
    }
    let last = content(&client.call(json!(4), args));
    assert_eq!(last["hasMore"], false);
    let hit = &last["files"][0]["matches"][0];
    assert_eq!(hit["line"], 4);
    assert_eq!(hit["before"], json!(["TickComponent()"]));
    assert!(hit.get("after").is_none());
    client.close();
}

#[test]
fn search_rejects_invalid_line_ranges_and_checks_generation_even_without_a_file() {
    let mut client = Client::new();
    let page = content(&client.call(json!(1), json!({"query":"Tick"})));
    let root = &page["files"][0]["root"];
    for args in [
        json!({"query":"a","root":root,"file":"test.cpp","startLine":1}),
        json!({"query":"a","root":root,"file":"test.cpp","endLine":2}),
        json!({"query":"a","root":root,"startLine":1,"endLine":2}),
        json!({"query":"a","file":"test.cpp","startLine":1,"endLine":2}),
        json!({"query":"a","root":root,"file":"test.cpp","startLine":0,"endLine":2}),
        json!({"query":"a","root":root,"file":"test.cpp","startLine":2,"endLine":1}),
        json!({"query":"absent","root":root,"file":"test.cpp","startLine":6,"endLine":10}),
        json!({"query":"a","root":root,"file":"test.cpp","startLine":1,"endLine":2,"filePattern":"*"}),
        json!({"query":"a","root":root,"file":"test.cpp","startLine":1,"endLine":2,"filePattern":null}),
        json!({"query":"a","startLine":null}),
        json!({"query":"a","endLine":null}),
        json!({"query":"a","expectedGeneration":null}),
        json!({"query":"a","expectedGeneration":0}),
        json!({"query":"a","expectedGeneration":1.5}),
    ] {
        let reply = client.call(json!(2), args.clone());
        assert_eq!(reply["result"]["isError"], true, "{args}");
        assert_eq!(content(&reply)["error"], "invalid_arguments", "{args}");
    }
    let mut args =
        json!({"query":"Tick","filePattern":"*.cpp","expectedGeneration":page["generation"]});
    assert_eq!(
        content(&client.call(json!(3), args.clone()))["files"],
        page["files"]
    );
    args["expectedGeneration"] = json!(page["generation"].as_u64().unwrap() + 1);
    assert_eq!(
        content(&client.call(json!(4), args))["error"],
        "stale_generation"
    );
    client.close();
}

#[test]
fn blocks_deduplicate_context_across_rounds_and_preserve_hit_positions() {
    let dir = tempdir().unwrap();
    let mut rows = [""; 20];
    for n in [3, 4, 5, 6, 16, 18] {
        rows[n - 1] = "中 hit";
    }
    fs::write(dir.path().join("test.cpp"), rows.join("\r\n") + "\r\n").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let mut client = Client::spawn(cmd, Some(dir));
    let mut args = json!({"query":"hit","contextLines":2,"limit":10});
    let normal = content(&client.call(json!(1), args.clone()));
    assert_eq!(normal["returnedMatches"], 6);
    let file = &normal["files"][0];
    assert!(file.get("blocks").is_none());
    assert_eq!(file["matches"].as_array().unwrap().len(), 6);
    args["format"] = json!("blocks");
    let page = content(&client.call(json!(2), args));
    assert_eq!(page["returnedMatches"], 6);
    assert_eq!(page["hasMore"], false);
    assert!(page["files"][0].get("matches").is_none());
    let blocks = page["files"][0]["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    for (b, start, end) in [(&blocks[0], 1, 8), (&blocks[1], 14, 20)] {
        assert_eq!(b["startLine"], start);
        assert_eq!(b["endLine"], end);
        assert_eq!(b["text"], rows[start - 1..end].join("\n"));
    }
    let hits: Vec<_> = blocks
        .iter()
        .flat_map(|b| b["hits"].as_array().unwrap())
        .collect();
    assert_eq!(hits.len(), 6);
    for (i, hit) in hits.iter().enumerate() {
        assert_eq!(hit["line"], file["matches"][i]["line"]);
        assert_eq!(hit["column"], 5);
        assert_eq!(hit["order"], i + 1);
    }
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
    let tools_list = tools["result"]["tools"].as_array().unwrap();
    let read = tools_list
        .iter()
        .find(|t| t["name"] == "read_source")
        .unwrap();
    assert!(tools_list.iter().any(|t| t["name"] == "search_source"));
    let root = &read["inputSchema"]["properties"]["root"]["enum"][0];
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
    let generation = content(&reply)["generation"].clone();
    request["params"]["arguments"] = json!({"query":"Tick","root":root,"file":"test.cpp",
        "startLine":4,"endLine":99,"expectedGeneration":generation,"format":"blocks","contextLines":3});
    client.write(&request);
    let reply = client.read();
    assert_eq!(reply["result"]["resultType"], "complete");
    let page = content(&reply);
    assert_eq!(page["returnedMatches"], 2);
    let block = &page["files"][0]["blocks"][0];
    assert_eq!(block["startLine"], 4);
    assert_eq!(block["endLine"], 5);
    assert_eq!(block["text"], "Tick()\nTick()");
    request["params"]["name"] = json!("index_info");
    request["params"]["arguments"] = json!({"root":root});
    client.write(&request);
    let reply = client.read();
    let info = content(&reply);
    assert_eq!(info["generation"], generation);
    assert_eq!(
        info["serverVersion"],
        reply["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["version"]
    );
    assert!(info.get("buildCommit").is_some());
    if option_env!("CODESEARCH_BUILD_COMMIT").is_none() {
        assert!(info["buildCommit"].is_null());
    }
    let extensions = info["extensions"].as_array().unwrap();
    for ext in ["cpp", "ini", "uproject", "uplugin"] {
        assert!(extensions.contains(&json!(ext)), "{ext}");
    }
    assert_eq!(info["maxFileMiB"], 32);
    assert_eq!(
        info["excludePatterns"],
        json!(["*.generated.h", "**/generated.h"])
    );
    assert_eq!(info["rulesTruncated"], false);
    assert_eq!(
        info["coverage"],
        json!({"unreadable":0,"binary":0,"lossy":0,"tooLarge":0})
    );
    request["id"] = json!("a".repeat(190));
    request["params"]["name"] = json!("read_source");
    request["params"]["arguments"] = json!({"root":root,"file":"角色.h","startLine":1,"endLine":1});
    client.write(&request);
    let reply = client.read();
    assert_eq!(reply["result"]["resultType"], "complete");
    assert_eq!(content(&reply)["partialLine"], true);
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
        json!({}),
        json!({"query":"a","queries":["b"]}),
        json!({"query":"","queries":["b"]}),
        json!({"query":"a","queries":[]}),
        json!({"queries":[]}),
        json!({"queries":["x","y","z","q","w","e","t","r","u"]}),
        json!({"queries":["a", "   "]}),
        json!({"queries":["a", "b\nc"]}),
        json!({"queries":["a", "\0"]}),
        json!({"queries":["a", "猫".repeat(86)]}),
        json!({"queries":["a", 1]}),
        json!({"queries":"a"}),
        json!({"query":""}),
        json!({"query":"a","useRegex":true}),
        json!({"query":"a","limit":-1}),
        json!({"query":"test","cursor":"fake"}),
        json!({"query":"test","format":"unknown"}),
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
    for bytes in [4096, 8192, 16384] {
        check_long_lines(&mut client, bytes);
    }
    client.close();
}

fn check_long_lines(client: &mut Client, bytes: usize) {
    let mut args = json!({"query":"Quoted","file":"角色.h","limit":50,"perFile":50,
                          "contextLines":3,"maxResponseBytes":bytes});
    let mut collected = HashSet::new();
    loop {
        let response = client.call(json!("a".repeat(180)), args.clone());
        assert_eq!(response["result"]["isError"], false);
        let page = content(&response);
        assert_eq!(page["scopeStatus"], "indexed");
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
    let mut request = json!({"jsonrpc":"2.0","id":"a".repeat(190),"method":"tools/call",
        "params":{"name":"search_source","arguments":{"query":"Quoted","limit":50,
                "perFile":1,"contextLines":3,"format":"blocks","maxResponseBytes":bytes},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}});
    let mut next_line = 1;
    loop {
        client.write(&request);
        let page = content(&client.read_with_limit(bytes));
        let count = page["returnedMatches"].as_u64().unwrap();
        assert!(count > 0);
        let mut order = 0;
        for block in page["files"][0]["blocks"].as_array().unwrap() {
            let rows: Vec<_> = block["text"].as_str().unwrap().split('\n').collect();
            let start = block["startLine"].as_u64().unwrap();
            assert_eq!(block["endLine"], start + rows.len() as u64 - 1);
            for hit in block["hits"].as_array().unwrap() {
                order += 1;
                assert_eq!(hit["order"], order);
                assert_eq!(hit["line"], next_line);
                assert!(rows[(next_line - start) as usize].contains("Quoted"));
                next_line += 1;
            }
        }
        assert_eq!(count, order);
        if page["hasMore"] == false {
            break;
        }
        request["params"]["arguments"]["cursor"] = page["nextCursor"].clone();
    }
    assert_eq!(next_line, 121);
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

#[test]
fn reads_exact_snapshot_ranges_without_changing_the_index_or_reopening_files() {
    let dir = tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.arg("--no-watch");
    let lines = "    if (ready) { run(); }\r\n".repeat(65);
    for root in ["Game", "Engine"] {
        let base = dir.path().join(root);
        fs::create_dir_all(base.join("Plugins")).unwrap();
        fs::write(
            base.join("Plugins/Test.cpp"),
            format!("\u{feff}{root}\r\n\r\n{lines}尾"),
        )
        .unwrap();
        fs::write(base.join("excluded.txt"), "private").unwrap();
        cmd.arg("--project-root").arg(base);
    }
    let mut client = Client::spawn(cmd, None);
    let search = content(&client.call(json!(1), json!({"query":"ready"})));
    assert_eq!(search["files"][0]["root"], "Game");
    fs::write(dir.path().join("Game/Plugins/Test.cpp"), "changed").unwrap();
    let mut args = json!({"root":"game","file":"plugins\\TEST.cpp","startLine":1,"endLine":67,
                          "expectedGeneration":search["generation"]});
    let page = content(&client.tool(json!(2), "read_source", args.clone()));
    assert_eq!(
        page["text"],
        format!("Game\n\n{}", lines.replace("\r\n", "\n"))
    );
    assert_eq!(page["path"], "Plugins/Test.cpp");
    assert_eq!(page["endLine"], 67);
    assert_eq!(page["hasMore"], false);
    assert_eq!(page["eof"], false);
    args["startLine"] = json!(68);
    args["endLine"] = json!(100);
    let page = content(&client.tool(json!(3), "read_source", args.clone()));
    assert_eq!(page["text"], "尾");
    assert_eq!(page["endLine"], 68);
    assert_eq!(page["eof"], true);
    args["root"] = json!("Engine");
    args["startLine"] = json!(1);
    args["endLine"] = json!(1);
    assert_eq!(
        content(&client.tool(json!(4), "read_source", args.clone()))["text"],
        "Engine\n"
    );
    for (start, end) in [(0, 1), (3, 2), (69, 69)] {
        args["startLine"] = json!(start);
        args["endLine"] = json!(end);
        assert_eq!(
            content(&client.tool(json!(5), "read_source", args.clone()))["error"],
            "invalid_arguments"
        );
    }
    args["startLine"] = json!(1);
    for file in [
        "excluded.txt",
        "../Game/Plugins/Test.cpp",
        "Plugins/Typo.cpp",
    ] {
        args["file"] = json!(file);
        assert_eq!(
            content(&client.tool(json!(6), "read_source", args.clone()))["error"],
            "not_in_index"
        );
    }
    client.close();
}

#[test]
fn search_pages_grow_with_the_byte_budget_but_keep_the_default_hit_limit() {
    let mut client = Client::new();
    for format in ["matches", "blocks"] {
        let mut args = json!({"query":"Quoted","file":"角色.h","format":format,"limit":50});
        let mut previous = 0;
        for bytes in [4096, 8192, 16384] {
            args["maxResponseBytes"] = json!(bytes);
            let page = content(&client.call(json!(1), args.clone()));
            let count = page["returnedMatches"].as_u64().unwrap();
            assert!(count > previous && count <= 50);
            assert_eq!(page["hasMore"], true);
            previous = count;
        }
        args.as_object_mut().unwrap().remove("limit");
        assert_eq!(content(&client.call(json!(2), args))["returnedMatches"], 10);
    }
    client.close();
}

#[test]
fn response_budgets_are_validated_and_bound_to_search_and_read_cursors() {
    let mut client = Client::new();
    let root =
        content(&client.call(json!(1), json!({"query":"Quoted"})))["files"][0]["root"].clone();
    let range = json!({"file":"角色.h","startLine":1,"endLine":8});
    let mut single = range.clone();
    single["root"] = root.clone();
    let batch = json!({"root":root,"ranges":[range]});
    let search = json!({"query":"Quoted","limit":50});
    for (name, args) in [
        ("search_source", search),
        ("read_source", single),
        ("read_ranges", batch),
    ] {
        for invalid in json!([
            null, true, -1, 0, 4095, 8192.0, 8192.5, 12288, 32768, "8192"
        ])
        .as_array()
        .unwrap()
        {
            let mut bad = args.clone();
            bad["maxResponseBytes"] = invalid.clone();
            let reply = client.tool(json!(2), name, bad);
            assert_eq!(reply["result"]["isError"], true);
            assert_eq!(content(&reply)["error"], "invalid_arguments");
        }
        let default = content(&client.tool(json!(3), name, args.clone()));
        let mut explicit = args.clone();
        explicit["maxResponseBytes"] = json!(4096);
        assert_eq!(
            content(&client.tool(json!(4), name, explicit.clone())),
            default
        );
        explicit["cursor"] = default["nextCursor"].clone();
        assert!(explicit["cursor"].is_string());
        assert_eq!(
            client.tool(json!(5), name, explicit.clone())["result"]["isError"],
            false
        );
        explicit["maxResponseBytes"] = json!(8192);
        assert_eq!(
            content(&client.tool(json!(6), name, explicit))["error"],
            "invalid_cursor"
        );

        let mut large = args.clone();
        large["maxResponseBytes"] = json!(16384);
        let first = content(&client.tool(json!(7), name, large));
        let mut changed = args;
        changed["cursor"] = first["nextCursor"].clone();
        assert!(changed["cursor"].is_string());
        assert_eq!(
            content(&client.tool(json!(8), name, changed))["error"],
            "invalid_cursor"
        );
    }
    client.close();
}

#[test]
fn read_budgets_grow_whole_pages_and_preserve_split_utf8_lines() {
    let dir = tempdir().unwrap();
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let file = format!(
        "Engine/Source/Runtime/Engine/Private/{}/角色.cpp",
        "WorldPartition".repeat(5)
    );
    let path = dir.path().join(&file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = [
        "a".repeat(5000),
        "界".repeat(1600),
        "汉🦀".repeat(2600) + &"\"\\\t".repeat(240),
    ];
    fs::write(path, lines.join("\r\n") + "\r\ntail").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let mut client = Client::spawn(cmd, None);
    let single = json!({"root":root,"file":file,"startLine":1,"endLine":3});
    let ranges: Vec<_> = (1..=3)
        .map(|n| json!({"file":file,"startLine":n,"endLine":n}))
        .collect();
    let batch = json!({"root":root,"ranges":ranges});
    for (name, args) in [("read_source", single), ("read_ranges", batch)] {
        for (limit, first_page_lines) in [(4096, 0), (8192, 1), (16384, 2)] {
            let mut request = json!({"jsonrpc":"2.0","id":"a".repeat(190),"method":"tools/call",
                "params":{"name":name,"arguments":args,
                    "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                             "io.modelcontextprotocol/clientCapabilities":{}}}});
            request["params"]["arguments"]["maxResponseBytes"] = json!(limit);
            let mut text = String::new();
            let mut byte = 0;
            let mut pages = 0;
            loop {
                pages += 1;
                assert!(pages < 20);
                client.write(&request);
                let reply = client.read_with_limit(limit);
                assert_eq!(reply["result"]["isError"], false);
                let page = content(&reply);
                let parts = if name == "read_ranges" {
                    page["parts"].as_array().unwrap().as_slice()
                } else {
                    std::slice::from_ref(&page)
                };
                for part in parts {
                    let chunk = part["text"].as_str().unwrap();
                    if part["partialLine"] == true {
                        assert_eq!(part["startByte"], byte);
                        byte += chunk.strip_suffix('\n').unwrap_or(chunk).len();
                        assert_eq!(part["endByte"], byte);
                        if chunk.ends_with('\n') {
                            byte = 0;
                        }
                    }
                    text.push_str(chunk);
                }
                if pages == 1 {
                    assert!(text.len() > limit / 2);
                    assert_eq!(text.matches('\n').count(), first_page_lines);
                }
                if page["hasMore"] == false {
                    break;
                }
                request["params"]["arguments"]["cursor"] = page["nextCursor"].clone();
            }
            assert_eq!(text, lines.join("\n") + "\n");
        }
    }
    client.close();
}

#[test]
fn read_pages_follow_crlf_offsets_across_blocks_and_stop_at_the_requested_line() {
    let dir = tempdir().unwrap();
    let lines: Vec<_> = (1..=800)
        .map(|n| format!("{n} \"汉字\"\\\t{}", "x".repeat(100)))
        .collect();
    fs::write(dir.path().join("lines.cpp"), lines.join("\r\n")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let mut client = Client::spawn(cmd, None);
    let mut args = json!({"root":root, "file":"lines.cpp", "startLine":650, "endLine":799});
    let mut next = 650;
    let mut text = String::new();
    loop {
        let page = content(&client.tool(json!(1), "read_source", args.clone()));
        assert_eq!(page["startLine"], next);
        assert_eq!(page["partialLine"], false);
        assert!(page.get("startByte").is_none() && page.get("endByte").is_none());
        assert_eq!(page["eof"], false);
        let part = page["text"].as_str().unwrap();
        assert!(part.ends_with('\n'));
        next += part.lines().count();
        assert_eq!(page["endLine"], next - 1);
        text.push_str(part);
        if page["hasMore"] == false {
            assert!(page.get("nextCursor").is_none());
            break;
        }
        args["cursor"] = page["nextCursor"].clone();
    }
    assert!(args["cursor"].is_string());
    assert_eq!(text, lines[649..799].join("\n") + "\n");
    let reply = client.call(json!(2), json!({"query":"汉字", "cursor":args["cursor"]}));
    assert_eq!(content(&reply)["error"], "invalid_cursor");
    client.close();
}

#[test]
fn read_continuations_split_only_oversized_lines() {
    let mut client = Client::new();
    let search = content(&client.call(json!(1), json!({"query":"Quoted"})));
    let mut args =
        json!({"root":search["files"][0]["root"],"file":"角色.h","startLine":2,"endLine":4});
    let mut text = String::new();
    let mut byte = 0;
    let mut line = 2;
    loop {
        let page = content(&client.tool(json!("a".repeat(190)), "read_source", args.clone()));
        assert_eq!(page["partialLine"], true);
        assert_eq!(page["startLine"], line);
        assert_eq!(page["endLine"], line);
        assert_eq!(page["startByte"], byte);
        let part = page["text"].as_str().unwrap();
        assert!(!part.is_empty());
        text.push_str(part);
        byte += part.strip_suffix('\n').unwrap_or(part).len();
        assert_eq!(page["endByte"], byte);
        if part.ends_with('\n') {
            line += 1;
            byte = 0;
        }
        if page["hasMore"] == false {
            break;
        }
        assert_ne!(args["cursor"], page["nextCursor"]);
        args["cursor"] = page["nextCursor"].clone();
    }
    assert_eq!(
        text,
        format!("{}Quoted{}\n", "\"\\\t".repeat(256), "字".repeat(256)).repeat(3)
    );
    args["startLine"] = json!(1);
    assert_eq!(
        content(&client.tool(json!(7), "read_source", args.clone()))["error"],
        "invalid_cursor"
    );
    args["cursor"] = search["nextCursor"].clone();
    assert_eq!(
        content(&client.tool(json!(8), "read_source", args))["error"],
        "invalid_cursor"
    );
    client.close();
}

#[test]
fn read_ranges_returns_six_files_in_one_snapshot_and_matches_single_reads() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("UnrealEngine-Angelscript");
    let prefix = "Engine/Source/Runtime/Engine/Private/WorldPartition";
    fs::create_dir_all(root.join(prefix)).unwrap();
    let mut ranges = Vec::new();
    for n in 1..=6 {
        let file = format!("{prefix}/WorldPartitionStreamingPolicy{n}.cpp");
        let text = format!(
            "// {n}\r\n{}\r\ntail",
            "\tif (ready) { return true; }\r\n".repeat(8)
        );
        fs::write(root.join(&file), text).unwrap();
        ranges.push(json!({"file":file,"startLine":2,"endLine":10}));
    }
    fs::write(root.join("binary.cpp"), [0; 100]).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--engine-root"]).arg(&root);
    let mut client = Client::spawn(cmd, Some(dir));
    let search = content(&client.call(json!(1), json!({"query":"ready"})));
    let args = json!({"root":"unrealengine-angelscript", "ranges":ranges,
                      "expectedGeneration":search["generation"]});
    fs::write(root.join(ranges[0]["file"].as_str().unwrap()), "changed").unwrap();
    let page = content(&client.tool(json!(2), "read_ranges", args));
    assert_eq!(page["generation"], search["generation"]);
    assert_eq!(page["root"], "UnrealEngine-Angelscript");
    assert_eq!(page["coverage"]["binary"], 1);
    assert_eq!(page["hasMore"], false);
    assert!(page.get("nextCursor").is_none());
    assert_eq!(page["parts"].as_array().unwrap().len(), 6);
    for (i, mut range) in ranges.into_iter().enumerate() {
        range["root"] = page["root"].clone();
        range["expectedGeneration"] = page["generation"].clone();
        let single = content(&client.tool(json!(3), "read_source", range));
        let part = &page["parts"][i];
        assert_eq!(part["rangeId"], i + 1);
        assert_eq!(part["rangeComplete"], true);
        assert_eq!(
            part["text"],
            "\tif (ready) { return true; }\n".repeat(8) + "\n"
        );
        for key in ["path", "startLine", "endLine", "text"] {
            assert_eq!(part[key], single[key]);
        }
    }
    client.close();
}

#[test]
fn read_ranges_keeps_duplicates_and_isolates_lookup_and_eof_errors() {
    let mut client = Client::new();
    let root = content(&client.call(json!(1), json!({"query":"one"})))["files"][0]["root"].clone();
    let first = json!({"file":"TEST.cpp","startLine":2,"endLine":3});
    let missing = json!({"file":"missing.h","startLine":1,"endLine":1});
    let past_end = json!({"file":"test.cpp","startLine":6,"endLine":8});
    let tail = json!({"file":"test.cpp","startLine":5,"endLine":99});
    let reply = client.tool(
        json!(2),
        "read_ranges",
        json!({
            "root":root, "ranges":[first,missing,first,past_end,tail,missing,first,tail]
        }),
    );
    assert_eq!(reply["result"]["isError"], false);
    let page = content(&reply);
    assert_eq!(page["hasMore"], false);
    let parts = page["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 8);
    for (i, part) in parts.iter().enumerate() {
        assert_eq!(part["rangeId"], i + 1);
        assert_eq!(part["rangeComplete"], true);
        match i + 1 {
            1 | 3 | 7 => {
                assert_eq!(part["path"], "test.cpp");
                assert_eq!(part["text"], "Tick()\nTickComponent()\n");
            }
            2 | 6 => assert_eq!(
                *part,
                json!({"rangeId":i+1,"rangeComplete":true,"error":"not_in_index"})
            ),
            4 => assert_eq!(part["error"], "out_of_range"),
            _ => {
                assert_eq!(part["endLine"], 5);
                assert_eq!(part["text"], "Tick()\n");
            }
        }
    }
    client.close();
}

#[test]
fn read_ranges_rejects_invalid_batches_before_returning_any_parts() {
    let mut client = Client::new();
    let root = content(&client.call(json!(1), json!({"query":"one"})))["files"][0]["root"].clone();
    let valid = json!({"file":"test.cpp","startLine":1,"endLine":2});
    for args in [
        json!({"ranges":[valid]}),
        json!({"root":"unknown","ranges":[valid]}),
        json!({"root":root,"ranges":[]}),
        json!({"root":root,"ranges":[["test.cpp",1,2]]}),
        json!([root, [valid], null, null]),
        json!({"root":root,"ranges":vec![valid.clone(); 9]}),
        json!({"root":root,"ranges":[valid,{"file":"x.h","startLine":1}]}),
        json!({"root":root,"ranges":[valid,{"file":"x.h","startLine":2,"endLine":1}]}),
        json!({"root":root,"ranges":[{"file":"x.h","startLine":0,"endLine":1}]}),
        json!({"root":root,"ranges":[{"file":" ","startLine":1,"endLine":1}]}),
        json!({"root":root,"ranges":[{"root":root,"file":"x.h","startLine":1,"endLine":1}]}),
        json!({"root":root,"ranges":[valid],"expectedGeneration":0}),
        json!({"root":root,"ranges":[valid],"expectedGeneration":null}),
        json!({"root":root,"ranges":[valid],"cursor":null}),
        json!({"root":root,"ranges":[valid],"file":"test.cpp"}),
    ] {
        let reply = client.tool(json!(2), "read_ranges", args);
        assert_eq!(reply["result"]["isError"], true);
        let error = content(&reply);
        assert_eq!(error["error"], "invalid_arguments");
        assert!(error.get("parts").is_none());
    }
    let args = json!({"root":root,"ranges":[valid],"expectedGeneration":2});
    assert_eq!(
        content(&client.tool(json!(3), "read_ranges", args))["error"],
        "stale_generation"
    );
    client.close();
}

#[test]
fn read_ranges_resumes_between_and_within_ranges_and_binds_the_full_request() {
    let dir = tempdir().unwrap();
    let first = "a".repeat(2900);
    let second = "好".repeat(300);
    let long = "汉字\"\\\t🦀".repeat(600);
    let body = format!(
        "{first}\r\n{second}\r\n{long}\r\n{}",
        "line\r\n".repeat(900)
    );
    fs::write(dir.path().join("many.cpp"), &body).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codesearch"));
    cmd.args(["--no-watch", "--project-root"]).arg(dir.path());
    let root = dir.path().file_name().unwrap().to_str().unwrap();
    let mut client = Client::spawn(cmd, None);
    let mut args = json!({"root":root,"expectedGeneration":1,"ranges":[
        {"file":"many.cpp","startLine":1,"endLine":1},
        {"file":"many.cpp","startLine":2,"endLine":2},
        {"file":"many.cpp","startLine":3,"endLine":903}
    ]});
    let page = content(&client.tool(json!(1), "read_ranges", args.clone()));
    assert_eq!(page["parts"].as_array().unwrap().len(), 1);
    assert_eq!(page["parts"][0]["text"], first + "\n");
    assert_eq!(page["parts"][0]["rangeComplete"], true);
    assert_eq!(page["hasMore"], true);
    args["cursor"] = page["nextCursor"].clone();
    let mut reordered = args.clone();
    reordered["ranges"].as_array_mut().unwrap().swap(0, 1);
    let mut changed = args.clone();
    changed["ranges"][2]["endLine"] = json!(902);
    let mut altered = args.clone();
    altered["cursor"] = json!(format!("{}0", args["cursor"].as_str().unwrap()));
    for invalid in [reordered, changed, altered] {
        assert_eq!(
            content(&client.tool(json!(2), "read_ranges", invalid))["error"],
            "invalid_cursor"
        );
    }
    let single =
        json!({"root":root,"file":"many.cpp","startLine":2,"endLine":2,"cursor":args["cursor"]});
    assert_eq!(
        content(&client.tool(json!(3), "read_source", single))["error"],
        "invalid_cursor"
    );

    let mut text = String::new();
    let mut line = 2;
    let mut byte = 0;
    let mut pages = 0;
    loop {
        pages += 1;
        assert!(pages < 32);
        let page = content(&client.tool(json!("a".repeat(190)), "read_ranges", args.clone()));
        let parts = page["parts"].as_array().unwrap();
        assert!(!parts.is_empty());
        for part in parts {
            assert_eq!(part["startLine"], line);
            let chunk = part["text"].as_str().unwrap();
            assert!(!chunk.is_empty());
            if line == 2 {
                assert_eq!(part["rangeId"], 2);
                assert_eq!(part["rangeComplete"], true);
                assert_eq!(chunk, format!("{second}\n"));
            } else {
                assert_eq!(part["rangeId"], 3);
                assert_eq!(part["rangeComplete"], page["hasMore"] == false);
            }
            if line == 3 {
                assert_eq!(part["partialLine"], true);
                assert_eq!(part["startByte"], byte);
                byte += chunk.strip_suffix('\n').unwrap_or(chunk).len();
                assert_eq!(part["endByte"], byte);
                if chunk.ends_with('\n') {
                    assert_eq!(byte, long.len());
                }
            } else {
                assert!(part.get("startByte").is_none() && part.get("endByte").is_none());
            }
            text.push_str(chunk);
            line += chunk.matches('\n').count();
            assert_eq!(
                part["endLine"],
                if chunk.ends_with('\n') {
                    line - 1
                } else {
                    line
                }
            );
        }
        if page["hasMore"] == false {
            assert!(page.get("nextCursor").is_none());
            break;
        }
        assert_ne!(page["nextCursor"], args["cursor"]);
        args["cursor"] = page["nextCursor"].clone();
    }
    assert_eq!(line, 904);
    assert_eq!(
        text,
        body.split_once("\r\n").unwrap().1.replace("\r\n", "\n")
    );

    // A deferred error has no document offset. Resume at its input index.
    let mut ranges = vec![json!({"file":"missing.h","startLine":1,"endLine":1}); 8];
    ranges[0] = args["ranges"][0].clone();
    let mut errors = json!({"root":root,"ranges":ranges});
    let a = content(&client.tool(json!(4), "read_ranges", errors.clone()));
    assert_eq!(a["hasMore"], true);
    errors["cursor"] = a["nextCursor"].clone();
    let b = content(&client.tool(json!(5), "read_ranges", errors));
    assert_eq!(b["hasMore"], false);
    let parts: Vec<_> = a["parts"]
        .as_array()
        .unwrap()
        .iter()
        .chain(b["parts"].as_array().unwrap())
        .collect();
    assert_eq!(parts.len(), 8);
    for (i, part) in parts.iter().enumerate().skip(1) {
        assert_eq!(part["rangeId"], i + 1);
        assert_eq!(part["error"], "not_in_index");
    }
    client.close();
}
