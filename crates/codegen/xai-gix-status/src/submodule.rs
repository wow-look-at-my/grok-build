//! Submodule dirtiness with the status thread budget.

use gix::bstr::BString;
use gix::submodule::config::Ignore;

/// The error of one submodule read.
pub type Error = Box<dyn std::error::Error + Send + Sync + 'static>;

/// A submodule in a submodule in a submodule, and so on, is read to this depth.
const MAX_DEPTH: usize = 8;

/// Each submodule of `repo` that the index holds, with its dirtiness.
/// The answer is the one the built-in gix submodule status gives with its default mode.
/// One submodule is read at a time, each with [`crate::compute_gix_status_thread_limit`] workers.
pub fn submodule_dirtiness(
    repo: &gix::Repository,
) -> Result<Vec<(BString, Result<bool, Error>)>, gix::submodule::modules::Error> {
    let thread_limit = crate::compute_gix_status_thread_limit();
    let Some(submodules) = repo.submodules()? else {
        return Ok(Vec::new());
    };
    Ok(submodules
        .filter_map(|sm| {
            let path = sm.path().ok()?.into_owned();
            Some((path, is_dirty(repo, &sm, thread_limit, MAX_DEPTH)))
        })
        .collect())
}

fn is_dirty(
    repo: &gix::Repository,
    sm: &gix::Submodule<'_>,
    thread_limit: usize,
    depth: usize,
) -> Result<bool, Error> {
    // The status scan asks only for a gitlink entry of the index.
    if sm.index_id()?.is_none() {
        return Ok(false);
    }
    // `diff.ignoreSubmodules` wins over the submodule's own `ignore` value.
    let global = repo
        .config_snapshot()
        .string("diff.ignoreSubmodules")
        .and_then(|value| {
            gix::config::tree::Diff::IGNORE_SUBMODULES
                .try_into_ignore(value)
                .ok()
        });
    let ignore = match global {
        Some(ignore) => ignore,
        None => sm.ignore()?.unwrap_or_default(),
    };
    let status = sm.status_opts(ignore, true, &mut |platform| {
        platform
            .index_worktree_submodules(None::<gix::status::Submodule>)
            .index_worktree_options_mut(|opts| opts.thread_limit = Some(thread_limit))
    })?;
    match status.is_dirty() {
        Some(true) => return Ok(true),
        Some(false) => {}
        None => return Ok(false),
    }
    // The scan above did not read the submodules of this submodule.
    if status.changes.is_none() || ignore == Ignore::All || depth == 0 {
        return Ok(false);
    }
    let Some(sm_repo) = sm.open()? else {
        return Ok(false);
    };
    let Some(nested) = sm_repo.submodules()? else {
        return Ok(false);
    };
    for nested_sm in nested {
        if is_dirty(&sm_repo, &nested_sm, thread_limit, depth - 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use xai_test_utils::git::run_git;

    fn repo_with_file(root: &Path) {
        std::fs::create_dir_all(root).unwrap();
        run_git(root, &["init"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "seed"]);
    }

    fn add_submodule(root: &Path, source: &Path, name: &str) {
        let url = source.to_str().unwrap();
        run_git(
            root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                url,
                name,
            ],
        );
        run_git(root, &["commit", "-m", name]);
    }

    /// `outer` holds the submodule `inner`, and `inner` has an edited file.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        repo_with_file(&source);
        let nested_source = tmp.path().join("nested-source");
        repo_with_file(&nested_source);
        add_submodule(&nested_source, &source, "inner");

        let root = tmp.path().join("root");
        repo_with_file(&root);
        for name in ["clean", "edited", "untracked", "moved"] {
            add_submodule(&root, &source, name);
        }
        add_submodule(&root, &nested_source, "outer");
        run_git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--recursive",
            ],
        );

        std::fs::write(root.join("edited/a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("untracked/new.txt"), "x\n").unwrap();
        std::fs::write(root.join("moved/b.txt"), "b\n").unwrap();
        run_git(&root.join("moved"), &["add", "."]);
        run_git(&root.join("moved"), &["commit", "-m", "moved"]);
        std::fs::write(root.join("outer/inner/a.txt"), "one\ntwo\n").unwrap();
        (tmp, root)
    }

    fn budgeted(root: &Path) -> BTreeSet<String> {
        let repo = gix::open(root).unwrap();
        submodule_dirtiness(&repo)
            .unwrap()
            .into_iter()
            .filter_map(|(path, dirty)| dirty.unwrap().then(|| path.to_string()))
            .collect()
    }

    /// The submodules the gix status scan reports with its own nested scans.
    fn builtin(root: &Path) -> BTreeSet<String> {
        use gix::status::index_worktree::Item;
        use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
        let repo = gix::open(root).unwrap();
        repo.status(gix::progress::Discard)
            .unwrap()
            .into_index_worktree_iter(Vec::<BString>::new())
            .unwrap()
            .filter_map(|item| match item.unwrap() {
                Item::Modification {
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(_)),
                    ..
                } => Some(rela_path.to_string()),
                _ => None,
            })
            .collect()
    }

    /// [`builtin`], for a scan that takes the literal pathspec `spec`.
    fn builtin_in(root: &Path, spec: &str) -> BTreeSet<String> {
        use gix::status::index_worktree::Item;
        use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
        let repo = gix::open(root).unwrap();
        repo.status(gix::progress::Discard)
            .unwrap()
            .into_index_worktree_iter(vec![BString::from(format!(":(top,literal){spec}"))])
            .unwrap()
            .filter_map(|item| match item.unwrap() {
                Item::Modification {
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(_)),
                    ..
                } => Some(rela_path.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pathspec_takes_a_submodule_at_or_below_it() {
        let (_tmp, root) = fixture();
        assert_eq!(builtin_in(&root, "edited"), names(&["edited"]));
        assert_eq!(builtin_in(&root, "edited/a.txt"), BTreeSet::new());
        assert_eq!(builtin_in(&root, "a.txt"), BTreeSet::new());
    }

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn each_kind_of_dirty_submodule_is_found() {
        let (_tmp, root) = fixture();
        assert_eq!(
            budgeted(&root),
            names(&["edited", "moved", "outer", "untracked"])
        );
    }

    #[test]
    fn the_answer_matches_the_built_in_submodule_status() {
        let (_tmp, root) = fixture();
        assert_eq!(budgeted(&root), builtin(&root));

        run_git(
            &root,
            &["config", "submodule.untracked.ignore", "untracked"],
        );
        run_git(&root, &["config", "submodule.edited.ignore", "dirty"]);
        assert_eq!(budgeted(&root), names(&["moved", "outer"]));
        assert_eq!(budgeted(&root), builtin(&root));

        run_git(&root, &["config", "diff.ignoreSubmodules", "all"]);
        assert_eq!(budgeted(&root), BTreeSet::new());
        assert_eq!(budgeted(&root), builtin(&root));
    }

    #[test]
    fn a_scan_with_submodules_off_reports_no_submodule() {
        use gix::status::index_worktree::Item;
        let (_tmp, root) = fixture();
        let repo = gix::open(&root).unwrap();
        let reported: Vec<String> = repo
            .status(gix::progress::Discard)
            .unwrap()
            .index_worktree_submodules(None::<gix::status::Submodule>)
            .into_index_worktree_iter(Vec::<BString>::new())
            .unwrap()
            .filter_map(|item| match item.unwrap() {
                Item::Modification { rela_path, .. } => Some(rela_path.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(reported, Vec::<String>::new());
    }

    #[test]
    fn a_repository_with_no_submodule_reports_none() {
        let tmp = tempfile::tempdir().unwrap();
        repo_with_file(tmp.path());
        assert_eq!(budgeted(tmp.path()), BTreeSet::new());
    }
}
