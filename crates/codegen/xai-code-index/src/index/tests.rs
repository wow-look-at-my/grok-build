use std::fs;

use super::*;

#[test]
fn only_a_few_workspaces_keep_an_index() {
    let dirs: Vec<_> = (0..=MAX_INDEXES)
        .map(|_| {
            let dir = tempfile::tempdir().expect("tempdir");
            fs::create_dir(dir.path().join(".git")).expect("git dir");
            dir
        })
        .collect();
    let first = Arc::downgrade(&Index::open(dirs[0].path()));
    assert!(first.upgrade().is_some(), "the registry holds it");
    for dir in &dirs[1..] {
        let _ = Index::open(dir.path());
    }
    assert!(
        first.upgrade().is_none(),
        "the index opened longest ago must free its outlines"
    );
    assert!(Index::is_open(dirs[MAX_INDEXES].path()));
}

#[test]
fn a_warm_up_reads_the_saved_outlines_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir(&root).expect("mkdir");
    fs::write(root.join("a.rs"), "fn a() {}\n").expect("write");
    let cache = dir.path().join("index.bin");
    let saved = Index::with_cache_file(&root, Some(cache.clone()))
        .warm(&[], &root)
        .expect("warm");
    assert_eq!(saved.parsed, 1);
    let again = Index::with_cache_file(&root, Some(cache))
        .warm(&[], &root)
        .expect("warm");
    assert_eq!((again.parsed, again.held), (0, 1));
}
