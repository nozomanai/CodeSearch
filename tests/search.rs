use codesearch::{
    Config, IgnoreRules, ScopeStatus, SearchError, SearchFormat, SearchRequest, Service,
};
use std::{collections::BTreeSet, fs, path::Path, time::Duration};
use tempfile::{TempDir, tempdir};

fn write(dir: &Path, path: &str, contents: impl AsRef<[u8]>) {
    let dest = dir.join(path);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(dest, contents).unwrap();
}

fn start(config: Config) -> Service {
    let s = Service::start(config.watch(false).jobs(2).unwrap()).unwrap();
    s.wait_ready(Duration::from_secs(10)).unwrap();
    s
}

fn build(entries: &[(&str, &str)]) -> (TempDir, Service) {
    let root = tempdir().unwrap();
    for &(p, s) in entries {
        write(root.path(), p, s);
    }
    let svc = start(Config::new(vec![root.path().into()], vec![]).unwrap());
    (root, svc)
}

#[test]
fn cpp_extension_is_scoped_to_source_and_header_suffixes() {
    let cpp = [
        "cpp", "CPP", "cc", "cxx", "cppm", "ixx", "h", "hh", "hpp", "hxx", "inl", "inc", "ipp",
        "tpp",
    ];
    let other = ["rs", "cs", "as", "ini", "usf", "hlsl", "c", "m", "mm"];
    let dir = tempdir().unwrap();
    for (i, suffix) in cpp.iter().chain(&other).enumerate() {
        write(
            dir.path(),
            &format!("test{i}.{suffix}"),
            "#if A\nneedle\n#endif",
        );
    }
    let svc = start(Config::new(vec![dir.path().into()], vec![]).unwrap());
    let mut q = SearchRequest::new("needle");
    q.limit = 50;
    let mut seen = 0;
    loop {
        let page = svc.search(q.clone()).unwrap();
        for file in page.files {
            let ext = file.path.rsplit_once('.').unwrap().1;
            let hit = &file.matches[0];
            if cfg!(feature = "cpp-guards") && cpp.contains(&ext) {
                assert_eq!(hit.guard_lines, [1], "{ext}");
            } else {
                assert!(
                    serde_json::to_value(hit)
                        .unwrap()
                        .get("guardLines")
                        .is_none(),
                    "{ext}"
                );
            }
            seen += 1;
        }
        q.cursor = page.next_cursor;
        if q.cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, cpp.len() + other.len());
}

#[cfg(feature = "cpp-guards")]
#[test]
fn cpp_guards_track_each_branch_in_merged_blocks_and_matches() {
    let rows = [
        "  # ifdef OUTER",
        " #ifndef INNER",
        "  Tick();",
        "\t#  elif B",
        "Tick();",
        "#elifdef C",
        "Tick();",
        "#elifndef D",
        "Tick();",
        "#elif E",
        "Tick();",
        "#else",
        "Tick(); Other();",
        "#endif",
        "// Tick()",
        "#else",
        "LOG(\"Tick\");",
        "#endif",
        "Tick();",
    ];
    let (_dir, svc) = build(&[("Code.H", &rows.join("\r\n"))]);
    let mut q = SearchRequest::any(["Tick", "Other"]);
    q.context_lines = 1;
    q.per_file = Some(1);
    let expected = [
        (3, vec![1, 2]),
        (5, vec![1, 2, 4]),
        (7, vec![1, 2, 4, 6]),
        (9, vec![1, 2, 4, 6, 8]),
        (11, vec![1, 2, 4, 6, 8, 10]),
        (13, vec![1, 2, 4, 6, 8, 10, 12]),
        (15, vec![1]),
        (17, vec![1, 16]),
        (19, vec![]),
    ];
    let page = svc.search(q.clone()).unwrap();
    let hits = &page.files[0].matches;
    assert_eq!(hits.len(), expected.len());
    assert_eq!(hits[0].column, 3);
    assert_eq!(hits[5].query_ids, [1, 2]);
    q.format = SearchFormat::Blocks;
    let blocks = svc.search(q).unwrap().files.remove(0).blocks;
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].text, rows[1..].join("\n"));
    assert_eq!(blocks[0].hits.len(), expected.len());
    for (i, (line, guards)) in expected.iter().enumerate() {
        let hit = &hits[i];
        let other = &blocks[0].hits[i];
        assert_eq!((hit.line, &hit.guard_lines), (*line, guards));
        assert_eq!((other.line, &other.guard_lines), (*line, guards));
        assert_eq!((other.order, other.column), (i + 1, hit.column));
        assert_eq!(other.query_ids, hit.query_ids);
    }
}

