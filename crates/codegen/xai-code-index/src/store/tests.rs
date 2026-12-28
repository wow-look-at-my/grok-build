// tests.rs holds rewrite.

use std::fs;
use std::time::{Duration, SystemTime};

use super::*;

fn names(outline: &Outline) -> Vec<&str> {
    outline.symbols.iter().map(|s| s.name.as_str()).collect()
}

/// Rewrite `path` so that its size or its time differs from the last write for sure.
fn rewrite(path: &Path, text: &str) {
    fs::write(path, text).expect("write");
    let later = SystemTime::now() + Duration::from_secs(5);
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(later))
        .expect("set file time");
}

#[test]
fn an_outline_is_parsed_once_and_again_after_the_file_changes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.rs");
    fs::write(&path, "fn first() {}\n").expect("write");
    let store = Store::default();

    let outline = store.outline(&path).expect("outline");
    assert_eq!(names(&outline), ["first"]);
    let again = store.outline(&path).expect("outline");
    assert!(Arc::ptr_eq(&outline, &again));
    assert_eq!(store.stats(), (1, 1, 1));

    rewrite(&path, "fn second() {}\n");
    let changed = store.outline(&path).expect("outline");
    assert_eq!(names(&changed), ["second"]);
    assert_eq!(store.stats(), (1, 2, 1));

    let (outline, text) = store.outline_with_text(&path).expect("outline");
    assert_eq!(names(&outline), ["second"]);
    assert_eq!(text, b"fn second() {}\n");
}

#[test]
fn a_binary_file_a_huge_file_and_a_missing_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::default();

    let binary = dir.path().join("a.rs");
    fs::write(&binary, b"fn f() {}\0\0").expect("write");
    assert!(store.outline(&binary).expect("outline").symbols.is_empty());

    let huge = dir.path().join("huge.rs");
    let len = usize::try_from(MAX_PARSE_BYTES).expect("fits") + 1;
    fs::write(&huge, "fn f() {}\n".repeat(len / 10 + 1)).expect("write");
    assert!(store.outline(&huge).expect("outline").symbols.is_empty());

    assert!(store.outline(&dir.path().join("none.rs")).is_err());
}

#[test]
fn saved_outlines_come_back_and_a_stale_one_is_parsed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir(&root).expect("mkdir");
    let cache = dir.path().join("cache/index.bin");
    let (a, b) = (root.join("a.rs"), root.join("b.go"));
    fs::write(&a, "fn alpha() {}\n").expect("write");
    fs::write(&b, "package p\nfunc Beta() {}\n").expect("write");

    let store = Store::default();
    store.outlines(&[a.clone(), b.clone()]);
    assert_eq!(store.dirty(), 2);
    assert_eq!(store.save(&root, &cache).expect("save"), 2);
    assert_eq!(store.dirty(), 0);

    let fresh = Store::default();
    assert_eq!(fresh.load(&root, &cache).expect("load"), 2);
    assert_eq!(names(&fresh.outline(&a).expect("outline")), ["alpha"]);
    // Both came from the file: nothing was parsed.
    let _ = fresh.outline(&b).expect("outline");
    assert_eq!(fresh.stats(), (2, 0, 2));

    // The file changed after the save, so its saved outline is not used.
    rewrite(&a, "fn gamma() {}\n");
    assert_eq!(names(&fresh.outline(&a).expect("outline")), ["gamma"]);
    assert_eq!(fresh.stats().1, 1);
}

#[test]
fn a_cache_file_for_another_root_or_with_other_bytes_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir(&root).expect("mkdir");
    let cache = dir.path().join("index.bin");
    fs::write(root.join("a.rs"), "fn alpha() {}\n").expect("write");
    let store = Store::default();
    store.outlines(&[root.join("a.rs")]);
    store.save(&root, &cache).expect("save");

    let other = Store::default();
    assert!(other.load(&dir.path().join("elsewhere"), &cache).is_err());
    assert_eq!(other.stats().2, 0);

    fs::write(&cache, b"not an index").expect("write");
    assert!(Store::default().load(&root, &cache).is_err());
    assert!(
        Store::default()
            .load(&root, &dir.path().join("none.bin"))
            .is_err()
    );
}

/// Files `f0.rs` to `f<count - 1>.rs`, each with one function.
fn many(root: &Path, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|n| {
            let path = root.join(format!("f{n}.rs"));
            fs::write(&path, format!("fn function_{n}() {{}}\n")).expect("write");
            path
        })
        .collect()
}

#[test]
fn a_full_store_holds_no_more_and_still_answers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = many(dir.path(), 200);
    let max = 20_000;
    let store = Store::with_max_bytes(max);
    store.warm(&paths);
    let (_, parsed, held) = store.stats();
    assert!(store.is_full());
    assert!(store.held_bytes() <= max);
    assert!(held > 0 && held < paths.len(), "{held} held");
    assert!(
        parsed < paths.len(),
        "a full store parses no file only to drop it"
    );
    for (n, path) in paths.iter().enumerate() {
        let outline = store.outline(path).expect("outline");
        assert_eq!(names(&outline), [format!("function_{n}")]);
    }
    assert!(store.held_bytes() <= max);

    store.prune(dir.path(), &[]);
    assert_eq!((store.held_bytes(), store.stats().2), (0, 0));
}

#[test]
fn a_saved_index_larger_than_the_store_is_read_up_to_the_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir(&root).expect("mkdir");
    let cache = dir.path().join("index.bin");
    let store = Store::default();
    store.warm(&many(&root, 200));
    assert_eq!(store.save(&root, &cache).expect("save"), 200);

    let small = Store::with_max_bytes(20_000);
    let loaded = small.load(&root, &cache).expect("load");
    assert_eq!(loaded, small.stats().2);
    assert!(loaded > 0 && loaded < 200, "{loaded} loaded");
    assert!(small.held_bytes() <= 20_000);
}

#[test]
fn prune_forgets_files_that_are_gone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (a, b) = (dir.path().join("a.rs"), dir.path().join("b.rs"));
    fs::write(&a, "fn a() {}\n").expect("write");
    fs::write(&b, "fn b() {}\n").expect("write");
    let store = Store::default();
    store.outlines(&[a.clone(), b]);
    store.prune(dir.path(), std::slice::from_ref(&a));
    let held: Vec<PathBuf> = store.snapshot().into_iter().map(|(p, _)| p).collect();
    assert_eq!(held, [a]);
}
