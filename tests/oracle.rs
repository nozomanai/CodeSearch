//! Compare every retrieved line with an independent byte-by-byte search.
//! Deliberately use the public API and a different matching algorithm.
use codesearch::{Config, SearchFormat, SearchRequest, Service};
use std::{collections::BTreeMap, fs, time::Duration};
use tempfile::tempdir;

type Matches = BTreeMap<(String, usize), (usize, String, Vec<usize>)>;

#[test]
fn pages_preserve_the_round_robin_sequence_in_both_formats() {
    let root = tempdir().unwrap();
    let counts = [32, 1, 7, 3, 1, 15, 3];
    let mut files = Vec::new();
    for (id, count) in counts.iter().enumerate() {
        let path = format!("{id}.cpp");
        let mut text = String::from("#if A\n#elif B\n#else\n#if C\n");
        for i in 1..=*count {
            text.push_str(&format!("  match {i} {}\n", "\\\"汉".repeat(i % 7)));
        }
        text.push_str("#endif\n#endif\n");
        fs::write(root.path().join(&path), &text).unwrap();
        files.push((path, text));
    }
    let svc = Service::start(
        Config::new(vec![root.path().into()], vec![])
            .unwrap()
            .watch(false),
    )
    .unwrap();
    svc.wait_ready(Duration::from_secs(5)).unwrap();
    let request = SearchRequest::any(["汉", "match", "match"]);
    let reference = reference(&files, &request);
    let guards: &[usize] = if cfg!(feature = "cpp-guards") {
        &[1, 2, 3, 4]
    } else {
        &[]
    };
    for quota in [1, 2, 5] {
        // Independent ordering by (round, path, line), ignoring page boundaries.
        let mut expected: Vec<_> = reference.keys().cloned().collect();
        expected.sort_by_key(|(path, line)| ((line - 5) / quota, path.clone(), *line));
        for (limit, context, bytes) in [
            (1, 0, 4096),
            (4, 1, 4096),
            (9, 0, 4096),
            (19, 2, 4096),
            (50, 3, 4096),
            (50, 3, 8192),
            (50, 3, 16384),
        ] {
            for format in [SearchFormat::Matches, SearchFormat::Blocks] {
                let mut q = request.clone();
                q.limit = limit;
                q.max_response_bytes = bytes.try_into().unwrap();
                q.per_file = Some(quota);
                q.context_lines = context;
                q.format = format;
                let mut observed = Vec::new();
                loop {
                    let page = svc.search(q.clone()).unwrap();
                    assert!((1..=limit).contains(&page.returned_matches));
                    assert_eq!(page.has_more, page.next_cursor.is_some());
                    let mut hits = Vec::new();
                    for file in page.files {
                        for m in file.matches {
                            assert_eq!(m.guard_lines, guards);
                            assert_eq!(
                                (m.column, m.text, m.query_ids),
                                reference[&(file.path.clone(), m.line)]
                            );
                            hits.push((hits.len() + 1, file.path.clone(), m.line));
                        }
                        for block in file.blocks {
                            let rows: Vec<_> = block.text.split('\n').collect();
                            for hit in block.hits {
                                let text = rows[hit.line - block.start_line].to_owned();
                                assert_eq!(hit.guard_lines, guards);
                                assert_eq!(
                                    (hit.column, text, hit.query_ids),
                                    reference[&(file.path.clone(), hit.line)]
                                );
                                hits.push((hit.order, file.path.clone(), hit.line));
                            }
                        }
                    }
                    assert_eq!(hits.len(), page.returned_matches);
                    hits.sort_unstable();
                    for (i, (order, path, line)) in hits.into_iter().enumerate() {
                        assert_eq!(order, i + 1);
                        observed.push((path, line));
                    }
                    assert!(observed.len() <= expected.len());
                    let Some(cursor) = page.next_cursor else {
                        break;
                    };
                    assert_ne!(q.cursor.as_ref(), Some(&cursor));
                    q.cursor = Some(cursor);
                }
                assert_eq!(observed, expected, "{q:?}");
            }
        }
    }
}