#[cfg(feature = "cpp-guards")]
#[test]
fn cpp_guards_ignore_fake_directives_and_handle_continued_lines() {
    let rows = [
        "#if WITH_EDITOR && \\",
        "  !UE_BUILD_SHIPPING",
        "/*",
        "#endif",
        "*/",
        "auto s = u8R\"tag( )tag is not the end",
        "#endif",
        ")tag\";",
        "#define STRINGIZE(endif) \\",
        "  #endif",
        "// ignored \\",
        "#else",
        "auto t = \"escaped \\\" /* \\",
        " #endif\";",
        "auto c = '\\''; // /*",
        "const int x = 1'000; /*",
        "#if FAKE",
        "*/",
        "#ifx BAD",
        "#endif_extra",
        "#elsewhere",
        "#elif0",
        "#IF BAD",
        "hit",
        "/* leading */ # /* gap */ if defined(UE_SERVER)",
        "hit",
        "#endif",
        "#endif",
        "hit",
        "#else",
        "#endif",
        "hit",
    ];
    for eol in ["\n", "\r\n"] {
        let (_dir, svc) = build(&[("test.cpp", &rows.join(eol))]);
        let page = svc.search(SearchRequest::new("hit")).unwrap();
        let guards: Vec<_> = page.files[0]
            .matches
            .iter()
            .map(|h| h.guard_lines.clone())
            .collect();
        assert_eq!(guards, [vec![1], vec![1, 25], vec![], vec![]]);
    }
}

#[cfg(feature = "cpp-guards")]
#[test]
fn cpp_line_splicing_precedes_directive_and_comment_recognition() {
    let rows = [
        "#i\\",
        "f FLAG",
        "/\\",
        "*",
        "#endif",
        "*\\",
        "/",
        "hit",
        "u8'a'; /*",
        "#endif",
        "*/",
        "hit",
        "#el\\",
        "if OTHER",
        "hit",
        "#en\\",
        "dif",
        "hit",
        "%:ifndef HEADER",
        "hit",
        "%:endif",
        "hit",
    ];
    let (_dir, svc) = build(&[("test.cpp", &rows.join("\r\n"))]);
    // Include intermediate physical lines as hits so a keyword can be split
    // across calls to the extension, even in the same result block.
    let mut q = SearchRequest::any(["hit", "f FLAG", "if OTHER", "dif"]);
    q.limit = 50;
    let page = svc.search(q).unwrap();
    let guards: Vec<_> = page.files[0]
        .matches
        .iter()
        .filter(|h| h.text == "hit")
        .map(|h| h.guard_lines.clone())
        .collect();
    assert_eq!(
        guards,
        [vec![1], vec![1], vec![1, 13], vec![], vec![19], vec![]]
    );
}

#[cfg(feature = "cpp-guards")]
#[test]
fn cpp_guard_positions_come_from_the_snapshot_before_the_hit_line() {
    let middle = "ordinary();\n".repeat(20_000);
    let text =
        format!("#if outer\n{middle}#if closed\n#endif\nhit\n#else // hit\nhit\n#endif\nhit");
    let (dir, svc) = build(&[("distant.cpp", &text)]);
    fs::write(dir.path().join("distant.cpp"), "hit\n").unwrap();
    let mut q = SearchRequest::new("hit");
    q.limit = 1;
    for (line, guards) in [
        (20_004, vec![1]),
        (20_005, vec![1]),
        (20_006, vec![1, 20_005]),
        (20_008, vec![]),
    ] {
        let page = svc.search(q.clone()).unwrap();
        let h = &page.files[0].matches[0];
        assert_eq!((h.line, &h.guard_lines), (line, &guards));
        q.cursor = page.next_cursor;
    }
    assert!(q.cursor.is_none());
}

