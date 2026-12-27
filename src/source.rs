//! Filesystem boundary. Only the index writer owns a Catalog.
//! Readers hold immutable documents, never open paths supplied by a caller.
use crate::config::{Config, is_link};
use crate::service::Progress;
use encoding_rs::{GBK, UTF_16BE, UTF_16LE, WINDOWS_1252};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use walkdir::WalkDir;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Key {
    // Derive Ord deliberately: game, plugins, engine, third party; then root and path.
    tier: u8,
    pub root: usize,
    pub path: Arc<str>,
}

impl Key {
    const THIRD_PARTY: u8 = 3;

    pub(crate) fn new(root: usize, engine: bool, path: &str) -> Self {
        let parts = || path.split('/');
        let tier = if parts().any(|p| p.eq_ignore_ascii_case("ThirdParty")) {
            Self::THIRD_PARTY
        } else if engine {
            2
        } else if parts().any(|p| p.eq_ignore_ascii_case("Plugins")) {
            1
        } else {
            0
        };
        Self {
            tier,
            root,
            path: path.into(),
        }
    }

    pub(crate) fn group(&self) -> (u8, usize) {
        (self.tier, self.root)
    }

    fn on_disk(&self, config: &Config) -> PathBuf {
        let root = &config.roots[self.root].path;
        #[cfg(windows)]
        {
            // Extended Windows paths (\\?\...) require native separators.
            root.join(self.path.replace('/', "\\"))
        }
        #[cfg(not(windows))]
        {
            root.join(self.path.as_ref())
        }
    }
}

/// Backslashes are accepted as path separators in requests. On Unix they
/// can also be literal filename characters. Never reinterpret those paths.
fn relative_name(path: &Path) -> Option<std::borrow::Cow<'_, str>> {
    let name = path.to_str()?;
    #[cfg(windows)]
    {
        Some(name.replace('\\', "/").into())
    }
    #[cfg(not(windows))]
    {
        (!name.contains('\\')).then(|| name.into())
    }
}

