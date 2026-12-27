//! Immutable search snapshots, shared between independent requests.
//! Segments keep stable path boundaries so inserting a file in the first
//! directory never shifts every posting in the remaining directories.
use crate::service::Progress;
use crate::source::{Coverage, Document};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::Serialize;
use std::sync::Arc;

const TARGET_BYTES: usize = 16 << 20;
const MAX_FILES: usize = 2048;
const _: () = assert!(MAX_FILES <= u16::MAX as usize);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStats {
    pub generation: u64,
    pub files: usize,
    pub source_bytes: usize,
    pub segments: usize,
    pub posting_count: usize,
    pub posting_bytes: usize,
    pub coverage: Coverage,
    pub watching: bool,
}

/// Payload sizes, excluding dictionary buckets, paths and allocator overhead.
/// Index segments never span more than one root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootStats {
    pub files: usize,
    pub source_bytes: usize,
    pub posting_bytes: usize,
    pub short_term_bytes: usize,
}

impl RootStats {
    pub fn payload_bytes(&self) -> usize {
        self.source_bytes + self.posting_bytes + self.short_term_bytes
    }
}

pub(crate) struct Snapshot {
    pub segments: Vec<Arc<Segment>>,
    pub stats: IndexStats,
}

pub(crate) struct Segment {
    pub docs: Vec<Arc<Document>>,
    // Document IDs ordered by ASCII-folded path, with ties in search order.
    path_order: Box<[u16]>,
    postings: FxHashMap<u32, Vec<u16>>,
    short: ShortTerms,
    source_bytes: usize,
    posting_count: usize,
}

/// ASCII case folding only broadens the candidate set. The exact verifier
/// always enforces the requested case and identifier boundaries.
#[inline]
fn trigram(b: &[u8]) -> u32 {
    (u32::from(b[0].to_ascii_lowercase()) << 16)
        | (u32::from(b[1].to_ascii_lowercase()) << 8)
        | u32::from(b[2].to_ascii_lowercase())
}

pub(crate) enum Filter {
    Byte(usize),
    Pair(usize),
    Grams(Vec<u32>),
}

impl Filter {
    pub fn new(query: &str) -> Self {
        match query.as_bytes() {
            [a] => Self::Byte(usize::from(a.to_ascii_lowercase())),
            [a, b] => Self::Pair(usize::from(u16::from_be_bytes([
                a.to_ascii_lowercase(),
                b.to_ascii_lowercase(),
            ]))),
            bytes => {
                let mut grams: Vec<_> = bytes.windows(3).map(trigram).collect();
                grams.sort_unstable();
                grams.dedup();
                Self::Grams(grams)
            }
        }
    }
}

/// Presence only, no position lists. For files >= 3 bytes, every adjacent
/// pair occurs in the prefix or suffix of at least one trigram. Deriving
/// these flags from dictionary keys avoids scanning the whole corpus again.
struct ShortTerms {
    bytes: [bool; 256],
    pairs: Box<[bool]>,
}

impl ShortTerms {
    fn build(docs: &[Arc<Document>], grams: impl Iterator<Item = u32>) -> Self {
        let mut bytes = [false; 256];
        let mut pairs = vec![false; 1 << 16].into_boxed_slice();
        for gram in grams {
            let [_, a, b, c] = gram.to_be_bytes();
            bytes[a as usize] = true;
            bytes[b as usize] = true;
            bytes[c as usize] = true;
            pairs[(gram >> 8) as usize] = true;
            pairs[(gram & 0xffff) as usize] = true;
        }
        for doc in docs.iter().filter(|d| d.text.len() < 3) {
            for b in doc.text.bytes() {
                bytes[b.to_ascii_lowercase() as usize] = true;
            }
            if let Filter::Pair(pair) = Filter::new(&doc.text) {
                pairs[pair] = true;
            }
        }
        Self { bytes, pairs }
    }
}