#[test]
fn verifies_full_string_and_respects_file_boundaries() {
    let (_dir, svc) = build(&[
        ("a.h", "abc bcd cde\nabc\nde\nabc"),
        ("b.cpp", "de \nabcde abcde\nx"),
    ]);
    let p = svc.search(SearchRequest::new("abcde")).unwrap();
    assert_eq!(p.returned_matches, 1);
    assert_eq!(p.files[0].path, "b.cpp");
    assert_eq!(p.files[0].matches[0].line, 2);
    assert!(!p.has_more);
    assert_eq!(
        svc.search(SearchRequest::new("abcdeX"))
            .unwrap()
            .returned_matches,
        0
    );
    assert_eq!(
        svc.search(SearchRequest::new("x"))
            .unwrap()
            .returned_matches,
        1
    );
}

#[test]
fn rpc_queries_union_files_and_keep_ids_across_formats_and_pages() {
    let (_dir, svc) = build(&[
        (
            "Source/A.h",
            "void ServerTryActivateAbility();\n// ServerTryActivateAbility",
        ),
        (
            "Source/B.cpp",
            "void C::ServerTryActivateAbility_Implementation() {}",
        ),
        (
            "Source/C.cpp",
            "bool C::ServerTryActivateAbility_Validate() {}\n中 ServerTryActivateAbility_Validate(); ServerTryActivateAbility();",
        ),
        ("Source/Ignore.cpp", "ServerTryActivateAbility_Other"),
        ("Other.h", "ServerTryActivateAbility"),
    ]);
    let mut q = SearchRequest::any([
        "ServerTryActivateAbility",
        "ServerTryActivateAbility_Implementation",
        "ServerTryActivateAbility_Validate",
    ]);
    q.whole_word = true;
    q.file_pattern = Some("Source/**".into());
    q.per_file = Some(1);
    q.limit = 2;
    for format in [SearchFormat::Matches, SearchFormat::Blocks] {
        q.format = format;
        let mut observed = Vec::new();
        loop {
            let page = svc.search(q.clone()).unwrap();
            assert_eq!(page.scope_status, None);
            let mut hits = Vec::new();
            for file in page.files {
                for h in file.matches {
                    hits.push((
                        hits.len() + 1,
                        file.path.clone(),
                        h.line,
                        h.column,
                        h.query_ids,
                    ));
                }
                for h in file.blocks.into_iter().flat_map(|b| b.hits) {
                    hits.push((h.order, file.path.clone(), h.line, h.column, h.query_ids));
                }
            }
            assert_eq!(hits.len(), page.returned_matches);
            hits.sort_unstable();
            observed.extend(
                hits.into_iter()
                    .map(|(_, path, line, column, ids)| (path, line, column, ids)),
            );
            q.cursor = page.next_cursor;
            if q.cursor.is_none() {
                break;
            }
            let mut changed = q.clone();
            changed.queries.swap(0, 1);
            assert!(matches!(svc.search(changed), Err(SearchError::Cursor)));
        }
        assert_eq!(
            observed,
            [
                ("Source/A.h".into(), 1, 6, vec![1]),
                ("Source/B.cpp".into(), 1, 9, vec![2]),
                ("Source/C.cpp".into(), 1, 9, vec![3]),
                ("Source/A.h".into(), 2, 4, vec![1]),
                ("Source/C.cpp".into(), 2, 5, vec![1, 3]),
            ]
        );
    }
    q.file_pattern = None;
    q.file = Some("Source/B.cpp".into());
    let page = svc.search(q).unwrap();
    assert_eq!(page.scope_status, Some(ScopeStatus::Indexed));
    assert_eq!(page.files[0].blocks[0].hits[0].query_ids, [2]);
}

