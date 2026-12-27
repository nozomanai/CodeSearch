use std::{
    collections::BTreeSet,
    env, fmt, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

/// Directory names match at any depth. Globs match paths relative to each root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreRules {
    pub directories: Vec<String>,
    pub patterns: Vec<String>,
}

impl Default for IgnoreRules {
    fn default() -> Self {
        Self {
            directories: [
                "Content",
                "ThirdParty",
                "Binaries",
                "Intermediate",
                "DerivedDataCache",
                "Saved",
                "node_modules",
                "target",
                "build",
                "out",
                "dist",
                "__pycache__",
            ]
            .map(String::from)
            .into(),
            patterns: vec!["*.generated.h".into(), "**/generated.h".into()],
        }
    }
}

impl IgnoreRules {
    pub fn empty() -> Self {
        Self {
            directories: Vec::new(),
            patterns: Vec::new(),
        }
    }

    /// Validate panel input even when indexing is stopped or there are no roots.
    pub fn validate_relative(&self) -> Result<()> {
        for pattern in &self.patterns {
            ensure!(
                relative_pattern(&pattern.replace('\\', "/")),
                "expected a root-relative glob, got {pattern:?}"
            );
        }
        self.compile()?;
        Ok(())
    }

    fn compile(&self) -> Result<GlobSet> {
        for name in &self.directories {
            ensure!(
                !name.trim().is_empty()
                    && !matches!(name.as_str(), "." | "..")
                    && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0']),
                "expected a directory name, got {name:?}"
            );
        }
        let mut builder = GlobSetBuilder::new();
        for pattern in &self.patterns {
            ensure!(!pattern.trim().is_empty(), "empty exclude pattern");
            builder.add(glob(pattern)?);
        }
        Ok(builder.build()?)
    }
}

#[derive(Debug, Clone)]
pub struct Root {
    pub name: String,
    pub path: PathBuf,
    pub engine: bool,
}

#[derive(Clone)]
pub struct Config {
    pub(crate) roots: Vec<Root>,
    pub(crate) extensions: BTreeSet<String>,
    pub(crate) excluded_dirs: Vec<String>,
    excludes: GlobSet,
    relative_excludes: Vec<String>,
    pub(crate) max_file_bytes: u64,
    pub(crate) jobs: usize,
    pub(crate) watch: bool,
}

