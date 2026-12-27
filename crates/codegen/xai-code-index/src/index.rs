//! One index for each workspace root, shared by every caller in the process.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::catalog::{Catalog, ChangeSource, WalkError, WalkSpec};
use crate::store::{MAX_PARSE_BYTES, Store};

/// Save after this many outlines were parsed and not saved.
const SAVE_AFTER: usize = 64;

static REGISTRY: LazyLock<Mutex<HashMap<PathBuf, Arc<Index>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub struct Index {
    root: PathBuf,
    pub catalog: Catalog,
    pub store: Store,
    cache_file: Option<PathBuf>,
    /// The thread that reads the saved outlines. Taken by the first caller that needs them all.
    loading: Mutex<Option<std::thread::JoinHandle<()>>>,
    saving: AtomicBool,
    warming: AtomicBool,
    warmed: AtomicBool,
}

/// What one warm-up did.
#[derive(Debug, Clone, Copy)]
pub struct WarmReport {
    pub files: usize,
    pub parsed: usize,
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
    pub fn open(dir: &Path) -> Arc<Index> {
        let root = workspace_root(dir);
        let mut registry = REGISTRY.lock();
        if let Some(index) = registry.get(&root) {
            return Arc::clone(index);
        }
        let index = Index::with_cache_file(&root, Some(cache_file_for(&root)));
        registry.insert(root, Arc::clone(&index));
        index
    }

    /// An index outside the registry. With `cache_file`, its outlines are read from and saved to that file.
    pub fn with_cache_file(root: &Path, cache_file: Option<PathBuf>) -> Arc<Index> {
        let index = Arc::new(Index {
            root: root.to_path_buf(),
            catalog: Catalog::default(),
            store: Store::default(),
            cache_file,
            loading: Mutex::new(None),
            saving: AtomicBool::new(false),
            warming: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
        });
        if let Some(file) = index.cache_file.clone().filter(|f| f.exists()) {
            let reader = Arc::clone(&index);
            let handle = std::thread::Builder::new()
                .name("code-index-load".to_owned())
                .spawn(move || match reader.store.load(&reader.root, &file) {
                    Ok(count) => tracing::debug!(count, "loaded saved outlines"),
                    Err(error) => tracing::debug!(%error, "saved outlines not used"),
                });
            match handle {
                Ok(handle) => *index.loading.lock() = Some(handle),
                Err(error) => tracing::warn!(%error, "cannot start the outline loader"),
            }
        }
        index
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Tell the index how to learn that the tree changed.
    pub fn set_change_source(&self, source: ChangeSource) {
        self.catalog.set_change_source(source);
    }

    /// Wait until the saved outlines are in memory. Returns at once after the first call.
    pub fn wait_loaded(&self) {
        let handle = self.loading.lock().take();
        if let Some(handle) = handle
            && handle.join().is_err()
        {
            tracing::warn!("the outline loader panicked");
        }
    }

    /// Every file under the root that gets an outline. `excludes` are globs of files that must not be read.
    pub fn source_files(
        &self,
        excludes: &[String],
        glob_base: &Path,
    ) -> Result<Arc<crate::catalog::FileList>, WalkError> {
        let mut spec = WalkSpec::new(&self.root);
        spec.max_file_bytes = Some(MAX_PARSE_BYTES);
        spec.globs = excludes.to_vec();
        spec.glob_base = glob_base.to_path_buf();
        self.catalog.list(&spec).map(|(list, _)| list)
    }

    /// Parse every file that changed since its outline was kept, then save. Blocks until done.
    /// `excludes` are `!glob` values, anchored at `glob_base`, for files that must not be read.
    pub fn warm(
        self: &Arc<Self>,
        excludes: &[String],
        glob_base: &Path,
    ) -> Result<WarmReport, WalkError> {
        let started = Instant::now();
        self.wait_loaded();
        let list = self.source_files(excludes, glob_base)?;
        let (_, parsed_before, _) = self.store.stats();
        match crate::background::pool() {
            Ok(pool) => pool.install(|| self.store.warm(&list.files)),
            Err(error) => {
                tracing::warn!(%error, "no thread pool for the code index warm-up; it uses one thread");
                for file in &list.files {
                    let _ = self.store.outline(file);
                }
            }
        }
        self.store.prune(&self.root, &list.files);
        self.store.build_bodies();
        let (_, parsed_after, _) = self.store.stats();
        self.warmed.store(true, Ordering::Release);
        // A few changed files are cheaper to parse again than a large file is to write again.
        let saved = self.cache_file.as_deref().is_some_and(Path::exists);
        self.save_if_dirty(if saved { SAVE_AFTER } else { 1 });
        Ok(WarmReport {
            files: list.files.len(),
            parsed: parsed_after.saturating_sub(parsed_before),
            elapsed: started.elapsed(),
        })
    }

    /// Start [`Index::warm`] on its own thread, unless one already ran or runs.
    pub fn warm_in_background(self: &Arc<Self>, excludes: &[String], glob_base: &Path) {
        if self.warmed.load(Ordering::Acquire) || self.warming.swap(true, Ordering::AcqRel) {
            return;
        }
        let index = Arc::clone(self);
        let (excludes, glob_base) = (excludes.to_vec(), glob_base.to_path_buf());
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
        self.saving.store(false, Ordering::Release);
    }
}