impl Segment {
    fn build(docs: &[Arc<Document>], previous: Option<&Self>) -> Self {
        debug_assert!(!docs.is_empty());
        debug_assert!(docs.iter().all(|d| d.key.group() == docs[0].key.group()));
        debug_assert!(docs.len() <= MAX_FILES);
        let mut postings: FxHashMap<u32, Vec<u16>> = FxHashMap::default();
        let mut source_bytes = 0;
        // File IDs are local to a segment and may shift on insert/delete.
        // Matching Arc identity proves the document has not changed.
        let mut remap = previous.map_or_else(Vec::new, |s| vec![u16::MAX; s.docs.len()]);
        let mut reused = false;
        for (id, doc) in docs.iter().enumerate() {
            let id = id as u16;
            source_bytes += doc.text.len();
            if let Some(old) = previous
                && let Ok(i) = old.docs.binary_search_by(|d| d.key.cmp(&doc.key))
                && Arc::ptr_eq(&old.docs[i], doc)
            {
                remap[i] = id;
                reused = true;
                continue;
            }
            for tri in doc.text.as_bytes().windows(3) {
                let files = postings.entry(trigram(tri)).or_default();
                if files.last() != Some(&id) {
                    files.push(id);
                }
            }
        }
        if let Some(old) = previous.filter(|_| reused) {
            for (&gram, ids) in &old.postings {
                let mut kept = ids
                    .iter()
                    .map(|&id| remap[id as usize])
                    .filter(|&id| id != u16::MAX)
                    .peekable();
                if kept.peek().is_none() {
                    continue;
                }
                // Both streams are sorted and disjoint. Merge them without
                // re-sorting long lists of common trigrams on every save.
                let list = postings.entry(gram).or_default();
                let added = std::mem::take(list);
                list.reserve_exact(ids.len() + added.len());
                for id in added {
                    while let Some(next) = kept.next_if(|&next| next < id) {
                        list.push(next);
                    }
                    list.push(id);
                }
                list.extend(kept);
            }
        }
        let mut posting_count = 0;
        for list in postings.values_mut() {
            list.shrink_to_fit();
            posting_count += list.len();
        }
        let short = ShortTerms::build(docs, postings.keys().copied());
        let mut path_order: Vec<_> = (0..docs.len() as u16).collect();
        path_order.sort_by_cached_key(|&id| docs[usize::from(id)].key.path.to_ascii_lowercase());
        Self {
            docs: docs.to_vec(),
            path_order: path_order.into_boxed_slice(),
            postings,
            short,
            source_bytes,
            posting_count,
        }
    }

    pub fn root(&self) -> usize {
        self.docs[0].key.root
    }

    /// The caller folds the request once for all segments. Only IDs, not a
    /// second copy of every path, are retained in the snapshot.
    pub fn path_ids(&self, folded: &str) -> &[u16] {
        let path = |id: u16| &self.docs[usize::from(id)].key.path;
        let start = self.path_order.partition_point(|&id| {
            path(id)
                .bytes()
                .map(|b| b.to_ascii_lowercase())
                .lt(folded.bytes())
        });
        let rest = &self.path_order[start..];
        let len = rest.partition_point(|&id| path(id).eq_ignore_ascii_case(folded));
        &rest[..len]
    }

    /// For a known document, check its postings directly instead of enumerating
    /// other files or scanning a large source file for an impossible match.
    pub fn is_candidate(&self, filter: &Filter, id: usize) -> bool {
        match filter {
            Filter::Byte(b) => self.short.bytes[*b],
            Filter::Pair(p) => self.short.pairs[*p],
            Filter::Grams(keys) => keys.iter().all(|key| {
                self.postings
                    .get(key)
                    .is_some_and(|list| list.binary_search(&(id as u16)).is_ok())
            }),
        }
    }