impl Config {
    pub const DEFAULT_EXTENSIONS: &'static [&'static str] = &[
        "as", "c", "cc", "cpp", "cppm", "cs", "cxx", "glsl", "h", "hh", "hlsl", "hlsli", "hpp",
        "hxx", "inc", "ini", "inl", "ipp", "ixx", "m", "mm", "rs", "tpp", "uplugin", "uproject",
        "usf", "ush",
    ];

    /// Every root is canonicalized once. A file belongs to exactly one root.
    pub fn new(mut projects: Vec<PathBuf>, engines: Vec<PathBuf>) -> Result<Self> {
        if projects.is_empty() && engines.is_empty() {
            projects.push(env::current_dir()?);
        }
        let mut roots: Vec<Root> = Vec::new();
        for (dir, engine) in projects
            .into_iter()
            .map(|p| (p, false))
            .chain(engines.into_iter().map(|p| (p, true)))
        {
            let path = dunce::canonicalize(&dir)
                .with_context(|| format!("cannot open root {}", dir.display()))?;
            ensure!(path.is_dir(), "not a directory: {}", path.display());
            for root in &roots {
                ensure!(
                    !path.starts_with(&root.path) && !root.path.starts_with(&path),
                    "overlapping roots: {} and {}",
                    root.path.display(),
                    path.display()
                );
            }
            let base = path.file_name().and_then(|s| s.to_str()).unwrap_or("root");
            let mut name = base.to_string();
            let mut n = 1;
            while roots.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
                n += 1;
                name = format!("{base}-{n}");
            }
            roots.push(Root { name, path, engine });
        }
        let rules = IgnoreRules::default();
        Ok(Self {
            roots,
            extensions: Self::DEFAULT_EXTENSIONS
                .iter()
                .map(|&s| s.to_owned())
                .collect(),
            excludes: rules.compile()?,
            excluded_dirs: rules.directories,
            relative_excludes: rules.patterns,
            max_file_bytes: 32 << 20,
            jobs: std::thread::available_parallelism()
                .map_or(2, usize::from)
                .min(8),
            watch: true,
        })
    }

    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// Validate a suffix even when the desktop panel has no roots to index yet.
    pub fn normalize_extension(s: &str) -> Result<String> {
        let ext = s.trim().trim_start_matches('.').to_ascii_lowercase();
        ensure!(
            !ext.is_empty() && !ext.contains(['/', '\\', '.', '*', '?']),
            "expected a file extension, got {s:?}"
        );
        Ok(ext)
    }

    pub fn extensions(mut self, extensions: &[String]) -> Result<Self> {
        if !extensions.is_empty() {
            self.extensions = extensions
                .iter()
                .map(|s| Self::normalize_extension(s))
                .collect::<Result<_>>()?;
        }
        Ok(self)
    }

    /// Add globs to the default ignore rules.
    pub fn exclude(self, patterns: &[String]) -> Result<Self> {
        let mut rules = IgnoreRules::default();
        rules.patterns.extend_from_slice(patterns);
        self.ignore_rules(rules)
    }

    /// Replace both lists, including the defaults. An empty list stays empty.
    pub fn ignore_rules(mut self, rules: IgnoreRules) -> Result<Self> {
        self.excludes = rules.compile()?;
        self.excluded_dirs = rules.directories;
        // GlobSet does not retain the normalized spelling for index_info.
        self.relative_excludes = rules
            .patterns
            .into_iter()
            .map(|pattern| pattern.replace('\\', "/"))
            .filter(|pattern| relative_pattern(pattern))
            .collect();
        Ok(self)
    }

    /// Safe to display to clients, and whether any patterns were withheld.
    pub(crate) fn exclude_patterns(&self) -> (&[String], bool) {
        (
            &self.relative_excludes,
            self.relative_excludes.len() != self.excludes.len(),
        )
    }

    pub fn watch(mut self, enabled: bool) -> Self {
        self.watch = enabled;
        self
    }

    pub fn jobs(mut self, count: usize) -> Result<Self> {
        ensure!((1..=64).contains(&count), "jobs must be 1..64");
        self.jobs = count;
        Ok(self)
    }

    pub fn max_file_bytes(mut self, max: u64) -> Result<Self> {
        ensure!(
            (1..=1 << 30).contains(&max),
            "max file size must be 1 byte to 1 GiB"
        );
        self.max_file_bytes = max;
        Ok(self)
    }

    pub(crate) fn allowed(&self, rel: &Path, is_dir: bool) -> bool {
        let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if name.starts_with('.') {
            return false;
        }
        let eligible = if is_dir {
            !self
                .excluded_dirs
                .iter()
                .any(|s| name.eq_ignore_ascii_case(s))
        } else {
            rel.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| self.extensions.contains(&e.to_ascii_lowercase()))
        };
        eligible && !self.excludes.is_match(rel)
    }

    /// Incremental events must obey exactly the same pruning rules as a full walk.
    pub(crate) fn allowed_ancestors(&self, rel: &Path) -> bool {
        rel.ancestors()
            .skip(1)
            .take_while(|p| !p.as_os_str().is_empty())
            .all(|p| self.allowed(p, true))
    }
}

impl fmt::Display for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={}", self.name, self.path.display())
    }
}

// Check normalized Windows and Unix paths on every platform, including
// absolute paths or parent references inside glob alternatives.
fn relative_pattern(pattern: &str) -> bool {
    !pattern.contains(':')
        && !pattern
            .split(['{', ','])
            .any(|p| p.trim_start().starts_with('/'))
        && !pattern.split(['/', '{', '}', ',']).any(|p| p == "..")
}

/// Project-relative paths use forward slashes. Like the reference glob, * spans /.
fn glob(pattern: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(&pattern.replace('\\', "/"))
        .case_insensitive(true)
        .literal_separator(false)
        .build()
}

pub(crate) fn pattern_matcher(pattern: &str) -> Result<GlobMatcher, globset::Error> {
    Ok(glob(pattern)?.compile_matcher())
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}
