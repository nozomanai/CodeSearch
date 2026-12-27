//! MCP protocol mappings only. No IO, indexing or background work here.
use crate::{Root, SearchError, SearchRequest, search};
use serde_json::{Value, json};

const SEARCH: &str = "search_source";
const READ: &str = "read_source";
const READ_RANGES: &str = "read_ranges";
const INDEX_INFO: &str = "index_info";
const LIST_FILES: &str = "list_indexed_files";
const MODERN: &str = "2026-07-28";
const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS_KEY: &str = "io.modelcontextprotocol/clientCapabilities";

fn server_info() -> Value {
    json!({"name":"codesearch","version":env!("CARGO_PKG_VERSION")})
}

fn versions() -> Vec<&'static str> {
    std::iter::once(MODERN)
        .chain(LEGACY.iter().copied())
        .collect()
}

fn definitions(roots: &[Root]) -> Value {
    // Clients can cache the schema while the panel is offline or idle.
    // Omit the enum until the host can supply actual root names.
    let root_hint = "Use a root alias from tools/list. If the alias is unknown, retry with a value from availableRoots. Absolute paths are not accepted.";
    let mut root = json!({"type":"string","description":root_hint});
    if !roots.is_empty() {
        root["enum"] = json!(roots.iter().map(|r| &r.name).collect::<Vec<_>>());
    }
    let mut search_root = root.clone();
    search_root["description"] = json!(format!(
        "{root_hint} Required for line ranges. Omit to search all roots."
    ));
    let annotations = json!({ "readOnlyHint":true, "destructiveHint":false, "idempotentHint":true, "openWorldHint":false });
    let guard_hint = if cfg!(feature = "cpp-guards") {
        " On C++ hits, guardLines lists possible enclosing directives by line, including earlier branches and lines before startLine. Check them with read_source or read_ranges using expectedGeneration. Verify target build flags, branches inside functions and wrapper macro definitions, which can remove calls or fields. Missing guardLines does not establish unconditional compilation."
    } else {
        ""
    };
    let max_response_bytes = json!({
        "type":"integer", "enum":search::ResponseBudget::OPTIONS,
        "default":search::ResponseBudget::DEFAULT.bytes(),
        "description":"Maximum bytes for the entire response page, including JSON-RPC framing and newline. Keep the same value when paging."
    });
    let search = json!({
        "name": SEARCH,
        "description": format!("Search source lines, including comments and strings. Supply exactly one of query or queries (literal OR). For C++ definitions, search ClassName::FunctionName without the trailing '(' as it may be on the next line. Inspect contextLines or read_source to confirm.{guard_hint} For UE RPCs with wholeWord, include Foo, Foo_Implementation and, for WithValidation, Foo_Validate in queries. Results use 1-based lines and UTF-8 byte columns grouped by root and path. Check coverage for skipped or lossy files. If updating, retry after edits settle. If hasMore, repeat unchanged arguments plus cursor=nextCursor. No regex or semantic resolution."),
        "annotations": annotations,
        "inputSchema": {
            "type":"object", "additionalProperties":false,
            "oneOf":[{"required":["query"]},{"required":["queries"]}],
            "not":{"required":["file","filePattern"]},
            "dependentRequired":{
                "startLine":["root","file","endLine"],
                "endLine":["root","file","startLine"]
            },
            "properties":{
                "query":{"type":"string","minLength":1,"maxLength":search::MAX_QUERY,
                    "description":"Single-line literal, up to 256 UTF-8 bytes. Example: AActor::BeginPlay"},
                "queries":{"type":"array","minItems":1,"maxItems":search::MAX_QUERIES,
                    "items":{"type":"string","minLength":1,"maxLength":search::MAX_QUERY},
                    "description":"OR of single-line literals, up to 256 UTF-8 bytes each. Each matching line counts once. Matches and block hits include queryIds (all matching 1-based input positions) and column (earliest match). Keep input order when paging."},
                "caseSensitive":{"type":"boolean","default":true,
                    "description":"Set false for ASCII case-insensitive matching."},
                "wholeWord":{"type":"boolean","default":false,
                    "description":"Both boundaries must be outside [a-zA-Z0-9_]. Underscore is part of a word."},
                "root":search_root,
                "file":{"type":"string","maxLength":search::MAX_PATH,
                    "description":"Exact root-relative path. Cannot combine with filePattern. Even with zero hits, scopeStatus reports indexed, not_in_index or ambiguous (all matching files searched). A line range makes ambiguity an error."},
                "filePattern":{"type":"string","maxLength":search::MAX_PATH,
                    "description":"Root-relative path glob, e.g. Source/**/*.cpp or *GameFramework/*.h."},
                "startLine":{"type":"integer","minimum":1,
                    "description":"First line to search, inclusive. Supply both startLine and endLine with root and file. The start line must exist."},
                "endLine":{"type":"integer","minimum":1,
                    "description":"Last line to search, inclusive. Must be at least startLine. Clamped to EOF. Context stays within the range."},
                "expectedGeneration":{"type":"integer","minimum":1,
                    "description":"For any search, use a generation from this server to reject a changed snapshot with stale_generation."},
                "limit":{"type":"integer","minimum":1,"maximum":search::MAX_LIMIT,"default":search::DEFAULT_LIMIT,
                    "description":"Maximum matching lines per page. The page may fill earlier due to maxResponseBytes."},
                "maxResponseBytes":max_response_bytes,
                "perFile":{"type":"integer","minimum":1,"maximum":search::MAX_LIMIT,
                    "description":"Hits per file per round. A page can span rounds. Defaults to 2, or limit for a single file."},
                "contextLines":{"type":"integer","minimum":0,"maximum":search::MAX_CONTEXT,"default":0,
                    "description":"Neighbor lines on each side. Long lines may be clipped."},
                "format":{"type":"string","enum":["matches","blocks"],"default":"matches",
                    "description":"blocks merges adjacent or overlapping snippets per file on this page. Each block has startLine, endLine, LF-separated text and hits with line, column and 1-based page order."},
                "cursor":{"type":"string","maxLength":search::cursor::MAX_CURSOR,"description":"Opaque continuation for the same query and index generation."}
            }
        }
    });
    let read = json!({
        "name": READ,
        "description": "Read an inclusive range of 1-based lines from indexed source. Use root, path (as file) and generation (as expectedGeneration) from search_source. Concatenate text verbatim (LF). If hasMore, repeat with cursor=nextCursor. Only oversized lines are split, with zero-based UTF-8 byte offsets [startByte,endByte).",
        "annotations": annotations,
        "inputSchema": {
            "type":"object", "additionalProperties":false, "required":["root","file","startLine","endLine"],
            "properties":{
                "root":root,
                "file":{"type":"string","minLength":1,"maxLength":search::MAX_PATH},
                "startLine":{"type":"integer","minimum":1},
                "endLine":{"type":"integer","minimum":1},
                "expectedGeneration":{"type":"integer","minimum":1},
                "maxResponseBytes":max_response_bytes,
                "cursor":{"type":"string","maxLength":search::cursor::MAX_CURSOR}
            }
        }
    });
    let ranges = json!({
        "name": READ_RANGES,
        "description": "Read 1-8 inclusive line ranges across files in one indexed root and snapshot. Use search_source paths as file and generation as expectedGeneration. Parts follow input order. Concatenate text (LF) by 1-based rangeId until rangeComplete. Partial lines use UTF-8 byte offsets [startByte,endByte). Missing, ambiguous or out-of-range reads report per-part errors. If hasMore, repeat unchanged arguments including the full ordered ranges with cursor=nextCursor.",
        "annotations": annotations,
        "inputSchema": {
            "type":"object", "additionalProperties":false, "required":["root","ranges"],
            "properties":{
                "root":root,
                "ranges":{
                    "type":"array","minItems":1,"maxItems":search::read::ranges::MAX_RANGES,
                    "items":{
                        "type":"object","additionalProperties":false,"required":["file","startLine","endLine"],
                        "properties":{
                            "file":{"type":"string","minLength":1,"maxLength":search::MAX_PATH},
                            "startLine":{"type":"integer","minimum":1},
                            "endLine":{"type":"integer","minimum":1}
                        }
                    }
                },
                "expectedGeneration":{"type":"integer","minimum":1},
                "maxResponseBytes":max_response_bytes,
                "cursor":{"type":"string","maxLength":search::cursor::MAX_CURSOR}
            }
        }
    });
    let info = json!({
        "name": INDEX_INFO,
        "description": "Inspect a root's index status, generation, server version, build commit and effective file rules without scanning disk. Find root aliases in tools/list or in availableRoots when a root is unknown. Generation and global coverage are null until ready. If rulesTruncated, the rule lists are incomplete. Use search_source with file to check a specific path.",
        "annotations": annotations,
        "inputSchema": {
            "type":"object", "additionalProperties":false, "required":["root"],
            "properties":{"root":root}
        }
    });
    let files = json!({
        "name": LIST_FILES,
        "description": "List indexed paths in one root in search order without reading source text. Omit filePattern to list all paths, or use a root-relative glob such as *WorldPartitionSubsystem.cpp (* spans directories). Use limit=1 to check a scope. Pass a returned path as file and generation as expectedGeneration to read_source. If hasMore, repeat unchanged arguments with cursor=nextCursor.",
        "annotations": annotations,
        "inputSchema": {
            "type":"object", "additionalProperties":false, "required":["root"],
            "properties":{
                "root":root,
                "filePattern":{"type":"string","minLength":1,"maxLength":search::MAX_PATH,
                    "description":"Same glob as search_source. Ignores ASCII case and accepts either slash."},
                "limit":{"type":"integer","minimum":1,"maximum":search::MAX_LIMIT,"default":search::DEFAULT_LIMIT,
                    "description":"Maximum paths per page. A 4 KiB response budget also applies."},
                "cursor":{"type":"string","maxLength":search::cursor::MAX_CURSOR}
            }
        }
    });
    Value::Array(vec![search, read, ranges, info, files])
}

