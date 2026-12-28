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

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

#[test]
fn an_index_leaves_out_the_other_checkouts_below_its_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(&root.join("own.rs"), "fn own() {}\n");
    write(&root.join("clone/.git/HEAD"), "ref: x\n");
    write(&root.join("clone/a.rs"), "fn a() {}\n");
    write(
        &root.join("deep/worktree/.git"),
        "gitdir: /r/.git/worktrees/w\n",
    );
    write(&root.join("deep/worktree/b.rs"), "fn b() {}\n");
    write(
        &root.join("module/.git"),
        "gitdir: ../.git/modules/module\n",
    );
    write(&root.join("module/c.rs"), "fn c() {}\n");
    for is_repository in [false, true] {
        if is_repository {
            write(&root.join(".git/HEAD"), "ref: x\n");
        }
        let report = Index::with_cache_file(root, None)
            .warm(&[], root)
            .expect("warm");
        assert_eq!(report.files, 2, "own.rs and the submodule");
        let mut others = report.other_checkouts;
        others.sort();
        assert_eq!(others, [root.join("clone"), root.join("deep/worktree")]);
    }
}

#[test]
fn a_folder_that_is_no_repository_is_walked_up_to_a_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    for n in 0..20 {
        write(&dir.path().join(format!("f{n}.rs")), "fn f() {}\n");
    }
    let spec = WalkSpec::new(dir.path());
    let seen = std::sync::atomic::AtomicUsize::new(0);
    let visit = |_: &Path| {
        seen.fetch_add(1, Ordering::Relaxed);
    };
    let error = each_file(&spec, 2, Some(5), &visit).expect_err("too many files");
    assert!(matches!(error, WalkError::TooManyFiles { limit: 5, .. }));
    assert!(seen.load(Ordering::Relaxed) <= 5);
    assert!(each_file(&spec, 2, Some(50), &visit).is_ok());
}

#[test]
fn a_file_belongs_to_the_index_of_its_own_repository() {
    let drive = tempfile::tempdir().expect("tempdir");
    let cwd = drive.path();
    write(&cwd.join("repo/.git/HEAD"), "ref: x\n");
    write(&cwd.join("repo/src/a.rs"), "fn a() {}\n");
    write(&cwd.join("loose.rs"), "fn b() {}\n");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    write(&elsewhere.path().join("script.mjs"), "let x = 1;\n");

    let root = |file: &Path| Index::open_for_file(file, cwd).map(|i| i.root().to_path_buf());
    let real = |path: &Path| dunce::canonicalize(path).expect("a path");
    assert_eq!(
        root(&cwd.join("repo/src/a.rs")),
        Some(real(&cwd.join("repo")))
    );
    assert_eq!(root(&cwd.join("loose.rs")), Some(real(cwd)));
    assert_eq!(root(&elsewhere.path().join("script.mjs")), None);
}

#[test]
fn old_cache_files_are_removed_and_new_ones_stay() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (old, new) = (dir.path().join("old.bin"), dir.path().join("new.bin"));
    write(&old, "x");
    write(&new, "x");
    let long_ago = std::time::SystemTime::now() - 2 * MAX_CACHE_AGE;
    fs::File::options()
        .write(true)
        .open(&old)
        .and_then(|f| f.set_modified(long_ago))
        .expect("set file time");
    remove_old_files(dir.path(), MAX_CACHE_AGE);
    assert!(!old.exists() && new.exists());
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
