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
fn a_warm_up_parses_only_what_changed_since_the_last_process() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir(&root).expect("mkdir");
    fs::write(root.join("a.rs"), "fn a() {}\n").expect("write");
    let cache = dir.path().join("index.bin");
    let saved = Index::with_cache_file(&root, Some(cache.clone()))
        .warm(&[], &root)
        .expect("warm");
    assert_eq!(saved.parsed, 1);
    let again = Index::with_cache_file(&root, Some(cache.clone()))
        .warm(&[], &root)
        .expect("warm");
    assert_eq!((again.parsed, again.held), (0, 1));

    // The table alone is enough: no outline is held, and no file is parsed again.
    fs::remove_file(&cache).expect("remove");
    let warm = || {
        Index::with_max_bytes(&root, Some(cache.clone()), 1)
            .warm(&[], &root)
            .expect("warm")
    };
    assert_eq!((warm().parsed, warm().files), (0, 1));
    fs::write(root.join("b.rs"), "fn b() {}\n").expect("write");
    let next = warm();
    assert_eq!((next.parsed, next.files), (1, 2));

    // A damaged table is written again.
    fs::write(cache.with_extension("bodies"), b"not a table").expect("write");
    assert_eq!((warm().parsed, warm().parsed), (2, 0));
}