pub(super) enum Request {
    Search(Box<SearchRequest>),
    Read(search::read::ReadRequest),
    ReadRanges(search::read::ranges::RangesRequest),
    IndexInfo(search::info::InfoRequest),
    ListFiles(search::files::FilesRequest),
}

pub(super) struct Call {
    pub id: Value,
    pub modern: bool,
    pub request: Request,
}

pub(super) enum Action {
    Ignore,
    Cancel(Value),
    Reply(Value),
    List { id: Value, modern: bool },
    Call(Call),
}

pub(super) fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn result(id: &Value, modern: bool, mut data: Value) -> Value {
    if modern {
        data["resultType"] = json!("complete");
        data["_meta"] = json!({"io.modelcontextprotocol/serverInfo":server_info()});
    }
    json!({"jsonrpc":"2.0","id":id,"result":data})
}

pub(super) fn tool_result(id: &Value, modern: bool, text: String, failed: bool) -> Value {
    result(
        id,
        modern,
        json!({"content":[{"type":"text","text":text}],"isError":failed}),
    )
}

pub(super) fn failure(id: &Value, modern: bool, err: SearchError, roots: &[Root]) -> Value {
    let code = match err {
        SearchError::Building => "indexing",
        SearchError::Timeout => "timeout",
        SearchError::NotIndexed => "not_in_index",
        SearchError::Ambiguous => "ambiguous",
        SearchError::StaleGeneration => "stale_generation",
        SearchError::Cursor => "invalid_cursor",
        SearchError::Invalid(_) | SearchError::UnknownRoot => "invalid_arguments",
        SearchError::Unavailable | SearchError::Inactive => "unavailable",
        SearchError::Cancelled => "cancelled",
        SearchError::TooLarge => "response_too_large",
    };
    let mut body = json!({"error":code,"message":err.to_string()});
    match err {
        SearchError::Building => body["retryAfterMs"] = json!(1000),
        SearchError::UnknownRoot => add_root_aliases(&mut body, id, modern, roots),
        _ => {}
    }
    tool_result(id, modern, body.to_string(), true)
}

