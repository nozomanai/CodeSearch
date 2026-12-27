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
    for (id, count) in counts.iter().enumerate() {
        let text = (1..=*count)
            .map(|i| format!("match {i} {}\n", "\\\"汉".repeat(i % 7)))
            .collect::<String>();
        fs::write(root.path().join(format!("{id}.cpp")), text).unwrap();
    }
    let svc = Service::start(
        Config::new(vec![root.path().into()], vec![])
            .unwrap()
            .watch(false),
    )
    .unwrap();
    svc.wait_ready(Duration::from_secs(5)).unwrap();
    for quota in [1, 2, 5] {
        // Independent ordering by (round, path, line), ignoring page boundaries.
        let mut expected = Vec::new();
        for (id, count) in counts.iter().enumerate() {
            for line in 1..=*count {
                expected.push((format!("{id}.cpp"), line));
            }
        }
        expected.sort_by_key(|(path, line)| ((line - 1) / quota, path.clone(), *line));
        for (limit, context) in [(1, 0), (4, 1), (9, 0), (19, 2), (50, 3)] {
            for format in [SearchFormat::Matches, SearchFormat::Blocks] {
                let mut q = SearchRequest::new("match");
                q.limit = limit;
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
                            hits.push((hits.len() + 1, file.path.clone(), m.line));
                        }
                        for block in file.blocks {
                            for hit in block.hits {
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
