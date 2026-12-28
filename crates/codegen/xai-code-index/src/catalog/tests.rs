// tests.rs holds names.

use std::fs;
use std::time::{Duration, SystemTime};

use super::*;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("mkdir");
    fs::write(full, text).expect("write");
}

/// The files of `list` below `root`, with `/` separators.
fn names(list: &FileList, root: &Path) -> Vec<String> {
    list.files
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // The walker reads `.gitignore` only inside a repository.
    fs::create_dir(root.join(".git")).expect("git dir");
    write(root, ".gitignore", "target/\n*.log\n");
    write(root, "src/main.rs", "fn main() {}\n");
    write(root, "src/lib.rs", "pub fn lib() {}\n");
    write(root, "README.md", "# readme\n");
    write(root, "target/out.rs", "ignored\n");
    write(root, "debug.log", "ignored\n");
    write(root, ".hidden/secret.rs", "hidden\n");
    dir
}

/// Make every directory under `root` look unchanged for a while, so the settle window has passed.
fn settle(root: &Path) {
    let old = SystemTime::now() - Duration::from_secs(60);
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read dir").flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push(entry.path());
            }
        }
        fs::File::open(&dir)
            .and_then(|f| f.set_modified(old))
            .expect("set directory time");
    }
}

#[test]
fn the_walk_skips_what_ripgrep_skips() {
    let dir = repo();
    let catalog = Catalog::default();
    let (list, cached) = catalog.list(&WalkSpec::new(dir.path())).expect("list");
    assert!(!cached);
    assert_eq!(
        names(&list, dir.path()),
        ["README.md", "src/lib.rs", "src/main.rs"]
    );
    assert!(list.errors.is_empty());
}

#[test]
fn globs_types_and_one_file_narrow_the_list() {
    let dir = repo();
    let catalog = Catalog::default();
    let mut spec = WalkSpec::new(dir.path());
    spec.globs = vec!["*.rs".to_owned(), "!**/lib.rs".to_owned()];
    let (list, _) = catalog.list(&spec).expect("list");
    assert_eq!(names(&list, dir.path()), ["src/main.rs"]);

    let mut spec = WalkSpec::new(dir.path());
    spec.file_type = Some("md".to_owned());
    let (list, _) = catalog.list(&spec).expect("list");
    assert_eq!(names(&list, dir.path()), ["README.md"]);

    // A file named as the root is listed even when an ignore rule covers it.
    let (list, _) = catalog
        .list(&WalkSpec::new(dir.path().join("debug.log")))
        .expect("list");
    assert_eq!(list.files, [dir.path().join("debug.log")]);

    let mut spec = WalkSpec::new(dir.path());
    spec.globs = vec!["[".to_owned()];
    assert!(matches!(catalog.list(&spec), Err(WalkError::Invalid(_))));
    let mut spec = WalkSpec::new(dir.path());
    spec.file_type = Some("no-such-type".to_owned());
    assert!(matches!(catalog.list(&spec), Err(WalkError::Invalid(_))));
}

#[test]
fn a_size_limit_leaves_out_large_walked_files() {
    let dir = repo();
    write(dir.path(), "src/big.rs", &"x".repeat(5000));
    let mut spec = WalkSpec::new(dir.path());
    spec.max_file_bytes = Some(1000);
    let (list, _) = Catalog::default().list(&spec).expect("list");
    assert_eq!(
        names(&list, dir.path()),
        ["README.md", "src/lib.rs", "src/main.rs"]
    );
}