#[derive(Debug)]
pub(crate) struct Document {
    pub key: Key,
    pub text: Box<str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl From<&fs::Metadata> for Stamp {
    fn from(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

#[derive(Clone)]
enum Contents {
    Code(Arc<Document>, bool),
    Binary,
    TooLarge,
    Failed,
}

#[derive(Clone)]
struct Entry {
    stamp: Stamp,
    contents: Contents,
}

#[derive(Default, Debug, Clone, Copy, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub unreadable: usize,
    pub too_large: usize,
    pub binary: usize,
    pub lossy: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Modified,
    Structural,
    MovedFrom,
}

#[derive(Default)]
pub(crate) struct Catalog {
    entries: BTreeMap<Key, Entry>,
    directories: BTreeSet<PathBuf>,
    walk_errors: usize,
    // Dense, in search order. Ordinary saves replace only the changed
    // references instead of cloning the entire engine's documents.
    docs: Vec<Arc<Document>>,
    coverage: Coverage,
}

#[derive(Default)]
struct Scan {
    tasks: Vec<(Key, Stamp)>,
    directories: BTreeSet<PathBuf>,
    errors: usize,
}

impl Scan {
    fn walk(&mut self, config: &Config, i: usize, path: &Path, progress: &Progress) {
        let root = &config.roots[i];
        let walk = WalkDir::new(path)
            .follow_root_links(false)
            .into_iter()
            .filter_entry(|entry| {
                let Ok(rel) = entry.path().strip_prefix(&root.path) else {
                    return false;
                };
                if !rel.as_os_str().is_empty() && !config.allowed(rel, entry.file_type().is_dir()) {
                    return false;
                }
                !entry.path_is_symlink()
                    && (!entry.file_type().is_dir() || entry.metadata().is_ok_and(|m| !is_link(&m)))
            });
        for item in walk {
            if progress.stopped() {
                return;
            }
            let entry = match item {
                Ok(e) => e,
                Err(e) => {
                    log_issue(&mut self.errors, e);
                    continue;
                }
            };
            if entry.file_type().is_dir() {
                self.directories.insert(entry.into_path());
                continue;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(&root.path)
                .expect("walk is rooted");
            let Some(s) = relative_name(rel) else {
                log_issue(&mut self.errors, "unsupported source path");
                continue;
            };
            let meta = match entry.metadata() {
                Ok(m) if !is_link(&m) => m,
                Ok(_) => continue,
                Err(e) => {
                    log_issue(&mut self.errors, e);
                    continue;
                }
            };
            self.tasks
                .push((Key::new(i, root.engine, &s), Stamp::from(&meta)));
            progress.found(self.tasks.len());
        }
    }
}

impl Catalog {
    /// Initial build, periodic reconciliation and recovery after event loss.
    pub fn scan(&mut self, config: &Config, force: bool, progress: &Progress) {
        let mut scan = Scan::default();
        for (i, root) in config.roots.iter().enumerate() {
            scan.walk(config, i, &root.path, progress);
        }
        let Some(loaded) = self.read(config, scan.tasks, force, progress) else {
            return;
        };
        self.entries = loaded.into_iter().collect();
        self.directories = scan.directories;
        self.walk_errors = scan.errors;
        self.collect_documents();
    }

    fn read(
        &self,
        config: &Config,
        tasks: Vec<(Key, Stamp)>,
        force: bool,
        progress: &Progress,
    ) -> Option<Vec<(Key, Entry)>> {
        progress.reading();
        tasks
            .into_par_iter()
            .map(|(key, stamp)| {
                if progress.stopped() {
                    return None;
                }
                let previous = self.entries.get(&key);
                let entry = if let Some(old) = previous.filter(|old| {
                    !force
                        && old.stamp == stamp
                        && stamp.modified.is_some()
                        && !matches!(old.contents, Contents::Failed)
                }) {
                    old.clone()
                } else {
                    load(config, &key, stamp, previous)
                };
                progress.loaded();
                Some((key, entry))
            })
            .collect()
    }

    // Both trees order descendants contiguously. A directory can span
    // several search tiers, e.g. when it contains Plugins and ThirdParty.
    fn forget_directory(&mut self, path: &Path, root: usize, rel: &str, removed: &mut Vec<Key>) {
        let dirs: Vec<_> = self
            .directories
            .range(path.to_owned()..)
            .take_while(|p| p.starts_with(path))
            .cloned()
            .collect();
        for dir in dirs {
            self.directories.remove(&dir);
        }
        let prefix: Arc<str> = format!("{rel}/").into();
        for tier in 0..=Key::THIRD_PARTY {
            let start = Key {
                tier,
                root,
                path: Arc::clone(&prefix),
            };
            removed.extend(
                self.entries
                    .range(&start..)
                    .take_while(|(key, _)| {
                        key.group() == start.group() && key.path.starts_with(prefix.as_ref())
                    })
                    .map(|(key, _)| key.clone()),
            );
        }
    }

    /// Edits re-read even if size and timestamp did not change. Renames are a
    /// removal and an insertion. A moved directory may contain unseen files.
    pub fn apply(
        &mut self,
        config: &Config,
        paths: &BTreeMap<PathBuf, Change>,
        progress: &Progress,
    ) -> bool {
        let mut scan = Scan::default();
        let mut removed = Vec::new();
        let mut failed = Vec::new();
        let mut subtree: Option<&PathBuf> = None;
        let mut reconcile = false;
        for (path, change) in paths {
            if progress.stopped() {
                return false;
            }
            // Paths are sorted parent-first. A subtree walk already reads
            // every file in it, including explicit same-stamp edits.
            if subtree.is_some_and(|dir| path.starts_with(dir)) {
                continue;
            }
            let Some((i, root, rel)) = config
                .roots
                .iter()
                .enumerate()
                .find_map(|(i, r)| path.strip_prefix(&r.path).ok().map(|p| (i, r, p)))
            else {
                continue;
            };
            if !config.allowed_ancestors(rel) {
                continue;
            }
            // Windows can still resolve the old spelling after a case-only
            // rename. The new name has its own notification.
            let meta = if *change == Change::MovedFrom {
                Err(io::ErrorKind::NotFound.into())
            } else {
                fs::symlink_metadata(path)
            };
            let is_dir = meta.as_ref().is_ok_and(|m| m.is_dir() && !is_link(m));
            let was_dir = self.directories.contains(path);
            if *change == Change::Modified && was_dir && is_dir {
                continue;
            }
            // Defer global metadata reconciliation until after explicitly
            // notified files have been read, even if their stamps match.
            if rel.as_os_str().is_empty() || (was_dir || is_dir) && self.walk_errors != 0 {
                reconcile = true;
                continue;
            }
            let Some(name) = relative_name(rel) else {
                continue;
            };
            if was_dir {
                self.forget_directory(path, i, &name, &mut removed);
            }
            if is_dir && config.allowed(rel, true) && safe_parents(path, &root.path) {
                scan.walk(config, i, path, progress);
            }
            if was_dir || is_dir || *change == Change::MovedFrom {
                subtree = Some(path);
            }
            if !config.allowed(rel, false) {
                continue;
            }
            let key = Key::new(i, root.engine, &name);
            match meta {
                Ok(m) if m.is_file() && !is_link(&m) && safe_parents(path, &root.path) => {
                    scan.tasks.push((key, Stamp::from(&m)));
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => failed.push((
                    key,
                    Entry {
                        stamp: Stamp {
                            len: 0,
                            modified: None,
                        },
                        contents: Contents::Failed,
                    },
                )),
                _ => removed.push(key),
            }
        }
        let Some(loaded) = self.read(config, scan.tasks, true, progress) else {
            return false;
        };
        let mut collect = reconcile || !failed.is_empty() || scan.errors > 0;
        for key in removed {
            collect |= self.entries.remove(&key).is_some();
        }
        let patched = (!collect).then(|| self.patch_documents(&loaded)).flatten();
        self.entries.extend(loaded);
        self.entries.extend(failed);
        self.directories.extend(scan.directories);
        self.walk_errors += scan.errors;
        if reconcile {
            self.scan(config, false, progress);
        } else if let Some(changed) = patched {
            return changed;
        } else {
            self.collect_documents();
        }
        true
    }

    // None means membership or coverage may have changed. In that case
    // collect_documents replaces the whole list once for the batch.
    fn patch_documents(&mut self, loaded: &[(Key, Entry)]) -> Option<bool> {
        let mut changed = false;
        for (key, entry) in loaded {
            let (Contents::Code(old, old_lossy), Contents::Code(doc, lossy)) =
                (&self.entries.get(key)?.contents, &entry.contents)
            else {
                return None;
            };
            if old_lossy != lossy {
                return None;
            }
            if !Arc::ptr_eq(old, doc) {
                let i = self.docs.binary_search_by(|d| d.key.cmp(key)).ok()?;
                self.docs[i] = Arc::clone(doc);
                changed = true;
            }
        }
        Some(changed)
    }

    pub fn documents(&self) -> (&[Arc<Document>], Coverage) {
        (&self.docs, self.coverage)
    }

    fn collect_documents(&mut self) {
        let mut coverage = Coverage {
            unreadable: self.walk_errors,
            ..Coverage::default()
        };
        let mut docs = Vec::with_capacity(self.entries.len());
        for entry in self.entries.values() {
            match &entry.contents {
                Contents::Code(doc, lossy) => {
                    docs.push(Arc::clone(doc));
                    coverage.lossy += usize::from(*lossy);
                }
                Contents::TooLarge => coverage.too_large += 1,
                Contents::Binary => coverage.binary += 1,
                Contents::Failed => coverage.unreadable += 1,
            }
        }
        self.docs = docs;
        self.coverage = coverage;
    }
}

fn log_issue(errors: &mut usize, issue: impl std::fmt::Display) {
    if *errors < 5 {
        eprintln!("codesearch: {issue}");
    }
    *errors += 1;
}

fn safe_parents(path: &Path, root: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take_while(|p| *p != root)
        .all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_link(&m)))
}

fn load(config: &Config, key: &Key, stamp: Stamp, previous: Option<&Entry>) -> Entry {
    let read = || -> io::Result<Contents> {
        if stamp.len > config.max_file_bytes {
            return Ok(Contents::TooLarge);
        }
        let file = File::open(key.on_disk(config))?;
        let mut bytes = Vec::with_capacity(stamp.len as usize);
        file.take(config.max_file_bytes + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > config.max_file_bytes {
            return Ok(Contents::TooLarge);
        }
        let Some((text, lossy)) = decode(bytes) else {
            return Ok(Contents::Binary);
        };
        if let Some(Entry {
            contents: Contents::Code(doc, _),
            ..
        }) = previous
            && doc.text.as_ref() == text
        {
            return Ok(Contents::Code(Arc::clone(doc), lossy));
        }
        let doc = Document {
            key: key.clone(),
            text: text.into_boxed_str(),
        };
        Ok(Contents::Code(Arc::new(doc), lossy))
    };
    let contents = read().unwrap_or_else(|e| {
        eprintln!("codesearch: cannot read {}: {e}", key.path);
        Contents::Failed
    });
    Entry { stamp, contents }
}

fn decode(bytes: Vec<u8>) -> Option<(String, bool)> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let enc = if bytes[0] == 0xff { UTF_16LE } else { UTF_16BE };
        let (text, lossy) = enc.decode_without_bom_handling(&bytes[2..]);
        return (!text.contains('\0')).then(|| (text.into_owned(), lossy));
    }
    if memchr::memchr(0, &bytes).is_some() {
        return None;
    }
    let (mut text, lossy) = match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        Err(err) => {
            let bytes = err.as_bytes();
            if !bytes.starts_with(b"\xef\xbb\xbf")
                && let Some(text) = decode_legacy(bytes)
            {
                return Some((text, false));
            }
            (String::from_utf8_lossy(bytes).into_owned(), true)
        }
    };
    if text.starts_with('\u{feff}') {
        text.drain(..3);
    }
    Some((text, lossy))
}

