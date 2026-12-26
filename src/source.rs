//! Filesystem boundary. Only the index writer owns a Catalog.
//! Readers hold immutable documents, never open paths supplied by a caller.
use crate::config::{Config, is_link};
use crate::service::Progress;
use encoding_rs::{GBK, UTF_16BE, UTF_16LE, WINDOWS_1252};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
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
    pub(crate) fn new(root: usize, engine: bool, path: &str) -> Self {
        let parts = || path.split('/');
        let tier = if parts().any(|p| p.eq_ignore_ascii_case("ThirdParty")) {
            3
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

#[derive(Default)]
pub(crate) struct Catalog {
    entries: BTreeMap<Key, Entry>,
    directories: HashSet<PathBuf>,
    walk_errors: usize,
}

impl Catalog {
    /// Initial build, directory reconciliation and recovery after event loss.
    /// Ordinary periodic checks reuse files with unchanged size and modification time.
    pub fn scan(&mut self, config: &Config, force: bool, progress: &Progress) {
        let mut tasks = Vec::new();
        let mut directories = HashSet::new();
        let mut errors = 0;
        for (i, root) in config.roots.iter().enumerate() {
            let walk = WalkDir::new(&root.path)
                .follow_root_links(false)
                .into_iter()
                .filter_entry(|entry| {
                    let Ok(rel) = entry.path().strip_prefix(&root.path) else {
                        return false;
                    };
                    if entry.depth() > 0 && !config.allowed(rel, entry.file_type().is_dir()) {
                        return false;
                    }
                    !entry.path_is_symlink()
                        && (!entry.file_type().is_dir()
                            || entry.metadata().is_ok_and(|m| !is_link(&m)))
                });
            for item in walk {
                if progress.stopped() {
                    return;
                }
                let entry = match item {
                    Ok(e) => e,
                    Err(e) => {
                        log_issue(&mut errors, e);
                        continue;
                    }
                };
                if entry.file_type().is_dir() {
                    directories.insert(entry.into_path());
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
                    log_issue(&mut errors, "unsupported source path");
                    continue;
                };
                let meta = match entry.metadata() {
                    Ok(m) if !is_link(&m) => m,
                    Ok(_) => continue,
                    Err(e) => {
                        log_issue(&mut errors, e);
                        continue;
                    }
                };
                tasks.push((Key::new(i, root.engine, &s), Stamp::from(&meta)));
                progress.found(tasks.len());
            }
        }
        progress.reading();
        let loaded: Option<Vec<_>> = tasks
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
            .collect();
        let Some(loaded) = loaded else { return };
        self.entries = loaded.into_iter().collect();
        self.directories = directories;
        self.walk_errors = errors;
    }

    /// Edits re-read even if size and timestamp did not change. Renames are a
    /// removal and an insertion. A moved directory may contain unseen files.
    pub fn apply(
        &mut self,
        config: &Config,
        paths: &HashSet<PathBuf>,
        progress: &Progress,
    ) -> bool {
        let mut reconcile = false;
        let mut changed = false;
        for path in paths {
            if progress.stopped() {
                return false;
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
            if rel.as_os_str().is_empty() || self.directories.contains(path) {
                reconcile = true;
                continue;
            }
            let meta = fs::symlink_metadata(path);
            if meta.as_ref().is_ok_and(|m| m.is_dir() && !is_link(m)) {
                reconcile |= config.allowed(rel, true);
                continue;
            }
            if !config.allowed(rel, false) {
                continue;
            }
            let Some(rel) = relative_name(rel) else {
                continue;
            };
            let key = Key::new(i, root.engine, &rel);
            let record = match meta {
                Ok(m) if m.is_file() && !is_link(&m) && safe_parents(path, &root.path) => {
                    Some(load(config, &key, Stamp::from(&m), self.entries.get(&key)))
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => Some(Entry {
                    stamp: Stamp {
                        len: 0,
                        modified: None,
                    },
                    contents: Contents::Failed,
                }),
                _ => None,
            };
            if let Some(entry) = record {
                self.entries.insert(key, entry);
                changed = true;
            } else {
                changed |= self.entries.remove(&key).is_some();
            }
        }
        if reconcile {
            self.scan(config, false, progress);
        }
        changed || reconcile
    }

    pub fn documents(&self) -> (Vec<Arc<Document>>, Coverage) {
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
        (docs, coverage)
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
