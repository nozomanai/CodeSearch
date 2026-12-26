//! Compare every retrieved line with an independent byte-by-byte search.
//! Deliberately use the public API and a different matching algorithm.
use codesearch::{Config, SearchRequest, Service};
use std::{collections::BTreeMap, fs, time::Duration};
use tempfile::tempdir;

type Matches = BTreeMap<(String, usize), (usize, String)>;

fn reference(files: &[(String, String)], q: &SearchRequest) -> Matches {
    fn ident(b: &u8) -> bool {
        b.is_ascii_alphanumeric() || *b == b'_'
    }
    let mut expected = Matches::new();
    let term = q.query.as_bytes();
    for (name, text) in files {
        for (number, line) in text.lines().enumerate() {
            let data = line.as_bytes();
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
                expected.insert((name.clone(), number + 1), (column + 1, line.to_owned()));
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
    for term in [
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
    ] {
        for options in 0..4 {
            let mut q = SearchRequest::new(term);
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
                        assert_eq!(got.insert(key, (line.column, line.text)), None, "{q:?}");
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