    /// Intersect postings within each literal, then lazily merge the sorted
    /// streams. A document matching several filters is still visited once.
    pub fn candidates_any(&self, filters: &[Filter], start: usize) -> Candidates<'_> {
        if let [only] = filters {
            return self.candidates(only, start);
        }
        Candidates::Union(
            filters
                .iter()
                .map(|f| self.candidates(f, start).peekable())
                .collect(),
        )
    }

    /// Intersect lazily, starting with the shortest posting. Never construct
    /// the full set of candidates for a broad, limited query.
    pub fn candidates(&self, filter: &Filter, start: usize) -> Candidates<'_> {
        let scan = |present: bool| {
            Candidates::All(if present {
                start..self.docs.len()
            } else {
                0..0
            })
        };
        let keys = match filter {
            Filter::Byte(b) => return scan(self.short.bytes[*b]),
            Filter::Pair(p) => return scan(self.short.pairs[*p]),
            Filter::Grams(keys) if keys.is_empty() => return scan(false),
            Filter::Grams(keys) => keys,
        };
        let mut lists = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(list) = self.postings.get(key) else {
                return Candidates::All(0..0);
            };
            lists.push(list.as_slice());
        }
        lists.sort_unstable_by_key(|p| p.len());
        let pos = lists[0].partition_point(|&i| usize::from(i) < start);
        Candidates::Intersect { lists, pos }
    }
}

pub(crate) enum Candidates<'a> {
    All(std::ops::Range<usize>),
    Intersect { lists: Vec<&'a [u16]>, pos: usize },
    Union(Vec<std::iter::Peekable<Candidates<'a>>>),
}

impl Iterator for Candidates<'_> {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::All(range) => range.next(),
            Self::Union(streams) => {
                let id = streams.iter_mut().filter_map(|s| s.peek().copied()).min()?;
                for stream in streams {
                    stream.next_if_eq(&id);
                }
                Some(id)
            }
            Self::Intersect { lists, pos } => loop {
                let id = *lists[0].get(*pos)?;
                *pos += 1;
                if lists[1..]
                    .iter()
                    .all(|list| list.binary_search(&id).is_ok())
                {
                    return Some(usize::from(id));
                }
            },
        }
    }
}

enum Plan<'a> {
    Keep(Arc<Segment>),
    Build(&'a [Arc<Document>], Option<&'a Segment>),
}

fn split<'a>(
    mut docs: &'a [Arc<Document>],
    plans: &mut Vec<Plan<'a>>,
    previous: Option<&'a Segment>,
) {
    while !docs.is_empty() {
        let mut size = 0;
        let mut n = 0;
        for doc in docs.iter().take(MAX_FILES) {
            // A small game project changes much more often than the engine.
            // Keep the two in separate segments even if both would fit.
            if doc.key.group() != docs[0].key.group()
                || n > 0 && size + doc.text.len() > TARGET_BYTES
            {
                break;
            }
            size += doc.text.len();
            n += 1;
        }
        // Leave room on both sides of an insertion. Always cutting at the
        // hard limit creates one tiny segment per edit near a full boundary.
        if previous.is_some()
            && n < docs.len()
            && n > 1
            && docs[n].key.group() == docs[0].key.group()
        {
            n = n.div_ceil(2);
        }
        plans.push(Plan::Build(&docs[..n], previous));
        docs = &docs[n..];
    }
}

impl Snapshot {
    pub fn root_stats(&self, count: usize) -> Vec<RootStats> {
        let mut roots = vec![RootStats::default(); count];
        for segment in &self.segments {
            let root = &mut roots[segment.root()];
            root.files += segment.docs.len();
            root.source_bytes += segment.source_bytes;
            root.posting_bytes += segment.posting_count * size_of::<u16>();
            root.short_term_bytes +=
                size_of_val(&segment.short.bytes) + size_of_val(segment.short.pairs.as_ref());
        }
        roots
    }