#[test]
fn identifier_case_and_context_use_original_utf8_byte_columns() {
    let (_dir, svc) = build(&[(
        "Source/角色.cpp",
        "zero\r\nTick1 Tick_ _Tick TickComponent\r\n中: TickXYZ tick() Tick\r\n\r\nx",
    )]);
    let mut req = SearchRequest::new("tick");
    req.case_sensitive = false;
    req.whole_word = true;
    req.context_lines = 2;
    let p = svc.search(req.clone()).unwrap();
    assert_eq!(p.returned_matches, 1);
    let hit = &p.files[0].matches[0];
    assert_eq!((hit.line, hit.column), (3, "中: TickXYZ ".len() + 1));
    assert_eq!(hit.text, "中: TickXYZ tick() Tick");
    assert_eq!(hit.before, ["zero", "Tick1 Tick_ _Tick TickComponent"]);
    assert_eq!(hit.after, ["", "x"]);
    req.case_sensitive = true;
    req.query = "Tick".into();
    let p = svc.search(req).unwrap();
    assert_eq!(
        p.files[0].matches[0].column,
        "中: TickXYZ tick() ".len() + 1
    );
    assert_eq!(
        svc.search(SearchRequest::new("中:"))
            .unwrap()
            .returned_matches,
        1
    );
}

#[test]
fn scope_order_and_discovery_pruning_are_deterministic() {
    let root = tempdir().unwrap();
    let game = root.path().join("Game");
    let engine = root.path().join("Engine");
    for path in [
        "Source/Game.cpp",
        "Plugins/P/Source/F.h",
        "ThirdParty/F.cpp",
        "Content/Skip.cpp",
        "Plugins/P/cOnTeNt/Skip.h",
        "Plugins/P/Source/THIRDPARTY/Skip.h",
        "generated.h",
        "Actor.generated.h",
        "Source/GENERATED.H",
        "Source/Actor.GeNeRaTeD.H",
        "Intermediate/X.generated.h",
        "Binaries/X.cpp",
        "Saved/X.cpp",
        ".git/x.cpp",
        "DerivedDataCache/X.cpp",
        "Source/data.uasset",
        "Foo/Skip.cpp",
    ] {
        write(&game, path, "FindMe");
    }
    write(&engine, "Runtime/F.cpp", "FindMe");
    write(&engine, "Source/ThirdParty/Other.cpp", "FindMe");
    let cfg = Config::new(vec![game], vec![engine])
        .unwrap()
        .exclude(&["Foo/**".into()])
        .unwrap();
    let svc = start(cfg);
    let mut q = SearchRequest::new("FindMe");
    let p = svc.search(q.clone()).unwrap();
    assert_eq!(
        p.files.iter().map(|g| g.path.as_str()).collect::<Vec<_>>(),
        ["Source/Game.cpp", "Plugins/P/Source/F.h", "Runtime/F.cpp"]
    );
    q.root = Some("Game".into());
    q.file_pattern = Some("**\\*.CPP".into());
    assert_eq!(svc.search(q.clone()).unwrap().returned_matches, 1);
    q.file = Some("source\\game.cpp".into());
    assert!(matches!(
        svc.search(q.clone()),
        Err(SearchError::Invalid(_))
    ));
    q.file_pattern = None;
    assert_eq!(svc.search(q.clone()).unwrap().returned_matches, 1);
    q.file = Some("../Engine/Runtime/F.cpp".into());
    assert_eq!(svc.search(q.clone()).unwrap().returned_matches, 0);
    q.root = Some("unknown".into());
    assert!(matches!(svc.search(q), Err(SearchError::UnknownRoot)));
}

