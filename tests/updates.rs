//! Exercises the real platform watcher, including save-by-rename.
use codesearch::{Config, IgnoreRules, IndexStatus, SearchError, SearchRequest, Service};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn until(mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            Instant::now() < end,
            "watch event was not reflected by the index"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

fn hits(svc: &Service, q: &str) -> usize {
    svc.search(SearchRequest::new(q)).unwrap().returned_matches
}

#[test]
fn indexes_legacy_text_and_rechecks_encoding_on_edits() {
    let root = tempdir().unwrap();
    let file = root.path().join("legacy.h");
    let original = b"// \xa9 Herv\xe9";
    fs::write(&file, original).unwrap();
    let svc = Service::start(Config::new(vec![root.path().into()], vec![]).unwrap()).unwrap();
    let stats = svc.wait_ready(Duration::from_secs(5)).unwrap();
    assert_eq!((stats.files, stats.coverage.lossy), (1, 0));
    let page = svc.search(SearchRequest::new("Hervé")).unwrap();
    let line = &page.files[0].matches[0];
    assert_eq!(line.text, "// © Hervé");
    assert_eq!(line.column, "// © ".len() + 1);
    assert_eq!(fs::read(&file).unwrap(), original);

    fs::write(&file, b"// \xff").unwrap();
    until(|| svc.wait_ready(Duration::ZERO).unwrap().coverage.lossy == 1);
    fs::write(&file, b"// \xc8\xc3\xcb\xfb").unwrap();
    until(|| hits(&svc, "让他") == 1);
    assert_eq!(svc.wait_ready(Duration::ZERO).unwrap().coverage.lossy, 0);
    assert_eq!(hits(&svc, "\u{fffd}"), 0);
}

#[test]
fn reports_physical_payloads_per_root_without_keeping_old_snapshots() {
    let game = tempdir().unwrap();
    let engine = tempdir().unwrap();
    let empty = tempdir().unwrap();
    fs::create_dir(game.path().join("Plugins")).unwrap();
    fs::write(game.path().join("a.cpp"), "abcabc").unwrap();
    fs::write(game.path().join("Plugins/b.h"), "x").unwrap();
    let file = engine.path().join("test.cpp");
    fs::write(&file, "xyzxyz").unwrap();
    let svc = Service::start(Config::new(
        vec![game.path().into(), empty.path().into()], vec![engine.path().into()]
    ).unwrap()).unwrap();
    let stats = svc.wait_ready(Duration::from_secs(5)).unwrap();
    let IndexStatus::Ready(report) = svc.status() else { panic!("expected ready index") };
    assert_eq!(report.roots.len(), 3);
    assert_eq!(report.roots[0].files, 2);
    assert_eq!(report.roots[0].source_bytes, 7);
    assert_eq!(report.roots[0].posting_bytes, 3 * 2);
    assert_eq!(report.roots[0].short_term_bytes, 2 * (256 + 65536));
    assert_eq!(report.roots[1].payload_bytes(), 0);
    assert_eq!(report.roots[2].files, 1);
    assert_eq!(report.payload_bytes(), stats.source_bytes + stats.posting_bytes + stats.segments * (256 + 65536));
    fs::write(&file, "abc").unwrap();
    until(|| matches!(svc.status(), IndexStatus::Ready(next)
        if next.stats.generation > stats.generation && next.roots[2].source_bytes == 3));
    // The UI's previous copy is independent of both the next publication and shutdown.
    assert_eq!(report.roots[2].source_bytes, 6);
    svc.shutdown();
    assert!(matches!(svc.status(), IndexStatus::Failed));
    assert!(matches!(svc.search(SearchRequest::new("abc")), Err(SearchError::Unavailable)));
}

#[test]
fn shutdown_during_initial_scan_is_idempotent_and_cannot_republish() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("large.cpp"), "repeated code\n".repeat(300_000)).unwrap();
    let svc = Service::start(Config::new(vec![root.path().into()], vec![]).unwrap()).unwrap();
    svc.shutdown();
    svc.shutdown();
    assert!(matches!(svc.wait_ready(Duration::ZERO), Err(SearchError::Unavailable)));
}