    /// A None result means the previous snapshot is still current. In that
    /// case cursors remain valid, including after harmless timestamp changes.
    pub fn build(
        docs: &[Arc<Document>],
        coverage: Coverage,
        watching: bool,
        previous: Option<&Self>,
        progress: &Progress,
    ) -> Option<Self> {
        let mut plans = Vec::new();
        let mut rest = docs;
        if let Some(old) = previous {
            for (i, segment) in old.segments.iter().enumerate() {
                let end = &segment.docs.last().expect("non-empty segment").key;
                // Appended files join their own group's tail until it fills up.
                let n = match old.segments.get(i + 1) {
                    None => rest.len(),
                    Some(next) if next.docs[0].key.group() != end.group() => {
                        rest.partition_point(|d| d.key.group() <= end.group())
                    }
                    Some(_) => rest.partition_point(|d| &d.key <= end),
                };
                let (batch, tail) = rest.split_at(n);
                rest = tail;
                if n == segment.docs.len()
                    && batch
                        .iter()
                        .zip(&segment.docs)
                        .all(|(a, b)| Arc::ptr_eq(a, b))
                {
                    plans.push(Plan::Keep(Arc::clone(segment)));
                } else {
                    split(batch, &mut plans, Some(segment));
                }
            }
        }
        split(rest, &mut plans, None);
        if let Some(old) = previous
            && old.stats.coverage == coverage
            && old.stats.watching == watching
            && plans.len() == old.segments.len()
            && plans.iter().all(|p| matches!(p, Plan::Keep(_)))
        {
            return None;
        }

        progress.building(docs.len());
        let segments: Option<Vec<_>> = plans
            .into_par_iter()
            .map(|p| {
                if progress.stopped() {
                    return None;
                }
                let segment = match p {
                    Plan::Keep(segment) => segment,
                    Plan::Build(batch, old) => Arc::new(Segment::build(batch, old)),
                };
                progress.indexed(segment.docs.len());
                Some(segment)
            })
            .collect();
        let segments = segments?;
        let posting_count = segments.iter().map(|s| s.posting_count).sum();
        let stats = IndexStats {
            generation: previous.map_or(1, |s| s.stats.generation + 1),
            files: docs.len(),
            source_bytes: segments.iter().map(|s| s.source_bytes).sum(),
            segments: segments.len(),
            posting_count,
            posting_bytes: posting_count * size_of::<u16>(),
            coverage,
            watching,
        };
        Some(Self { segments, stats })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Key;

    fn build(docs: &[Arc<Document>], previous: Option<&Snapshot>) -> Option<Snapshot> {
        Snapshot::build(
            docs,
            Coverage::default(),
            true,
            previous,
            &Progress::default(),
        )
    }

    fn doc(name: &str, text: &str) -> Arc<Document> {
        Arc::new(Document {
            key: Key::new(0, false, name),
            text: text.into(),
        })
    }

    fn assert_matches_rebuild(segment: &Segment) {
        let fresh = Segment::build(&segment.docs, None);
        assert_eq!(segment.postings, fresh.postings);
        assert_eq!(segment.posting_count, fresh.posting_count);
        assert_eq!(segment.source_bytes, fresh.source_bytes);
        assert_eq!(segment.path_order, fresh.path_order);
        assert_eq!(segment.short.bytes, fresh.short.bytes);
        assert_eq!(segment.short.pairs, fresh.short.pairs);
    }

    #[test]
    fn remapped_postings_match_rebuild_across_mixed_edits() {
        let files = [
            doc("a.h", "only_removed"),
            doc("b.h", "shared shared"),
            doc("c.h", "old_text"),
            doc("d.h", "SHARED 测试"),
            doc("e.h", "~?"),
            doc("f.h", "shared"),
        ];
        let old = build(&files, None).unwrap();
        let edited = [
            doc("A.h", "Shared"),
            doc("B.h", "新"),
            Arc::clone(&files[1]),
            doc("c.h", "shared 测试"),
            Arc::clone(&files[3]),
            doc("e.h", "$"),
            Arc::clone(&files[5]),
            doc("g.h", "shared"),
        ];
        let next = build(&edited, Some(&old)).unwrap();
        assert_matches_rebuild(&next.segments[0]);
        assert_matches_rebuild(&old.segments[0]);
        let after_delete = build(&edited[2..5], Some(&next)).unwrap();
        assert_matches_rebuild(&after_delete.segments[0]);
    }

    #[test]
    fn folded_paths_preserve_raw_document_order_across_case_collisions() {
        let seg = Segment::build(
            &[
                doc("Actor.h", "first"),
                doc("Z.h", "unrelated"),
                doc("actor.h", "second"),
                doc("É.h", "non-ascii"),
            ],
            None,
        );
        assert_eq!(seg.path_ids("actor.h"), &[0, 2]);
        assert_eq!(seg.path_ids("z.h"), &[1]);
        assert!(seg.path_ids("é.h").is_empty());
        assert!(seg.path_ids("missing.h").is_empty());
    }

    #[test]
    fn postings_are_unique_and_short_needles_scan_all() {
        let files = [
            doc("a.cpp", "TICK Tick tick"),
            doc("b.cpp", "tick"),
            doc("c.cpp", "not here"),
        ];
        let segment = Segment::build(&files, None);
        assert_eq!(
            segment
                .candidates(&Filter::new("Tick"), 0)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(
            segment
                .candidates(&Filter::new("Tick"), 1)
                .collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(segment.candidates(&Filter::new("ck"), 0).count(), 3);
        assert_eq!(segment.candidates(&Filter::new("nonesuch"), 0).count(), 0);
    }

    #[test]
    fn short_filter_includes_file_edges_and_tiny_files() {
        let seg = Segment::build(
            &[
                doc("1.h", "ABC"),
                doc("2.h", "ZY"),
                doc("3.h", "$"),
                doc("4.h", "é"),
            ],
            None,
        );
        for term in ["a", "B", "c", "ab", "BC", "zy", "y", "$", "é"] {
            assert_eq!(seg.candidates(&Filter::new(term), 0).count(), 4);
        }
        for term in ["ad", "db", "!", "^^", "cz"] {
            assert_eq!(seg.candidates(&Filter::new(term), 0).count(), 0);
        }
    }

    #[test]
    fn sequential_appends_share_a_tail_segment() {
        let mut files = Vec::new();
        let mut snapshot = None;
        for i in 0..64 {
            files.push(doc(&format!("F{i:03}.cpp"), "code"));
            snapshot = build(&files, snapshot.as_ref());
            assert_eq!(snapshot.as_ref().unwrap().stats.segments, 1);
        }
    }

    #[test]
    fn insertion_preserves_unaffected_segments_and_old_snapshot() {
        let mut files: Vec<_> = (0..MAX_FILES + 1)
            .map(|n| doc(&format!("b{n:04}.h"), "text"))
            .collect();
        let old = build(&files, None).unwrap();
        assert!(build(&files, Some(&old)).is_none());
        files.insert(0, doc("a.cpp", "new"));
        let new = build(&files, Some(&old)).unwrap();
        for segment in &new.segments {
            assert_matches_rebuild(segment);
        }
        assert!(Arc::ptr_eq(
            old.segments.last().unwrap(),
            new.segments.last().unwrap()
        ));
        assert_eq!(old.stats.files + 1, new.stats.files);
        assert_eq!(new.stats.generation, 2);
    }

    #[test]
    fn small_project_edits_do_not_rebuild_adjacent_engine_files() {
        let engine = Arc::new(Document {
            key: Key::new(1, true, "actor.cpp"),
            text: "engine".into(),
        });
        let mut files = [doc("project.cpp", "one"), engine];
        let old = build(&files, None).unwrap();
        assert_eq!(old.segments.len(), 2);
        files[0] = doc("project.cpp", "two");
        let next = build(&files, Some(&old)).unwrap();
        assert!(Arc::ptr_eq(&old.segments[1], &next.segments[1]));
        let mut appended = files.to_vec();
        appended.insert(1, doc("z.cpp", "appended"));
        let next = build(&appended, Some(&next)).unwrap();
        assert_eq!(next.segments.len(), 2);
        assert!(Arc::ptr_eq(&old.segments[1], &next.segments[1]));
    }
}