// Only called for invalid UTF-8 without a BOM. A successful single-byte
// decode alone says almost nothing about the encoding of the input.
fn decode_legacy(bytes: &[u8]) -> Option<String> {
    let multibyte = bytes
        .windows(2)
        .any(|p| !p[0].is_ascii() && !p[1].is_ascii());
    if multibyte {
        // Don't reinterpret intact UTF-8 words in a partially damaged file.
        if bytes
            .split(u8::is_ascii)
            .any(|run| !run.is_empty() && str::from_utf8(run).is_ok())
        {
            return None;
        }
        // A single pair could just be a truncated UTF-8 character.
        let text = GBK.decode_without_bom_handling_and_without_replacement(bytes)?;
        let adjacent_han = text
            .split(|c| !matches!(c, '\u{4e00}'..='\u{9fff}'))
            .any(|word| word.chars().nth(1).is_some());
        return adjacent_han.then(|| text.into_owned());
    }

    // For isolated bytes look for common punctuation/symbols or an
    // accented letter next to an ASCII letter, as in "Hervé" or "Würkner".
    let mut western = false;
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            0..=0x7f => {}
            0x85 | 0x91..=0x97 | 0xa0..=0xbf => western = true,
            0xc0..=0xfd => {
                western |= bytes[..i].last().is_some_and(u8::is_ascii_alphabetic)
                    || bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic);
            }
            _ => return None,
        }
    }
    if !western || !bytes.iter().any(u8::is_ascii_graphic) {
        return None;
    }
    WINDOWS_1252
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(|s| s.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ignored_subtrees_are_pruned_before_cataloguing_directories() {
        let tmp = tempdir().unwrap();
        let config = Config::new(vec![tmp.path().into()], vec![])
            .unwrap()
            .exclude(&["Source/Legacy".into()])
            .unwrap();
        let root = &config.roots[0].path;
        for dir in [
            "Content/Deep",
            "Source/ThirdParty/Deep",
            "Source/Legacy/Deep",
            "Source/Keep",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut scan = Scan::default();
        scan.walk(&config, 0, root, &Progress::default());
        assert_eq!(
            scan.directories,
            BTreeSet::from([root.clone(), root.join("Source"), root.join("Source/Keep")])
        );
    }

    #[test]
    fn parent_notifications_do_not_rescan_siblings_or_other_roots() {
        let game = tempdir().unwrap();
        let engine = tempdir().unwrap();
        let config = Config::new(vec![game.path().into()], vec![engine.path().into()]).unwrap();
        let root = &config.roots[0].path;
        let dir = root.join("Source");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("saved.cpp");
        fs::write(&file, "before").unwrap();
        let progress = Progress::default();
        let mut catalog = Catalog::default();
        catalog.scan(&config, false, &progress);

        // Unannounced files act as sentinels for unnecessary walks.
        fs::write(engine.path().join("other.h"), "unrelated").unwrap();
        fs::write(dir.join("sibling.h"), "unrelated").unwrap();
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, "edited").unwrap();
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let paths = BTreeMap::from([(dir.clone(), Change::Modified), (file, Change::Modified)]);
        assert!(catalog.apply(&config, &paths, &progress));
        assert_eq!(catalog.docs.len(), 1);
        assert_eq!(&*catalog.docs[0].text, "edited");
        assert!(!catalog.apply(&config, &paths, &progress));

        // A structural event on the same directory must discover its files.
        let paths = BTreeMap::from([(dir, Change::Structural)]);
        assert!(catalog.apply(&config, &paths, &progress));
        assert_eq!(catalog.docs.len(), 2);
        assert!(catalog.docs.iter().all(|doc| doc.key.root == 0));
    }

    #[test]
    fn directory_moves_cover_all_tiers_and_preserve_similar_prefixes() {
        let tmp = tempdir().unwrap();
        let config = Config::new(vec![tmp.path().into()], vec![])
            .unwrap()
            .ignore_rules(crate::IgnoreRules::empty())
            .unwrap();
        let root = &config.roots[0].path;
        let from = root.join("Game");
        let to = root.join("Renamed");
        fs::create_dir_all(from.join("Plugins/ThirdParty")).unwrap();
        for name in ["a.h", "Plugins/b.h", "Plugins/ThirdParty/c.h"] {
            fs::write(from.join(name), "code").unwrap();
        }
        fs::write(from.join("binary.h"), [0]).unwrap();
        fs::create_dir(root.join("Game2")).unwrap();
        fs::write(root.join("Game2/a.h"), "untouched").unwrap();
        let progress = Progress::default();
        let mut catalog = Catalog::default();
        catalog.scan(&config, false, &progress);
        fs::rename(&from, &to).unwrap();
        fs::remove_file(to.join("binary.h")).unwrap();
        let paths = BTreeMap::from([
            (from, Change::Structural),
            (to.clone(), Change::Structural),
            (to.join("Plugins"), Change::Structural),
            (to.join("a.h"), Change::Modified),
        ]);
        assert!(catalog.apply(&config, &paths, &progress));
        let mut fresh = Catalog::default();
        fresh.scan(&config, false, &progress);
        assert!(catalog.entries.keys().eq(fresh.entries.keys()));
        assert_eq!(catalog.directories, fresh.directories);
        assert_eq!(catalog.coverage, fresh.coverage);
        assert_eq!(catalog.docs.len(), 4);
    }

    #[test]
    fn decodes_bom_and_distinguishes_binary_from_invalid_utf8() {
        assert_eq!(
            decode(b"\xef\xbb\xbfTick".to_vec()),
            Some(("Tick".into(), false))
        );
        assert_eq!(decode(vec![0xff, 0xfe, 0x41, 0]), Some(("A".into(), false)));
        assert_eq!(decode(vec![0xfe, 0xff, 0, 0x42]), Some(("B".into(), false)));
        assert_eq!(decode(vec![0x80]), Some(("\u{fffd}".into(), true)));
        assert_eq!(decode(vec![1, 0, 2]), None);
    }

    #[test]
    fn legacy_source_preserves_western_punctuation_and_chinese_text() {
        for (bytes, expected) in [
            (b"// Herv\xe9 Drolon".as_slice(), "// Hervé Drolon"),
            (b"// W\xfcrkner", "// Würkner"),
            (b"// \xa9 Valve\n// \x95 don\x92t", "// © Valve\n// • don’t"),
            (b"// \xc8\xc3\xcb\xfb \xc8\xe7\xcd\xbc", "// 让他 如图"),
        ] {
            assert_eq!(decode(bytes.to_vec()), Some((expected.into(), false)));
            assert_eq!(
                decode(expected.as_bytes().to_vec()),
                Some((expected.into(), false))
            );
        }
    }

    #[test]
    fn legacy_fallback_respects_boms_and_keeps_ambiguous_input_lossy() {
        for (bytes, expected) in [
            (b"\xef\xbb\xbfHerv\xe9".as_slice(), "Herv�"),
            (b"\xff\xfeA\0B", "A�"),
            (b"\x80AB", "�AB"),
            (b"// bad \xff", "// bad �"),
            (b"// bad \xc3(", "// bad �("),
            (b"// truncated \xe2\x82", "// truncated �"),
            (b"// caf\xc3\xa9 \xe9", "// café �"),
        ] {
            assert_eq!(decode(bytes.to_vec()), Some((expected.into(), true)));
        }
        assert_eq!(decode(b"// \xa9\0".to_vec()), None);
    }
}