#[test]
fn ignore_overrides_are_exact_and_can_restore_default_exclusions() {
    let dir = tempdir().unwrap();
    for path in [
        "Content/Asset.h",
        "Source/ThirdParty/Vendor.h",
        "Actor.generated.h",
        "ContentTools/Asset.h",
        "Source/ThirdPartyExtra/Type.h",
        "HandGenerated.h",
        "Source/Cache/Test.cpp",
        "Plugins/P/Debug.h",
        ".git/Hidden.h",
    ] {
        write(dir.path(), path, "Marker");
    }
    let paths = |cfg| {
        start(cfg)
            .search(SearchRequest::new("Marker"))
            .unwrap()
            .files
            .into_iter()
            .map(|file| file.path)
            .collect::<BTreeSet<_>>()
    };
    let cfg = Config::new(vec![dir.path().into()], vec![]).unwrap();
    let rules = IgnoreRules {
        directories: vec!["cache".into()],
        patterns: vec![r"Plugins\**\Debug.h".into()],
    };
    let expected = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(
        paths(cfg.clone()),
        expected(&[
            "ContentTools/Asset.h",
            "Source/ThirdPartyExtra/Type.h",
            "HandGenerated.h",
            "Source/Cache/Test.cpp",
            "Plugins/P/Debug.h",
        ])
    );
    assert_eq!(
        paths(cfg.ignore_rules(rules).unwrap()),
        expected(&[
            "Content/Asset.h",
            "Source/ThirdParty/Vendor.h",
            "Actor.generated.h",
            "ContentTools/Asset.h",
            "Source/ThirdPartyExtra/Type.h",
            "HandGenerated.h",
        ])
    );
}

#[test]
fn exact_file_scope_survives_paging_and_root_selection() {
    let dir = tempdir().unwrap();
    let game = dir.path().join("Game");
    let engine = dir.path().join("Engine");
    write(&game, "Source/Actor.cpp", "hit\nhit");
    write(&engine, "Source/Actor.cpp", "hit\nhit");
    write(&engine, "Source/Only.h", "hit");
    let svc = start(Config::new(vec![game], vec![engine]).unwrap());
    let mut q = SearchRequest::new("hit");
    q.file = Some("source\\ACTOR.cpp".into());
    q.limit = 1;
    q.format = SearchFormat::Blocks;
    for (root, line) in [("Game", 1), ("Engine", 1), ("Game", 2), ("Engine", 2)] {
        let page = svc.search(q.clone()).unwrap();
        assert_eq!(page.scope_status, Some(ScopeStatus::Ambiguous));
        assert_eq!(page.files[0].root, root);
        assert_eq!(page.files[0].blocks[0].hits[0].line, line);
        q.cursor = page.next_cursor;
    }
    assert!(q.cursor.is_none());
    q.query = "missing".into();
    assert_eq!(
        svc.search(q.clone()).unwrap().scope_status,
        Some(ScopeStatus::Ambiguous)
    );
    q.root = Some("game".into());
    assert_eq!(
        svc.search(q.clone()).unwrap().scope_status,
        Some(ScopeStatus::Indexed)
    );
    q.file = Some("Source/Only.h".into());
    assert_eq!(
        svc.search(q.clone()).unwrap().scope_status,
        Some(ScopeStatus::NotInIndex)
    );
    q.root = None;
    assert_eq!(
        svc.search(q).unwrap().scope_status,
        Some(ScopeStatus::Indexed)
    );
}

#[test]
fn line_ranges_resolve_the_file_and_check_eof_even_without_content_candidates() {
    let (_dir, svc) = build(&[
        ("empty.h", ""),
        ("blank.h", "\n"),
        ("Source/test.h", "one\r\n\r\nlast\r\n"),
    ]);
    let mut q = SearchRequest::new("absent");
    q.root = Some(svc.roots()[0].name.clone());
    q.start_line = Some(1);
    q.end_line = Some(usize::MAX);
    q.file = Some("missing.h".into());
    let page = svc.search(q.clone()).unwrap();
    assert_eq!(page.scope_status, Some(ScopeStatus::NotInIndex));
    assert!(!page.has_more && page.files.is_empty());

    q.file = Some("empty.h".into());
    assert!(matches!(
        svc.search(q.clone()),
        Err(SearchError::Invalid(_))
    ));
    for (path, last) in [("blank.h", 1), ("source\\TEST.h", 3)] {
        q.file = Some(path.into());
        q.start_line = Some(last);
        let page = svc.search(q.clone()).unwrap();
        assert_eq!(page.scope_status, Some(ScopeStatus::Indexed));
        assert_eq!(page.returned_matches, 0);
        q.start_line = Some(last + 1);
        assert!(matches!(
            svc.search(q.clone()),
            Err(SearchError::Invalid(_))
        ));
    }

    q.query = "last".into();
    q.start_line = Some(2);
    q.context_lines = 3;
    let page = svc.search(q).unwrap();
    let hit = &page.files[0].matches[0];
    assert_eq!(hit.line, 3);
    assert_eq!(hit.before, [""]);
    assert!(hit.after.is_empty());
}

