//! Git status helpers (compute dirty paths).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use dashmap::DashSet;
use gix::bstr::BString;
use gix::status::index_worktree::Item;
use gix_status::index_as_worktree::{Change, EntryStatus};

use crate::copy::DirtyFilesReport;

/// Result of scanning for modified files, including both paths and counts by category.
pub(crate) struct ModifiedFilesResult {
    /// Set of all relative paths that are modified/untracked/deleted.
    pub paths: DashSet<PathBuf>,
    /// Categorized counts of dirty files.
    pub report: DirtyFilesReport,
}

/// Index-vs-worktree changes via `gix` (blocking). Does not expose porcelain
/// `XY` staged-vs-worktree status; `sync::WorktreeSync` uses the CLI parser.
pub(crate) fn get_modified_files(source: &Path) -> Result<ModifiedFilesResult> {
    let repo = gix::discover(source).context("failed to discover git repository")?;
    let modified: DashSet<PathBuf> = DashSet::new();

    // Guard against empty index files — gix-index panics when the file
    // is 0 bytes because it tries to slice the trailing hash from an
    // empty mmap (integer underflow in the slice range).
    let index_path = repo.git_dir().join("index");
    if index_path.metadata().map_or(true, |m| m.len() == 0) {
        tracing::debug!(
            path = %source.display(),
            "index file is empty or missing, returning empty modified set"
        );
        return Ok(ModifiedFilesResult {
            paths: modified,
            report: DirtyFilesReport {
                modified_files: 0,
                untracked_files: 0,
                deleted_files: 0,
            },
        });
    }

    let mut modified_count = 0u64;
    let mut untracked_count = 0u64;
    let mut deleted_count = 0u64;

    // Cap produce workers: gix-features spawn-EAGAIN aborts under panic=abort.
    // The nested scan of a submodule takes no thread limit, so it is off.
    // `submodule_dirtiness` reads the submodules below.
    let status = xai_gix_status::with_budgeted_thread_limit(repo.status(gix::progress::Discard)?)
        .index_worktree_submodules(None::<gix::status::Submodule>);
    let iter = status.into_index_worktree_iter(Vec::<BString>::new())?;

    for item_result in iter {
        let item = item_result?;

        let path = match &item {
            Item::Modification {
                rela_path, status, ..
            } => {
                // Check if it's a deletion (file exists in index but not in worktree)
                match status {
                    EntryStatus::Change(Change::Removed) => deleted_count += 1,
                    _ => modified_count += 1,
                }
                rela_path.to_string()
            }
            Item::DirectoryContents { entry, .. } => {
                // DirectoryContents = untracked files from directory walk
                untracked_count += 1;
                entry.rela_path.to_string()
            }
            Item::Rewrite { dirwalk_entry, .. } => {
                // Rewrite = file was renamed (tracked as modified)
                modified_count += 1;
                dirwalk_entry.rela_path.to_string()
            }
        };

        modified.insert(PathBuf::from(path));
    }

    for (path, dirty) in xai_gix_status::submodule_dirtiness(&repo)? {
        if dirty.map_err(|e| anyhow::anyhow!("read the status of submodule {path}: {e}"))? {
            modified_count += 1;
            modified.insert(PathBuf::from(path.to_string()));
        }
    }

    tracing::info!(
        count = modified.len(),
        modified = modified_count,
        untracked = untracked_count,
        deleted = deleted_count,
        "found modified files"
    );

    Ok(ModifiedFilesResult {
        paths: modified,
        report: DirtyFilesReport {
            modified_files: modified_count,
            untracked_files: untracked_count,
            deleted_files: deleted_count,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_test_utils::git::run_git;

    #[test]
    fn a_dirty_submodule_is_a_modified_path() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let root = tmp.path().join("root");
        for dir in [&source, &root] {
            std::fs::create_dir_all(dir).unwrap();
            run_git(dir, &["init"]);
            std::fs::write(dir.join("a.txt"), "one\n").unwrap();
            run_git(dir, &["add", "."]);
            run_git(dir, &["commit", "-m", "seed"]);
        }
        let url = source.to_str().unwrap();
        run_git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                url,
                "sub",
            ],
        );
        run_git(&root, &["commit", "-m", "sub"]);

        let clean = get_modified_files(&root).unwrap();
        assert!(!clean.paths.contains(Path::new("sub")));
        assert_eq!(clean.report.modified_files, 0);

        std::fs::write(root.join("sub/a.txt"), "one\ntwo\n").unwrap();
        let dirty = get_modified_files(&root).unwrap();
        assert!(dirty.paths.contains(Path::new("sub")));
        assert_eq!(dirty.report.modified_files, 1);
    }
}