#[test]
fn tracks_content_create_rename_delete_and_invalidates_old_pages() {
    let root = tempdir().unwrap();
    let source = root.path().join("actor.cpp");
    fs::write(&source, "alpha\nalpha\nalpha").unwrap();
    let config = Config::new(vec![root.path().into()], vec![])
        .unwrap()
        .jobs(2)
        .unwrap();
    let svc = Service::start(config).unwrap();
    assert!(svc.wait_ready(Duration::from_secs(5)).unwrap().watching);
    let mut q = SearchRequest::new("alpha");
    q.limit = 2;
    let before = svc.search(q.clone()).unwrap();
    assert!(before.has_more);
    let mut pinned = q.clone();
    pinned.root = Some(before.files[0].root.clone());
    pinned.file = Some(before.files[0].path.clone());
    pinned.start_line = Some(1);
    pinned.end_line = Some(3);
    pinned.expected_generation = Some(before.generation);
    pinned.cursor = svc.search(pinned.clone()).unwrap().next_cursor;
    assert!(pinned.cursor.is_some());
    q.cursor = before.next_cursor;
    fs::write(&source, "bravo\nbravo\nbravo").unwrap();
    until(|| hits(&svc, "bravo") == 3);
    assert_eq!(hits(&svc, "alpha"), 0);
    assert!(matches!(svc.search(q), Err(SearchError::Cursor)));
    assert!(matches!(
        svc.search(pinned),
        Err(SearchError::StaleGeneration)
    ));

    let added = root.path().join("new.h");
    fs::write(&added, "newglob").unwrap();
    until(|| hits(&svc, "newglob") == 1);
    let renamed = root.path().join("renamed.hpp");
    fs::rename(&added, &renamed).unwrap();
    until(|| {
        svc.search(SearchRequest::new("newglob"))
            .unwrap()
            .files
            .first()
            .is_some_and(|f| f.path == "renamed.hpp")
    });
    assert_eq!(hits(&svc, "newglob"), 1);

    let temporary = root.path().join("new.tmp");
    fs::write(&temporary, "after_atomic").unwrap();
    fs::rename(&temporary, &renamed).unwrap();
    until(|| hits(&svc, "after_atomic") == 1);
    assert_eq!(hits(&svc, "newglob"), 0);
    fs::remove_file(&renamed).unwrap();
    until(|| hits(&svc, "after_atomic") == 0);
    assert_eq!(svc.wait_ready(Duration::ZERO).unwrap().files, 1);
}

#[test]
fn case_only_renames_keep_one_current_spelling() {
    let root = tempdir().unwrap();
    let before = root.path().join("Module");
    let after = root.path().join("module");
    fs::create_dir(&before).unwrap();
    fs::write(before.join("File.cpp"), "CaseMarker").unwrap();
    let svc = Service::start(Config::new(vec![root.path().into()], vec![]).unwrap()).unwrap();
    svc.wait_ready(Duration::from_secs(5)).unwrap();
    let paths = || {
        svc.search(SearchRequest::new("CaseMarker"))
            .unwrap()
            .files
            .into_iter()
            .map(|file| file.path)
            .collect::<Vec<_>>()
    };
    fs::rename(&before, &after).unwrap();
    until(|| paths().iter().any(|p| p == "module/File.cpp"));
    assert_eq!(paths(), ["module/File.cpp"]);
    fs::rename(after.join("File.cpp"), after.join("file.cpp")).unwrap();
    until(|| paths().iter().any(|p| p == "module/file.cpp"));
    assert_eq!(paths(), ["module/file.cpp"]);
}

#[test]
fn watcher_tracks_moves_across_default_and_custom_ignore_rules() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let source = root.join("Source");
    fs::create_dir(&source).unwrap();
    let header = source.join("Actor.h");
    fs::write(&header, "TrackedHeader").unwrap();
    let mut rules = IgnoreRules::default();
    rules.directories.push("Local Cache".into());
    rules.patterns.push("Source/Private".into());
    let config = Config::new(vec![root.into()], vec![]).unwrap().ignore_rules(rules).unwrap();
    let svc = Service::start(config).unwrap();
    assert_eq!(svc.wait_ready(Duration::from_secs(5)).unwrap().files, 1);

    for name in ["Content", "thirdparty", "Local Cache", "Private"] {
        let dir = source.join(name);
        fs::create_dir(&dir).unwrap();
        let hidden = dir.join("Actor.h");
        fs::rename(&header, &hidden).unwrap();
        until(|| hits(&svc, "TrackedHeader") == 0);
        fs::write(dir.join("Later.cpp"), "NotIndexed").unwrap();
        fs::rename(&hidden, &header).unwrap();
        until(|| hits(&svc, "TrackedHeader") == 1);
        assert_eq!(hits(&svc, "NotIndexed"), 0);
    }
    let generated = source.join("Actor.generated.h");
    fs::rename(&header, &generated).unwrap();
    until(|| hits(&svc, "TrackedHeader") == 0);
    fs::rename(&generated, &header).unwrap();
    until(|| hits(&svc, "TrackedHeader") == 1);
}

#[test]
fn reconciles_moved_directories_and_applies_exclusions_to_new_files() {
    let parent = tempdir().unwrap();
    let root = parent.path().join("game");
    let pending = parent.path().join("pending");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&pending).unwrap();
    fs::write(pending.join("代码.cpp"), "移动目录").unwrap();
    let svc = Service::start(
        Config::new(vec![root.clone()], vec![])
            .unwrap()
            .jobs(2)
            .unwrap(),
    )
    .unwrap();
    svc.wait_ready(Duration::from_secs(5)).unwrap();

    let ignored = root.join("Intermediate");
    fs::create_dir(&ignored).unwrap();
    fs::write(ignored.join("generated.h"), "do_not_index").unwrap();
    fs::rename(&pending, root.join("Source")).unwrap();
    until(|| hits(&svc, "移动目录") == 1);
    assert_eq!(hits(&svc, "do_not_index"), 0);
    fs::rename(root.join("Source"), &pending).unwrap();
    until(|| hits(&svc, "移动目录") == 0);
    assert_eq!(svc.wait_ready(Duration::ZERO).unwrap().files, 0);
}