#[test]
fn extension_overrides_size_limits_and_boms_are_visible() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a.txt", [0xff, 0xfe, b'A', 0, b'B', 0]);
    write(dir.path(), "bin.txt", [0, 1, 2]);
    write(dir.path(), "large.txt", "AB1234567");
    write(dir.path(), "lossy.txt", [0x80, b'A', b'B']);
    write(dir.path(), "x.cpp", "AB");
    let cfg = Config::new(vec![dir.path().into()], vec![])
        .unwrap()
        .extensions(&[".TXT".into()])
        .unwrap()
        .max_file_bytes(8)
        .unwrap();
    let svc = start(cfg);
    let p = svc.search(SearchRequest::new("AB")).unwrap();
    let coverage = p.coverage.unwrap();
    assert_eq!(
        (coverage.binary, coverage.too_large, coverage.lossy),
        (1, 1, 1)
    );
    assert_eq!(p.returned_matches, 2);
    assert_eq!(p.files[0].matches[0].column, 1);
}

#[test]
fn one_page_can_finish_several_rounds_without_raising_per_file() {
    let (_dir, svc) = build(&[
        ("a.cpp", "rpc"),
        ("b.h", "rpc"),
        ("c.h", "rpc\nrpc"),
        ("d.h", "rpc\nrpc\nrpc\nrpc\nrpc\nrpc\nrpc\nrpc"),
    ]);
    let mut q = SearchRequest::new("rpc");
    q.limit = 50;
    q.file_pattern = Some("*".into());
    let page = svc.search(q).unwrap();
    assert_eq!(page.returned_matches, 12);
    assert!(!page.has_more && page.next_cursor.is_none());
    assert_eq!(
        page.files
            .iter()
            .map(|f| f.matches.len())
            .collect::<Vec<_>>(),
        [1, 1, 2, 8]
    );
}

#[test]
fn merged_windows_keep_empty_lines_crlf_and_centered_hits_across_rounds() {
    let long = format!("{}hit", "猫".repeat(180));
    let body = format!("hit\r\n\r\n{long}\r\nhit\r\n4\r\n5\r\nhit\r\n7\r\n8\r\n9\r\nhit");
    let (_dir, svc) = build(&[("test.cpp", &body)]);
    let mut q = SearchRequest::new("hit");
    q.format = SearchFormat::Blocks;
    q.per_file = Some(1);
    q.context_lines = 1;
    let page = svc.search(q).unwrap();
    assert_eq!(page.returned_matches, 5);
    assert!(!page.has_more);
    let file = &page.files[0];
    assert!(file.matches.is_empty());
    assert_eq!(file.blocks.len(), 2);
    let first = &file.blocks[0];
    // The fourth window [6,8] is adjacent to [1,5].
    assert_eq!((first.start_line, first.end_line), (1, 8));
    let lines: Vec<_> = first.text.split('\n').collect();
    assert_eq!(lines.len(), 8);
    assert_eq!(&lines[..2], &["hit", ""]);
    assert!(lines[2].starts_with('…') && lines[2].ends_with("hit"));
    assert_eq!(&lines[3..], &["hit", "4", "5", "hit", "7"]);
    assert_eq!(first.hits[1].column, 541);
    let second = &file.blocks[1];
    assert_eq!((second.start_line, second.end_line), (10, 11));
    assert_eq!(second.text, "9\nhit");
    assert_eq!(second.hits[0].order, 5);
}

