//! Manual end-to-end timing with the native watcher. Only the temporary
//! project is written, even when a background engine root is supplied.
use codesearch::{Config, SearchRequest, Service};
use std::{
    env, fs, thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[test]
#[ignore = "manual watcher benchmark, run in release mode"]
fn save_to_search() {
    let temp = tempdir().unwrap();
    let game = temp.path().join("Game");
    let dir = game.join("Source");
    fs::create_dir_all(&dir).unwrap();
    let text = include_str!("../src/search/mod.rs");
    for i in 0..768 {
        fs::write(dir.join(format!("File{i:03}.rs")), text).unwrap();
    }
    let engines = env::var_os("CODESEARCH_BENCH_ENGINE")
        .map(Into::into)
        .into_iter()
        .collect();
    let svc = Service::start(Config::new(vec![game], engines).unwrap()).unwrap();
    let stats = svc.wait_ready(Duration::from_secs(120)).unwrap();
    eprintln!("{} files, {} segments", stats.files, stats.segments);

    let file = dir.join("File384.rs");
    for mode in ["overwrite", "replace", "move-dir"] {
        let mut times = Vec::new();
        for i in 0..10 {
            let marker = format!("WatcherBench_{mode}_{i}");
            let content = format!("// {marker}\n{text}");
            let staged = dir.join("save.tmp");
            let incoming = temp.path().join("Incoming");
            if mode == "replace" {
                fs::write(&staged, &content).unwrap();
            } else if mode == "move-dir" {
                fs::create_dir(&incoming).unwrap();
                fs::write(incoming.join("new.rs"), &content).unwrap();
            }
            let started = Instant::now();
            match mode {
                "overwrite" => fs::write(&file, content).unwrap(),
                "replace" => fs::rename(staged, &file).unwrap(),
                _ => fs::rename(incoming, dir.join(format!("Added{i}"))).unwrap(),
            }
            let mut request = SearchRequest::new(marker);
            request.root = Some("Game".into());
            while svc.search(request.clone()).unwrap().returned_matches == 0 {
                assert!(started.elapsed() < Duration::from_secs(30));
                thread::sleep(Duration::from_millis(1));
            }
            times.push(started.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        eprintln!(
            "{mode} median {:.1} ms, all {times:.1?}",
            (times[4] + times[5]) / 2.
        );
    }
    svc.shutdown();
}
