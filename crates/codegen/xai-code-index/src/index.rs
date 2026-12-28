//! One index for each workspace root, shared by every caller in the process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::catalog::{Catalog, ChangeSource, WalkError, WalkSpec, each_file};
use crate::store::{MAX_HELD_BYTES, MAX_PARSE_BYTES, Store};

/// Save after this many outlines were parsed and not saved.
const SAVE_AFTER: usize = 64;

/// How many workspaces keep their index. The one opened longest ago goes first.
const MAX_INDEXES: usize = 4;

/// A folder that is no repository can be a whole drive. Its warm-up stops after this many files and folders.
const MAX_LOOSE_ENTRIES: usize = 50_000;

/// A cache file that nobody wrote for this long is removed.
const MAX_CACHE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The one used last is at the end.
static REGISTRY: Mutex<Vec<Arc<Index>>> = Mutex::new(Vec::new());

pub struct Index {
    root: PathBuf,
    pub catalog: Catalog,
    pub store: Store,
    cache_file: Option<PathBuf>,
    loaded: OnceLock<()>,
    /// The `excludes` and the `glob_base` of the last warm-up.
    walked: Mutex<Option<(Vec<String>, PathBuf)>>,
    saving: AtomicBool,
    warming: AtomicBool,
    warmed: AtomicBool,
}

/// What one warm-up did.
#[derive(Debug, Clone)]
pub struct WarmReport {
    /// Clones and worktrees below the root. Each is a workspace of its own, so its files are not in this index.
    pub other_checkouts: Vec<PathBuf>,
    pub files: usize,
    pub functions: usize,
    pub parsed: usize,
    /// How many outlines are held, and about how much memory they take.
    pub held: usize,
    pub held_bytes: usize,
    pub elapsed: Duration,
}

/// The nearest directory at or above `dir` that holds a `.git`. `dir` itself when there is none.
#[must_use]
pub fn workspace_root(dir: &Path) -> PathBuf {
    let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors()
        .find(|a| a.join(".git").exists())
        .map_or_else(|| dir.clone(), Path::to_path_buf)
}

/// Remove the files of `dir` that are older than `max_age`. A workspace that comes back is parsed again.
fn remove_old_files(dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_old = entry.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > max_age))
        });
        if is_old && let Err(error) = std::fs::remove_file(entry.path()) {
            tracing::debug!(%error, file = %entry.path().display(), "old code index file stays");
        }
    }
}

fn cache_file_for(root: &Path) -> PathBuf {
    let hash = blake3::hash(root.to_string_lossy().as_bytes()).to_hex();
    let name: String = hash.chars().take(20).collect();
    xai_dirs::grok_home()
        .join("cache")
        .join("code-index")
        .join(format!("{name}.bin"))
}

impl Index {
    /// The index of the workspace that holds `dir`. Every call for one workspace returns the same index.
    /// No file is read here.
    pub fn open(dir: &Path) -> Arc<Index> {
        let root = workspace_root(dir);
        let mut registry = REGISTRY.lock();
        let index = match registry.iter().position(|index| index.root == root) {
            Some(at) => registry.remove(at),
            None => Index::with_cache_file(&root, Some(cache_file_for(&root))),
        };
        registry.push(Arc::clone(&index));
        let oldest = (registry.len() > MAX_INDEXES).then(|| registry.remove(0));
        drop(registry);
        // The last holder frees the outlines, which is slow, so the lock is open again here.
        drop(oldest);
        index
    }

    /// The index that holds `file`: the one of its own repository, wherever the session works.
    /// A file in no repository belongs to `cwd` when it is below it, and to no index otherwise.
    pub fn open_for_file(file: &Path, cwd: &Path) -> Option<Arc<Index>> {
        let dir = file.parent()?;
        if workspace_root(dir).join(".git").exists() {
            return Some(Index::open(dir));
        }
        let real = |path: &Path| dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        real(dir).starts_with(real(cwd)).then(|| Index::open(cwd))
    }

    /// True when the workspace that holds `dir` has an index in this process.
    #[must_use]
    pub fn is_open(dir: &Path) -> bool {
        let root = workspace_root(dir);
        REGISTRY.lock().iter().any(|index| index.root == root)
    }

    /// An index outside the registry. With `cache_file`, its outlines are read from and saved to that file.
    pub fn with_cache_file(root: &Path, cache_file: Option<PathBuf>) -> Arc<Index> {
        Index::with_max_bytes(root, cache_file, MAX_HELD_BYTES)
    }