#[test]
fn ranged_pages_match_the_filtered_full_file_and_clip_context_before_merging() {
    let root = tempdir().unwrap();
    // Split the first literal across a 64 KiB scan window in a single-line range.
    let giant = format!("{}HiT 目标", "猫".repeat(21_845));
    let rows = [
        "#if A",
        &giant,
        "hit",
        "汉 HIT 目标",
        "",
        "hit_x",
        "#elif B",
        "目标",
        "🐈 hit",
        "hit",
        "hit",
        "hit",
        "#endif",
        "hit",
        "last HIT",
    ];
    fs::write(root.path().join("test.cpp"), rows.join("\r\n")).unwrap();
    let svc = Service::start(
        Config::new(vec![root.path().into()], vec![])
            .unwrap()
            .watch(false),
    )
    .unwrap();
    svc.wait_ready(Duration::from_secs(5)).unwrap();
    let mut q = SearchRequest::any(["hit", "目标", "hit"]);
    q.case_sensitive = false;
    q.whole_word = true;
    q.root = Some(svc.roots()[0].name.clone());
    q.file = Some("test.cpp".into());
    q.limit = 50;
    let full = svc.search(q.clone()).unwrap();
    assert!(!full.has_more);
    let hits = &full.files[0].matches;
    assert_eq!(
        hits.iter().map(|h| h.line).collect::<Vec<_>>(),
        [2, 3, 4, 8, 9, 10, 11, 12, 14, 15]
    );
    assert_eq!(hits[0].column, 65_536);
    assert_eq!(hits[0].query_ids, [1, 2, 3]);
    let mut previews = rows;
    for hit in hits {
        previews[hit.line - 1] = &hit.text;
    }

    q.expected_generation = Some(full.generation);
    q.limit = 3;
    q.per_file = Some(2);
    for (start, end) in [(2, 2), (4, 11), (5, 7), (8, usize::MAX)] {
        q.start_line = Some(start);
        q.end_line = Some(end);
        let expected: Vec<_> = hits
            .iter()
            .filter(|h| (start..=end).contains(&h.line))
            .map(|h| (h.line, h.column, h.query_ids.clone(), h.guard_lines.clone()))
            .collect();
        for context in [0, 3] {
            q.context_lines = context;
            let first = |line: usize| line.saturating_sub(context).max(start);
            let last = |line: usize| (line + context).min(end).min(rows.len());
            for format in [SearchFormat::Matches, SearchFormat::Blocks] {
                q.format = format;
                let mut observed = Vec::new();
                loop {
                    let page = svc.search(q.clone()).unwrap();
                    assert_eq!(page.generation, full.generation);
                    let previous = observed.len();
                    for file in page.files {
                        assert_eq!(file.root, full.files[0].root);
                        assert_eq!(file.path, full.files[0].path);
                        for h in file.matches {
                            assert_eq!(format, SearchFormat::Matches);
                            assert_eq!(h.text, previews[h.line - 1]);
                            assert_eq!(h.before, rows[first(h.line) - 1..h.line - 1]);
                            assert_eq!(h.after, rows[h.line..last(h.line)]);
                            observed.push((h.line, h.column, h.query_ids, h.guard_lines));
                        }
                        for pair in file.blocks.windows(2) {
                            assert!(pair[0].end_line + 1 < pair[1].start_line);
                        }
                        for block in file.blocks {
                            assert_eq!(format, SearchFormat::Blocks);
                            let from = first(block.hits.first().unwrap().line);
                            let to = last(block.hits.last().unwrap().line);
                            assert_eq!((block.start_line, block.end_line), (from, to));
                            assert_eq!(block.text, previews[from - 1..to].join("\n"));
                            for h in block.hits {
                                assert_eq!(h.order, observed.len() - previous + 1);
                                observed.push((h.line, h.column, h.query_ids, h.guard_lines));
                            }
                        }
                    }
                    assert_eq!(observed.len() - previous, page.returned_matches);
                    assert!(observed.len() <= expected.len());
                    assert_eq!(page.has_more, observed.len() < expected.len());
                    q.cursor = page.next_cursor;
                    if q.cursor.is_none() {
                        break;
                    }
                    assert!(page.returned_matches > 0);
                }
                assert_eq!(observed, expected, "{q:?}");
            }
        }
    }
}

