//! Describe the active configuration even before the first snapshot is ready.
use super::{ResponseBudget, SearchError, page::wire_bytes, root_id, validate_path};
use crate::{Config, Coverage, IndexStatus};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InfoRequest {
    root: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexInfo<'a> {
    root: &'a str,
    status: &'static str,
    generation: Option<u64>,
    updating: bool,
    server_version: &'static str,
    build_commit: Option<&'static str>,
    extensions: Vec<&'a str>,
    excluded_dirs: Vec<&'a str>,
    exclude_patterns: Vec<&'a str>,
    rules_truncated: bool,
    #[serde(rename = "maxFileMiB")]
    max_file_mib: serde_json::Number,
    coverage: Option<Coverage>,
    coverage_scope: &'static str,
}

pub(crate) fn run(
    config: &Config,
    request: InfoRequest,
    status: IndexStatus,
) -> Result<IndexInfo<'_>, SearchError> {
    validate_path(&request.root)?;
    let root = &config.roots[root_id(config, &request.root)?].name;
    let (status, generation, updating, coverage) = match status {
        IndexStatus::Ready(report) => (
            "ready",
            Some(report.stats.generation),
            report.updating,
            Some(report.stats.coverage),
        ),
        IndexStatus::Scanning { .. } => ("scanning", None, false, None),
        IndexStatus::Reading { .. } => ("reading", None, false, None),
        IndexStatus::Building { .. } => ("building", None, false, None),
        IndexStatus::Failed => ("failed", None, false, None),
    };
    const MIB: u64 = 1 << 20;
    let bytes = config.max_file_bytes;
    let mut info = IndexInfo {
        root,
        status,
        generation,
        updating,
        server_version: env!("CARGO_PKG_VERSION"),
        build_commit: option_env!("CODESEARCH_BUILD_COMMIT")
            .filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())),
        extensions: Vec::new(),
        excluded_dirs: Vec::new(),
        exclude_patterns: Vec::new(),
        rules_truncated: false,
        max_file_mib: if bytes.is_multiple_of(MIB) {
            (bytes / MIB).into()
        } else {
            // Library callers can set a limit smaller than one MiB.
            serde_json::Number::from_f64(bytes as f64 / MIB as f64).unwrap()
        },
        coverage,
        coverage_scope: "global",
    };
    let limit = ResponseBudget::DEFAULT.text_bytes();
    let mut left = limit
        .checked_sub(wire_bytes(&info))
        .ok_or(SearchError::TooLarge)?;
    let (patterns, withheld) = config.exclude_patterns();
    info.extensions = fitting_rules(config.extensions.iter(), &mut left);
    info.excluded_dirs = fitting_rules(config.excluded_dirs.iter(), &mut left);
    info.exclude_patterns = fitting_rules(patterns.iter(), &mut left);
    info.rules_truncated = withheld
        || info.extensions.len() < config.extensions.len()
        || info.excluded_dirs.len() < config.excluded_dirs.len()
        || info.exclude_patterns.len() < patterns.len();
    debug_assert!(wire_bytes(&info) <= limit);
    Ok(info)
}

fn fitting_rules<'a>(rules: impl Iterator<Item = &'a String>, left: &mut usize) -> Vec<&'a str> {
    let mut items = Vec::new();
    for item in rules {
        if item.len() > *left {
            break;
        }
        // Remove the standalone MCP text quotes and include array separators.
        let cost = wire_bytes(item) - 2 + usize::from(!items.is_empty());
        if cost > *left {
            break;
        }
        *left -= cost;
        items.push(item.as_str());
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_directory_lists_fit_the_response_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = crate::IgnoreRules::empty();
        rules.directories = (0..100)
            .map(|n| format!("{n}-{}", "目录".repeat(16)))
            .collect();
        let config = Config::new(vec![dir.path().into()], vec![])
            .unwrap()
            .ignore_rules(rules)
            .unwrap();
        let request = InfoRequest {
            root: config.roots[0].name.clone(),
        };
        let info = run(&config, request, IndexStatus::Scanning { found: 0 }).unwrap();
        assert!(info.rules_truncated);
        let count = info.excluded_dirs.len();
        assert!((1..100).contains(&count));
        assert_eq!(info.excluded_dirs, config.excluded_dirs[..count]);
        assert!(wire_bytes(&info) <= ResponseBudget::DEFAULT.text_bytes());
    }

    #[test]
    fn unpublished_states_have_rules_but_no_snapshot_statistics() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(vec![dir.path().into()], vec![])
            .unwrap()
            .max_file_bytes(1 << 19)
            .unwrap()
            .extensions(&["a".into(), "x".repeat(4096)])
            .unwrap();
        for (status, name) in [
            (IndexStatus::Scanning { found: 3 }, "scanning"),
            (IndexStatus::Reading { done: 1, total: 3 }, "reading"),
            (IndexStatus::Building { done: 2, total: 3 }, "building"),
            (IndexStatus::Failed, "failed"),
        ] {
            let request = InfoRequest {
                root: config.roots[0].name.clone(),
            };
            let info = run(&config, request, status).unwrap();
            assert_eq!(info.status, name);
            assert_eq!(info.generation, None);
            assert_eq!(info.coverage, None);
            assert!(!info.updating);
            assert_eq!(info.max_file_mib.as_f64(), Some(0.5));
            assert_eq!(info.extensions, ["a"]);
            assert!(info.rules_truncated);
        }
    }
}