#[cfg(unix)]
#[test]
fn a_list_is_kept_until_a_directory_changes() {
    let dir = repo();
    settle(dir.path());
    let catalog = Catalog::default();
    let spec = WalkSpec::new(dir.path());
    let (first, cached) = catalog.list(&spec).expect("list");
    assert!(!cached);
    let (second, cached) = catalog.list(&spec).expect("list");
    assert!(cached, "nothing changed, so the kept list answers");
    assert!(Arc::ptr_eq(&first, &second));

    // A new file changes its directory, and the next call walks again and sees it.
    write(dir.path(), "src/new.rs", "fn new() {}\n");
    let (third, cached) = catalog.list(&spec).expect("list");
    assert!(!cached);
    assert_eq!(
        names(&third, dir.path()),
        ["README.md", "src/lib.rs", "src/main.rs", "src/new.rs"]
    );

    // A removed file does the same.
    settle(dir.path());
    let _ = catalog.list(&spec).expect("list");
    fs::remove_file(dir.path().join("src/lib.rs")).expect("remove");
    let (fourth, cached) = catalog.list(&spec).expect("list");
    assert!(!cached);
    assert_eq!(
        names(&fourth, dir.path()),
        ["README.md", "src/main.rs", "src/new.rs"]
    );
}

#[test]
fn the_kept_lists_stay_under_their_memory_limit() {
    let dir = repo();
    let one = Catalog::default()
        .list(&WalkSpec::new(dir.path()))
        .expect("list")
        .0
        .heap_bytes();
    let catalog = Catalog::with_limits(one * 3, MAX_FILES);
    for n in 0..20 {
        let mut spec = WalkSpec::new(dir.path());
        // Each spec is new and names the same files.
        spec.globs = vec![format!("!none-{n}")];
        let _ = catalog.list(&spec).expect("list");
        assert!(catalog.lists.lock().bytes() <= one * 3);
    }
    assert_eq!(catalog.lists.lock().kept.len(), 3);

    let catalog = Catalog::with_limits(one - 1, MAX_FILES);
    let (list, _) = catalog.list(&WalkSpec::new(dir.path())).expect("list");
    assert_eq!(
        list.files.len(),
        3,
        "a list too large to keep still answers"
    );
    assert!(catalog.lists.lock().kept.is_empty());
}

#[test]
fn a_tree_with_too_many_files_is_an_error_and_is_not_walked_again() {
    let dir = repo();
    let catalog = Catalog::with_limits(MAX_LISTS_BYTES, 2);
    let spec = WalkSpec::new(dir.path());
    let error = catalog.list(&spec).expect_err("too many files");
    assert!(matches!(error, WalkError::TooManyFiles { limit: 2, .. }));
    assert!(error.to_string().contains("Name a smaller folder"));
    assert!(catalog.lists.lock().refused.contains_key(&spec));
    assert_eq!(catalog.list(&spec).expect_err("still refused"), error);
}

#[cfg(unix)]
#[test]
fn an_edited_ignore_file_makes_a_new_walk() {
    let dir = repo();
    settle(dir.path());
    let catalog = Catalog::default();
    let spec = WalkSpec::new(dir.path());
    let _ = catalog.list(&spec).expect("list");
    // Editing a file in place leaves its directory's time alone, so the ignore file itself is checked.
    fs::write(dir.path().join(".gitignore"), "target/\n*.log\n*.md\n").expect("write");
    settle(dir.path());
    let (list, cached) = catalog.list(&spec).expect("list");
    assert!(!cached);
    assert_eq!(names(&list, dir.path()), ["src/lib.rs", "src/main.rs"]);
}

#[cfg(unix)]
#[test]
fn an_unchanged_change_count_skips_the_directory_check() {
    let dir = repo();
    let catalog = Catalog::default();
    let count = Arc::new(std::sync::atomic::AtomicU64::new(7));
    let source = Arc::clone(&count);
    catalog.set_change_source(Arc::new(move || {
        Some(source.load(std::sync::atomic::Ordering::Relaxed))
    }));
    let spec = WalkSpec::new(dir.path());
    let _ = catalog.list(&spec).expect("list");
    // The directories were written, so only the count can vouch for the kept list.
    let (_, cached) = catalog.list(&spec).expect("list");
    assert!(cached);
    count.store(8, std::sync::atomic::Ordering::Relaxed);
    let (_, cached) = catalog.list(&spec).expect("list");
    assert!(
        !cached,
        "the count moved and the directories are too new to trust"
    );
}