fn reference(files: &[(String, String)], q: &SearchRequest) -> Matches {
    fn ident(b: &u8) -> bool {
        b.is_ascii_alphanumeric() || *b == b'_'
    }
    let mut expected = Matches::new();
    let terms = if q.queries.is_empty() {
        std::slice::from_ref(&q.query)
    } else {
        &q.queries
    };
    for (name, text) in files {
        for (number, line) in text.lines().enumerate() {
            let data = line.as_bytes();
            let mut first = None;
            let mut ids = Vec::new();
            for (id, term) in terms.iter().enumerate() {
                let term = term.as_bytes();
                let at = data.windows(term.len()).enumerate().find(|(i, bytes)| {
                    let equal = if q.case_sensitive {
                        *bytes == term
                    } else {
                        bytes.eq_ignore_ascii_case(term)
                    };
                    equal
                        && (!q.whole_word
                            || (!data.get(i.wrapping_sub(1)).is_some_and(ident)
                                && !data.get(i + term.len()).is_some_and(ident)))
                });
                if let Some((column, _)) = at {
                    first = Some(column.min(first.unwrap_or(column)));
                    if !q.queries.is_empty() {
                        ids.push(id + 1);
                    }
                }
            }
            if let Some(column) = first {
                expected.insert(
                    (name.clone(), number + 1),
                    (column + 1, line.to_owned(), ids),
                );
            }
        }
    }
    expected
}

#[test]
fn all_pages_agree_with_linear_scan() {
    let dir = tempdir().unwrap();
    let tokens = [
        "abc", "bcd", "ABCd", "", "a", "aBa", "_", "5", "x", "x_", "::", " . ", "(", "//", "猫",
        "É", "AB", "é", "->", ".", "a.a.a", "🙂", " \t",
    ];
    let mut seed = 607u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize
    };
    let mut files = Vec::new();
    for id in 0..18 {
        let path = format!("test{id:03}.cpp");
        let mut text = String::new();
        for _ in 0..12 {
            for _ in 0..next() % 12 {
                text.push_str(tokens[next() % tokens.len()]);
            }
            text.push_str(if next() % 2 == 0 { "\n" } else { "\r\n" });
        }
        text.push_str("a.a.aa.a abc bcd");
        fs::write(dir.path().join(&path), &text).unwrap();
        files.push((path, text));
    }
    let config = Config::new(vec![dir.path().into()], vec![])
        .unwrap()
        .watch(false)
        .jobs(2)
        .unwrap();
    let service = Service::start(config).unwrap();
    service.wait_ready(Duration::from_secs(10)).unwrap();
    let singles = [
        "a",
        "x",
        "AB",
        "É",
        "é",
        "::",
        "->",
        "abc",
        "abcd",
        "a.a",
        "a.a.a",
        "🙂",
        "猫",
        " . ",
        "abc bcd",
        "not_present",
    ]
    .map(SearchRequest::new);
    let batches = [
        SearchRequest::any(["not_present", "abcd", "abc", "a", "AB", "猫", "🙂", "A"]),
        SearchRequest::any(["a.a.a", "a.a", "a.a", " . ", "::", "->"]),
        SearchRequest::any(["É", "é", "bcd", "abc bcd"]),
        SearchRequest::any(["abcd"]),
    ];
    for request in singles.into_iter().chain(batches) {
        for options in 0..4 {
            let mut q = request.clone();
            q.whole_word = options & 1 == 1;
            q.case_sensitive = options & 2 == 2;
            q.per_file = Some(1 + next() % 5);
            q.limit = 1 + next() % 10;
            let expected = reference(&files, &q);
            let mut got = Matches::new();
            loop {
                let page = service.search(q.clone()).unwrap();
                assert!(page.returned_matches <= q.limit);
                assert!(!page.has_more || page.returned_matches != 0);
                for file in page.files {
                    for line in file.matches {
                        let key = (file.path.clone(), line.line);
                        assert_eq!(
                            got.insert(key, (line.column, line.text, line.query_ids)),
                            None,
                            "{q:?}"
                        );
                    }
                }
                let Some(cursor) = page.next_cursor else {
                    break;
                };
                q.cursor = Some(cursor);
            }
            assert_eq!(got, expected, "{q:?}");
        }
    }
}
