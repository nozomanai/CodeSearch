//! Exercises the real platform watcher, including save-by-rename.
use codesearch::{Config, SearchError, SearchRequest, Service};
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
    let before = svc.search(q.clone()).unwrap();
    assert!(before.has_more);
    q.cursor = before.next_cursor;
    fs::write(&source, "bravo\nbravo\nbravo").unwrap();
    until(|| hits(&svc, "bravo") == 2);
    assert_eq!(hits(&svc, "alpha"), 0);
    assert!(matches!(svc.search(q), Err(SearchError::Cursor)));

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
