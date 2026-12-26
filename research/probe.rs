//! In-process comparison, not a server. All stores are transient. No source is printed.
use lz4_flex::{compress, decompress};
use memchr::{memchr, memchr_iter, memmem::Finder, memrchr};
use rayon::prelude::*;
use std::{fs, hint::black_box, io, time::Instant};

type Files = Vec<Vec<u8>>;
const K: usize = 20;
const RARE: &str = "AActor::BeginPlay(";
const MISS: &str = "AActor::BeginPlay__NoSuchMethod9182(";
const QUERIES: &[(&str, bool)] = &[
    (RARE, false),
    (MISS, false),
    (RARE, true),
    ("AActor::BeginPlayNow(", false),
    ("AActor::", false),
    ("BeginPlay", false),
    ("BeginPlay(", false),
    ("eginPla", false),
    ("UObject", false),
    ("Tick", false),
    ("UE_LOG(", false),
    ("GetWorld()->", false),
    ("::", false),
    ("AI", false),
    ("~@", false),
    ("初始化", false),
    ("混合", false),
    ("ULyraAbilitySystemComponent::", false),
    ("ALyraCharacter::BeginPlay(", false),
];

// A lookup slot holds a 1-based posting-list number. Fold ASCII only, including
// during query planning. Full verification still reads the original bytes.
struct Index {
    slots: Vec<u32>,
    lists: Vec<Vec<u32>>,
}
fn key(b: &[u8]) -> usize {
    usize::from(b[0].to_ascii_lowercase()) << 16
        | usize::from(b[1].to_ascii_lowercase()) << 8
        | usize::from(b[2].to_ascii_lowercase())
}
impl Index {
    fn build(files: &Files) -> Self {
        let mut slots = vec![0; 1 << 24];
        let mut lists: Vec<Vec<u32>> = vec![vec![]];
        for (id, bytes) in files.iter().enumerate() {
            let id = u32::try_from(id).unwrap();
            for tri in bytes.windows(3) {
                let slot = &mut slots[key(tri)];
                if *slot == 0 {
                    *slot = lists.len() as u32;
                    lists.push(Vec::new());
                }
                let list = &mut lists[*slot as usize];
                if list.last() != Some(&id) {
                    list.push(id);
                }
            }
        }
        Self { slots, lists }
    }
    fn plan(&self, needle: &[u8]) -> Vec<&[u32]> {
        let mut lists: Vec<_> = needle
            .windows(3)
            .map(|t| self.lists[self.slots[key(t)] as usize].as_slice())
            .collect();
        lists.sort_unstable_by_key(|s| s.len());
        lists
    }
    fn candidates(&self, needle: &[u8], count: usize) -> impl Iterator<Item = usize> + '_ {
        let lists = self.plan(needle);
        let n = lists.first().map_or(count, |s| s.len());
        (0..n).filter_map(move |i| {
            let Some((first, rest)) = lists.split_first() else {
                return Some(i);
            };
            let id = first[i];
            rest.iter()
                .all(|list| list.binary_search(&id).is_ok())
                .then_some(id as usize)
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Hit {
    id: usize,
    line: usize,
    byte_col: usize,
    text: Vec<u8>,
}
type Hits = Vec<Hit>;

// One result per LF-delimited line, first occurrence on that line. No hit can
// span files. For queries without CR or LF, this also handles CRLF input.
fn verify(data: &[u8], id: usize, find: &Finder, icase: bool, hits: &mut Hits, limit: usize) {
    let folded;
    let buf = if icase {
        folded = data.to_ascii_lowercase();
        folded.as_slice()
    } else {
        data
    };
    let (mut pos, mut line) = (0, 1);
    while let Some(rel) = find.find(&buf[pos..]) {
        let at = pos + rel;
        line += memchr_iter(b'\n', &data[pos..at]).count();
        let start = memrchr(b'\n', &data[pos..at]).map_or(pos, |i| pos + i + 1);
        let end = memchr(b'\n', &data[at..]).map_or(data.len(), |i| at + i);
        let text = &data[start..end];
        hits.push(Hit {
            id,
            line,
            byte_col: at - start + 1,
            text: text.strip_suffix(b"\r").unwrap_or(text).to_vec(),
        });
        if hits.len() == limit || end == data.len() {
            break;
        }
        pos = end + 1;
        line += 1;
    }
}

// Full enumeration on eight threads for the unindexed memory baseline.
fn parallel(files: &Files, q: &str, icase: bool) -> Hits {
    let pattern = if icase {
        q.to_ascii_lowercase()
    } else {
        q.to_string()
    };
    let find = Finder::new(&pattern);
    let parts: Vec<Hits> = files
        .par_chunks(512)
        .enumerate()
        .map(|(p, chunk)| {
            let mut hits = Hits::new();
            for (offset, data) in chunk.iter().enumerate() {
                verify(data, p * 512 + offset, &find, icase, &mut hits, usize::MAX);
            }
            hits
        })
        .collect();
    parts.into_iter().flatten().collect()
}

enum Store<'a> {
    Ram,
    Disk(&'a [String]),
    Lz4(&'a Files),
}
fn search(
    files: &Files,
    idx: Option<&Index>,
    store: Store,
    q: &str,
    icase: bool,
    limit: usize,
) -> (Hits, usize) {
    assert!(!q.is_empty() && !q.contains(['\n', '\r']));
    let pattern = if icase {
        q.to_ascii_lowercase()
    } else {
        q.to_string()
    };
    let find = Finder::new(&pattern);
    let mut hits = Hits::new();
    let mut scanned = 0;
    let mut check = |id: usize| {
        let tmp;
        let data = match store {
            Store::Ram => &files[id],
            Store::Disk(paths) => {
                tmp = fs::read(&paths[id]).unwrap();
                &tmp
            }
            Store::Lz4(packed) => {
                tmp = decompress(&packed[id], files[id].len()).unwrap();
                &tmp
            }
        };
        verify(data, id, &find, icase, &mut hits, limit);
        scanned += 1;
        hits.len() == limit
    };
    if let Some(index) = idx {
        index.candidates(q.as_bytes(), files.len()).any(check);
    } else {
        (0..files.len()).any(&mut check);
    }
    (hits, scanned)
}

fn measure<T: PartialEq>(n: usize, mut f: impl FnMut() -> T, expected: &T) -> f64 {
    assert!(f() == *expected);
    let mut times: Vec<_> = (0..n)
        .map(|_| {
            let start = Instant::now();
            let result = black_box(f());
            let us = start.elapsed().as_secs_f64() * 1e6;
            assert!(result == *expected);
            us
        })
        .collect();
    times.sort_unstable_by(f64::total_cmp);
    times[n / 2]
}

// Sample literal strings from real .cpp text, without classifying calls vs definitions.
// Keep sampled text local to the process. Select one unique pair per file.
fn sample(paths: &[String], files: &Files, idx: &Index, packed: &Files) {
    let mut strings = vec![];
    let ident = |x: u8| x.is_ascii_alphanumeric() || x == b'_';
    let mut ids: Vec<_> = (0..files.len())
        .filter(|&i| paths[i].ends_with(".cpp"))
        .collect();
    let mut state = 7183u64;
    for i in (1..ids.len()).rev() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ids.swap(i, (state >> 32) as usize % (i + 1));
    }
    for id in ids {
        let b = &files[id];
        for k in memmem_indices(b) {
            let start = b[..k].iter().rposition(|&x| !ident(x)).map_or(0, |i| i + 1);
            let end = k + 2 + b[k + 2..].iter().take_while(|&&x| ident(x)).count();
            if k - start < 3 || end - k < 10 || b.get(end) != Some(&b'(') {
                continue;
            }
            let pair = (
                std::str::from_utf8(&b[start..=end]).unwrap().to_string(),
                std::str::from_utf8(&b[k + 3..k + 9]).unwrap().to_string(),
            );
            if !strings
                .iter()
                .any(|p: &(String, String)| p.0 == pair.0 || p.1 == pair.1)
            {
                strings.push(pair);
                break;
            }
        }
        if strings.len() == 100 {
            break;
        }
    }
    assert_eq!(strings.len(), 100);
    println!("kind,id,bytes,returned_up_to_21,checked_to_21,index_ram_us,index_lz4_us,index_disk_us,ram_scan_us");
    for (id, (long, short)) in strings.iter().enumerate() {
        // Swap method and qualifier between adjacent samples to simulate guesses.
        let guess = format!(
            "{}::{}",
            long.split_once("::").unwrap().0,
            strings[(id + 1) % strings.len()]
                .0
                .split_once("::")
                .unwrap()
                .1
        );
        for (group, (kind, q)) in [("qualified", long), ("partial", short), ("guess", &guess)]
            .iter()
            .enumerate()
        {
            let mut times = [0.0; 4];
            let mut first = None;
            let mut checked = 0;
            for j in 0..4 {
                let which = (j + group + id) % 4;
                let store = match which {
                    1 => Store::Lz4(packed),
                    2 => Store::Disk(paths),
                    _ => Store::Ram,
                };
                let start = Instant::now();
                let (hits, read) =
                    search(files, (which != 3).then_some(idx), store, q, false, K + 1);
                times[which] = start.elapsed().as_secs_f64() * 1e6;
                if which == 0 {
                    checked = read
                }
                if let Some(ref expected) = first {
                    assert!(expected == &hits)
                } else {
                    first = Some(hits)
                }
            }
            let lines = first.unwrap().len();
            println!(
                "{kind},{id},{},{lines},{checked},{:.2},{:.2},{:.2},{:.2}",
                q.len(),
                times[0],
                times[1],
                times[2],
                times[3]
            );
        }
    }
}

fn memmem_indices(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memmem::find_iter(data, b"::")
}

fn main() {
    rayon::ThreadPoolBuilder::new()
        .num_threads(8)
        .build_global()
        .unwrap();
    let paths: Vec<String> = io::stdin().lines().map(Result::unwrap).collect();
    assert!(!paths.is_empty());
    let start = Instant::now();
    let files: Files = paths.par_iter().map(|p| fs::read(p).unwrap()).collect();
    let size: usize = files.iter().map(Vec::len).sum();
    eprintln!(
        "files={} bytes={} read_ms={:.2}",
        paths.len(),
        size,
        start.elapsed().as_secs_f64() * 1e3
    );
    eprintln!(
        "invalid_utf8_files={} nul_files={} third_party_files={}",
        files
            .par_iter()
            .filter(|f| std::str::from_utf8(f).is_err())
            .count(),
        files.par_iter().filter(|f| f.contains(&0)).count(),
        paths
            .iter()
            .filter(|p| p.replace('\\', "/").contains("/ThirdParty/"))
            .count()
    );
    let start = Instant::now();
    let index = Index::build(&files);
    let build_ms = start.elapsed().as_secs_f64() * 1e3;
    let pairs: usize = index.lists.iter().map(Vec::len).sum();
    let alloc = index.slots.capacity() * 4
        + index.lists.capacity() * size_of::<Vec<u32>>()
        + index.lists.iter().map(|v| v.capacity() * 4).sum::<usize>();
    eprintln!(
        "build_ms={build_ms:.2} keys={} pairs={pairs} reserved_index_bytes={alloc}",
        index.lists.len() - 1
    );
    let start = Instant::now();
    let packed: Files = files.par_iter().map(|data| compress(data)).collect();
    eprintln!(
        "compress_ms={:.2} compressed_bytes={}",
        start.elapsed().as_secs_f64() * 1e3,
        packed.iter().map(Vec::len).sum::<usize>()
    );

    if std::env::args().any(|a| a == "--sample") {
        return sample(&paths, &files, &index, &packed);
    }
    println!("query,ascii_icase,first_posting,candidates,candidate_bytes,hit_files,hit_lines,checked_to_21,ram_scan_us,index_ram_us,index_lz4_us,index_disk_us,ram_8_full_us");
    for &(q, icase) in QUERIES {
        let c: Vec<_> = index.candidates(q.as_bytes(), files.len()).collect();
        let first = index
            .plan(q.as_bytes())
            .first()
            .map_or(files.len(), |l| l.len());
        let bytes: usize = c.iter().map(|&id| files[id].len()).sum();
        let mut all = search(&files, None, Store::Ram, q, icase, usize::MAX).0;
        let lines = all.len();
        let hit_files = all.chunk_by(|a, b| a.id == b.id).count();
        // Check the complete result, including file id, line, byte column and text.
        assert!(search(&files, Some(&index), Store::Ram, q, icase, usize::MAX).0 == all);
        let full = if lines <= 10000 && !icase {
            format!("{:.1}", measure(9, || parallel(&files, q, icase), &all))
        } else {
            String::new()
        };
        all.truncate(K + 1); // one extra result to detect truncation
        let (_, checked) = search(&files, Some(&index), Store::Ram, q, icase, K + 1);
        let scan = measure(
            5,
            || search(&files, None, Store::Ram, q, icase, K + 1).0,
            &all,
        );
        let ram = measure(
            31,
            || search(&files, Some(&index), Store::Ram, q, icase, K + 1).0,
            &all,
        );
        let lz4 = measure(
            31,
            || search(&files, Some(&index), Store::Lz4(&packed), q, icase, K + 1).0,
            &all,
        );
        let disk = measure(
            9,
            || search(&files, Some(&index), Store::Disk(&paths), q, icase, K + 1).0,
            &all,
        );
        println!("{q},{icase},{first},{},{bytes},{hit_files},{lines},{checked},{scan:.2},{ram:.2},{lz4:.2},{disk:.2},{full}",c.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_lines_and_boundaries() {
        let files = vec![
            b"abc---bcd\nabCD\r\n abcd abcd\r\nxyz".to_vec(),
            "xyz\n中文 abcd".as_bytes().to_vec(),
            b"\xffabcd\nab\ncd\n".to_vec(),
        ];
        let idx = Index::build(&files);
        let query = |q, icase, limit| search(&files, Some(&idx), Store::Ram, q, icase, limit).0;
        let coords = |h: Hits| {
            h.iter()
                .map(|x| (x.id, x.line, x.byte_col))
                .collect::<Vec<_>>()
        };
        let hits = query("abcd", false, 20);
        assert_eq!(hits[0].text, b" abcd abcd");
        assert_eq!(coords(hits), [(0, 3, 2), (1, 2, 8), (2, 1, 2)]);
        assert_eq!(coords(query("abcd", true, 1)), [(0, 2, 1)]);
        assert_eq!(coords(query("中文", false, 20)), [(1, 2, 1)]);
        assert_eq!(coords(query("xy", false, 20)), [(0, 4, 1), (1, 1, 1)]);
        assert!(query("xyzxyz", false, 20).is_empty());
        assert!(query("abcdbcd", false, 20).is_empty());
    }
}