#[test]
fn blocks_are_distinct_for_same_relative_path_in_two_roots() {
    let dir = tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    write(&a, "same.h", "a1 hit\na2 hit");
    write(&b, "same.h", "b1 hit\nb2 hit");
    let svc = start(Config::new(vec![a, b], vec![]).unwrap());
    let mut q = SearchRequest::new("hit");
    q.per_file = Some(1);
    q.format = SearchFormat::Blocks;
    let page = svc.search(q).unwrap();
    assert_eq!(page.files.len(), 2);
    for (i, file) in page.files.iter().enumerate() {
        let root = &file.root;
        assert_eq!(file.blocks.len(), 1);
        let block = &file.blocks[0];
        assert_eq!(block.text, format!("{root}1 hit\n{root}2 hit"));
        assert_eq!(block.hits[0].order, i + 1);
        assert_eq!(block.hits[1].order, i + 3);
    }
}

#[test]
fn result_pages_are_lossless_under_limits_context_and_escaping() {
    let dir = tempdir().unwrap();
    let mut expected = BTreeSet::new();
    for id in 0..13 {
        let name = format!("d/试验_{id}.cpp");
        let mut body = String::new();
        for ln in 1..=id + 1 {
            let pad = "\t\"\\汉字".repeat(30 + ln);
            body.push_str(&format!("{pad}LongMatch{pad}\r\n"));
            expected.insert((name.clone(), ln));
        }
        write(dir.path(), &name, body);
    }
    let svc = start(Config::new(vec![dir.path().into()], vec![]).unwrap());
    for (limit, per_file, context, bytes) in [
        (1, 1, 0, 4096),
        (4, 3, 0, 4096),
        (12, 2, 2, 4096),
        (50, 50, 3, 4096),
        (50, 50, 3, 8192),
        (50, 50, 3, 16384),
    ] {
        let mut q = SearchRequest::new("LongMatch");
        q.limit = limit;
        q.max_response_bytes = bytes.try_into().unwrap();
        q.per_file = Some(per_file);
        q.context_lines = context;
        let mut observed = BTreeSet::new();
        loop {
            let page = svc.search(q.clone()).unwrap();
            assert!(page.returned_matches > 0 && page.returned_matches <= limit);
            let encoded = serde_json::to_vec(&serde_json::to_string(&page).unwrap()).unwrap();
            assert!(encoded.len() <= bytes - 596);
            for file in &page.files {
                assert!(file.blocks.is_empty());
                for line in &file.matches {
                    assert!(line.text.contains("LongMatch"));
                    assert!(observed.insert((file.path.clone(), line.line)));
                }
            }
            assert_eq!(page.has_more, page.next_cursor.is_some());
            let Some(token) = page.next_cursor else { break };
            q.cursor = Some(token);
        }
        assert_eq!(observed, expected);
    }
}

#[test]
fn exact_limit_does_not_claim_more_and_cursor_cannot_change_scope() {
    let (_dir, svc) = build(&[("one.cpp", "abc\nabc\n"), ("two.cpp", "abc")]);
    let mut q = SearchRequest::new("abc");
    q.limit = 3;
    assert!(!svc.search(q.clone()).unwrap().has_more);
    q.limit = 2;
    q.cursor = svc.search(q.clone()).unwrap().next_cursor;
    let mut other = q.clone();
    other.query = "bc".into();
    assert!(matches!(svc.search(other), Err(SearchError::Cursor)));
    assert_eq!(svc.search(q.clone()).unwrap().returned_matches, 1);
    q.cursor = Some("0.0.ff.0.0.0".into());
    assert!(matches!(svc.search(q), Err(SearchError::Cursor)));
}