fn add_root_aliases(body: &mut Value, id: &Value, modern: bool, roots: &[Root]) {
    // Measure the actual envelope, including the request id, metadata and newline.
    // Errors stay within 4 KiB even when the caller requested a larger page.
    let fitting = |body: &Value| {
        let frame = tool_result(id, modern, body.to_string(), true);
        let mut left = search::ResponseBudget::DEFAULT.bytes() - frame.to_string().len() - 1;
        search::fitting_strings(roots.iter().map(|r| &r.name), &mut left)
    };
    body["availableRoots"] = json!([]);
    body["rootsTruncated"] = json!(false);
    let mut aliases = fitting(body);
    if aliases.len() < roots.len() {
        body["rootsTruncated"] = json!(true);
        body["message"] =
            json!("Unknown root. Refresh tools/list for all configured root aliases.");
        aliases = fitting(body);
    }
    body["availableRoots"] = json!(aliases);
}

fn discovery(id: &Value, modern: bool, mut data: Value) -> Value {
    if modern {
        // The desktop host can switch roots while a client is connected.
        data["ttlMs"] = json!(0);
        data["cacheScope"] = json!("private");
    }
    result(id, modern, data)
}

pub(super) fn tools_list(id: &Value, modern: bool, roots: &[Root]) -> Value {
    discovery(id, modern, json!({"tools":definitions(roots)}))
}