    /// As [`Index::with_cache_file`], with outlines that take at most about `max_bytes` of memory.
    pub(crate) fn with_max_bytes(
        root: &Path,
        cache_file: Option<PathBuf>,
        max_bytes: usize,
    ) -> Arc<Index> {
        Arc::new(Index {
            root: root.to_path_buf(),
            catalog: Catalog::default(),
            store: Store::with_max_bytes(max_bytes),
            cache_file,
            loaded: OnceLock::new(),
            walked: Mutex::new(None),
            saving: AtomicBool::new(false),
            warming: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Tell the index how to learn that the tree changed.
    pub fn set_change_source(&self, source: ChangeSource) {
        self.catalog.set_change_source(source);
    }

    /// Read the saved outlines. Returns at once after the first call.
    pub fn load_saved(&self) {
        self.loaded.get_or_init(|| {
            let Some(file) = self.cache_file.as_deref().filter(|f| f.exists()) else {
                return;
            };
            match self.store.load(&self.root, file) {
                Ok(count) => tracing::debug!(count, "loaded saved outlines"),
                Err(error) => tracing::debug!(%error, "saved outlines not used"),
            }
        });
    }

    /// Read every source file that changed since the last warm-up, then save. Blocks until done.
    /// `excludes` are `!glob` values, anchored at `glob_base`, for files that must not be read.
    /// The walk holds no list of its files, so the tree can have any size.
    pub fn warm(&self, excludes: &[String], glob_base: &Path) -> Result<WarmReport, WalkError> {
        let started = Instant::now();
        self.load_saved();
        let mut spec = WalkSpec::new(&self.root);
        spec.max_file_bytes = Some(MAX_PARSE_BYTES);
        spec.globs = excludes.to_vec();
        spec.glob_base = glob_base.to_path_buf();
        *self.walked.lock() = Some((spec.globs.clone(), spec.glob_base.clone()));
        let (_, parsed_before, _) = self.store.stats();
        let table_file = self.cache_file.as_ref().map(|f| f.with_extension("bodies"));
        let max_entries = (!self.root.join(".git").exists()).then_some(MAX_LOOSE_ENTRIES);
        let mut other_checkouts = Vec::new();
        let walked = self
            .store
            .write_table(&self.root, table_file.as_deref(), |visit| {
                let threads = crate::background::threads();
                other_checkouts = each_file(&spec, threads, max_entries, visit)?;
                Ok(())
            });
        if let Err(error) = walked {
            // The next try would meet the same tree, so there is none.
            self.warmed.store(true, Ordering::Release);
            return Err(error);
        }
        self.store.prune();
        let (_, parsed_after, held) = self.store.stats();
        let (files, functions) = self.store.table_counts();
        self.warmed.store(true, Ordering::Release);
        // A few changed files are cheaper to parse again than a large file is to write again.
        let saved = self.cache_file.as_deref().is_some_and(Path::exists);
        self.save_if_dirty(if saved { SAVE_AFTER } else { 1 });
        Ok(WarmReport {
            other_checkouts,
            files,
            functions,
            parsed: parsed_after.saturating_sub(parsed_before),
            held,
            held_bytes: self.store.held_bytes(),
            elapsed: started.elapsed(),
        })
    }

    /// Start [`Index::warm`] on its own thread, unless one already ran or runs.
    pub fn warm_in_background(self: &Arc<Self>, excludes: &[String], glob_base: &Path) {
        if !self.warmed.load(Ordering::Acquire) {
            self.start_warm(excludes.to_vec(), glob_base.to_path_buf());
        }
    }

    /// Read the changed files again on another thread when the duplicate check would compare too many of them.
    pub fn refresh_in_background(self: &Arc<Self>) {
        if !self.store.needs_new_table() {
            return;
        }
        let walked = self.walked.lock().clone();
        if let Some((excludes, glob_base)) = walked {
            self.start_warm(excludes, glob_base);
        }
    }

    fn start_warm(self: &Arc<Self>, excludes: Vec<String>, glob_base: PathBuf) {
        if self.warming.swap(true, Ordering::AcqRel) {
            return;
        }
        let index = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("code-index-warm".to_owned())
            .spawn(move || {
                crate::background::lower_thread_priority();
                match index.warm(&excludes, &glob_base) {
                    Ok(report) => tracing::debug!(?report, "code index is warm"),
                    Err(error) => tracing::warn!(%error, "code index warm-up failed"),
                }
                index.warming.store(false, Ordering::Release);
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot start the code index warm-up");
            self.warming.store(false, Ordering::Release);
        }
    }

    /// True once a warm-up finished in this process.
    #[must_use]
    pub fn is_warm(&self) -> bool {
        self.warmed.load(Ordering::Acquire)
    }

    /// Save the outlines on another thread when enough of them are new.
    pub fn save_soon(self: &Arc<Self>) {
        if self.store.dirty() < SAVE_AFTER || self.cache_file.is_none() {
            return;
        }
        let index = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("code-index-save".to_owned())
            .spawn(move || index.save_if_dirty(SAVE_AFTER));
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot start the code index save");
        }
    }

    fn save_if_dirty(&self, at_least: usize) {
        let Some(file) = self.cache_file.as_deref() else {
            return;
        };
        if self.store.dirty() < at_least || self.saving.swap(true, Ordering::AcqRel) {
            return;
        }
        match self.store.save(&self.root, file) {
            Ok(count) => tracing::debug!(count, "saved outlines"),
            Err(error) => tracing::warn!(%error, file = %file.display(), "saving outlines failed"),
        }
        if let Some(dir) = file.parent() {
            remove_old_files(dir, MAX_CACHE_AGE);
        }
        self.saving.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests;