#[test]
fn invalid_requests_are_errors_not_empty_results() {
    let (_dir, svc) = build(&[]);
    for bad in ["", " \t", "a\nb", "a\rb", "\0"] {
        assert!(matches!(
            svc.search(SearchRequest::new(bad)),
            Err(SearchError::Invalid(_))
        ));
    }
    assert!(svc.search(SearchRequest::new("a".repeat(257))).is_err());
    let mut q = SearchRequest::new("ok");
    assert_eq!(svc.search(q.clone()).unwrap().returned_matches, 0);
    q.limit = 51;
    assert!(svc.search(q.clone()).is_err());
    q.limit = 0;
    assert!(svc.search(q.clone()).is_err());
    q.limit = 10;
    q.file_pattern = Some("[".into());
    assert!(svc.search(q).is_err());
}

#[test]
fn snapshot_does_not_open_files_during_search() {
    let (dir, svc) = build(&[("file.hpp", "rare_marker")]);
    fs::remove_file(dir.path().join("file.hpp")).unwrap();
    assert_eq!(
        svc.search(SearchRequest::new("rare_marker"))
            .unwrap()
            .returned_matches,
        1
    );
}

#[test]
fn overlapping_roots_are_rejected() {
    let root = tempdir().unwrap();
    let sub = root.path().join("sub");
    fs::create_dir(&sub).unwrap();
    assert!(Config::new(vec![root.path().into()], vec![sub]).is_err());
}

#[test]
fn paging_preserves_priority_across_roots_and_duplicate_directory_names() {
    let dir = tempdir().unwrap();
    let game = dir.path().join("a/Sources");
    let engine = dir.path().join("b/Sources");
    for folder in [&game, &engine] {
        write(folder, "same.cpp", "Find\nFind\nFind");
        write(folder, "ThirdParty/same.cpp", "Find");
    }
    write(&game, "Plugins/extra.cpp", "Find");
    let mut rules = IgnoreRules::default();
    rules.directories.retain(|name| name != "ThirdParty");
    let svc = start(
        Config::new(vec![game], vec![engine])
            .unwrap()
            .ignore_rules(rules)
            .unwrap(),
    );
    assert_eq!(svc.roots()[1].name, "Sources-2");
    let stats = svc.wait_ready(Duration::ZERO).unwrap();
    assert_eq!(stats.segments, 5);
    let mut q = SearchRequest::new("Find");
    q.limit = 3;
    let mut observed = Vec::new();
    loop {
        let page = svc.search(q.clone()).unwrap();
        for file in page.files {
            for line in file.matches {
                observed.push(format!("{}:{}:{}", file.root, file.path, line.line));
            }
        }
        let Some(cursor) = page.next_cursor else {
            break;
        };
        q.cursor = Some(cursor);
    }
    assert_eq!(
        observed,
        [
            "Sources:same.cpp:1",
            "Sources:same.cpp:2",
            "Sources:Plugins/extra.cpp:1",
            "Sources-2:same.cpp:1",
            "Sources-2:same.cpp:2",
            "Sources:ThirdParty/same.cpp:1",
            "Sources-2:ThirdParty/same.cpp:1",
            "Sources:same.cpp:3",
            "Sources-2:same.cpp:3",
        ]
    );
    let mut q = SearchRequest::new("Find");
    q.root = Some("sources-2".into());
    q.file = Some("same.cpp".into());
    let page = svc.search(q).unwrap();
    assert_eq!(page.returned_matches, 3);
    assert_eq!(page.files.len(), 1);
    assert_eq!(page.files[0].root, "Sources-2");
}

#[cfg(unix)]
#[test]
fn source_tree_links_do_not_escape_the_root() {
    let root = tempdir().unwrap();
    let sibling = tempdir().unwrap();
    write(sibling.path(), "other.cpp", "KeepOut");
    std::os::unix::fs::symlink(sibling.path(), root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(
        sibling.path().join("other.cpp"),
        root.path().join("link.cpp"),
    )
    .unwrap();
    let svc = start(Config::new(vec![root.path().into()], vec![]).unwrap());
    assert_eq!(svc.wait_ready(Duration::ZERO).unwrap().files, 0);
}