pub(super) fn dispatch(mut input: Value) -> Action {
    let Some(method) = input.get("method").and_then(Value::as_str) else {
        return Action::Reply(error(&Value::Null, -32600, "Invalid request"));
    };
    if input.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Action::Reply(error(&Value::Null, -32600, "Expected JSON-RPC 2.0"));
    }
    let Some(id) = input.get("id").cloned() else {
        return if method == "notifications/cancelled" {
            Action::Cancel(input["params"]["requestId"].clone())
        } else {
            Action::Ignore
        };
    };
    if !(id.is_string() || id.is_i64() || id.is_u64()) || id.to_string().len() > 192 {
        return Action::Reply(error(&Value::Null, -32600, "Invalid or oversized id"));
    }
    let params = &input["params"];
    if !params.is_null() && !params.is_object() {
        return Action::Reply(error(&id, -32602, "Expected object params"));
    }

    let meta = &params["_meta"];
    let modern = method == "server/discover" || meta.get(VERSION_KEY).is_some();
    if modern {
        let Some(version) = meta[VERSION_KEY].as_str() else {
            return Action::Reply(error(&id, -32602, "Missing protocol version"));
        };
        if version != MODERN {
            let mut response = error(&id, -32022, "Unsupported protocol version");
            response["error"]["data"] = json!({"supported":versions(),"requested":version});
            return Action::Reply(response);
        }
        if !meta[CAPS_KEY].is_object() {
            return Action::Reply(error(&id, -32602, "Missing client capabilities"));
        }
    }
    let data = match method {
        "initialize" if !modern => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|version| LEGACY.contains(version))
                .unwrap_or(LEGACY[0]);
            json!({"serverInfo":server_info(),"protocolVersion":version,"capabilities":{"tools":{}}})
        }
        "server/discover" => {
            return Action::Reply(discovery(
                &id,
                modern,
                json!({"supportedVersions":versions(),"capabilities":{"tools":{}}}),
            ));
        }
        "ping" => json!({}),
        "tools/list" => return Action::List { id, modern },
        "tools/call" => {
            let invalid =
                |message| Action::Reply(failure(&id, modern, SearchError::Invalid(message), &[]));
            let args = input["params"]["arguments"].take();
            let parsed = match input["params"]["name"].as_str() {
                Some(SEARCH) => {
                    if !args.is_object()
                        || ["startLine", "endLine", "expectedGeneration"]
                            .into_iter()
                            .any(|key| args.get(key).is_some_and(Value::is_null))
                    {
                        return invalid(
                            "provide a search object and omit unset optional arguments",
                        );
                    }
                    if args.get("query").is_some() && args.get("queries").is_some() {
                        return invalid("provide exactly one of query or queries");
                    }
                    if (args.get("startLine").is_some() || args.get("endLine").is_some())
                        && args.get("filePattern").is_some()
                    {
                        return invalid("cannot combine a line range with filePattern");
                    }
                    serde_json::from_value(args).map(Request::Search)
                }
                Some(READ) => serde_json::from_value(args).map(Request::Read),
                Some(LIST_FILES) => {
                    if !args.is_object()
                        || args.get("filePattern").is_some_and(Value::is_null)
                        || args.get("cursor").is_some_and(Value::is_null)
                    {
                        return invalid("provide a root name and omit unset optional arguments");
                    }
                    serde_json::from_value(args).map(Request::ListFiles)
                }
                Some(INDEX_INFO) => {
                    if !args.is_object() {
                        return invalid("provide an object with a root name");
                    }
                    serde_json::from_value(args).map(Request::IndexInfo)
                }
                Some(READ_RANGES) => {
                    // Serde accepts positional structs and null for Option<T>.
                    // The schema requires named fields and omission of unset options.
                    if args
                        .get("ranges")
                        .and_then(Value::as_array)
                        .is_none_or(|rs| rs.iter().any(|r| !r.is_object()))
                        || args.get("expectedGeneration").is_some_and(Value::is_null)
                        || args.get("cursor").is_some_and(Value::is_null)
                    {
                        return invalid(
                            "provide an array of range objects and omit unset optional arguments",
                        );
                    }
                    serde_json::from_value(args).map(Request::ReadRanges)
                }
                _ => return Action::Reply(error(&id, -32602, "Unknown tool; see tools/list")),
            };
            let request = match parsed {
                Ok(q) => q,
                Err(err) => {
                    let mut text = err.to_string();
                    text.truncate(text.floor_char_boundary(256.min(text.len())));
                    return Action::Reply(tool_result(
                        &id,
                        modern,
                        json!({"error":"invalid_arguments","message":text}).to_string(),
                        true,
                    ));
                }
            };
            return Action::Call(Call {
                id,
                modern,
                request,
            });
        }
        "resources/list" | "resources/templates/list" if !modern => {
            if method == "resources/list" {
                json!({"resources":[]})
            } else {
                json!({"resourceTemplates":[]})
            }
        }
        "prompts/list" if !modern => json!({"prompts":[]}),
        _ => return Action::Reply(error(&id, -32601, "Method not found")),
    };
    Action::Reply(result(&id, modern, data))
}
