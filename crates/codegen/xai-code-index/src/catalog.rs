//! The list of files a search reads, kept between searches.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use rayon::prelude::*;

use crate::outline::ALLOC_OVERHEAD;

/// A kept list older than this is walked again, whatever the directories say.
const MAX_AGE: Duration = Duration::from_secs(120);

/// A directory changed this close to the walk can change again inside the same clock tick.
const SETTLE: Duration = Duration::from_secs(2);

/// How many lists stay in memory.
const MAX_LISTS: usize = 48;

/// The kept lists take at most about this much memory. Each new glob or folder makes a list of its own.
const MAX_LISTS_BYTES: usize = 64 * 1024 * 1024;

/// A walk that finds more files than this stops with an error.
const MAX_FILES: usize = 500_000;

/// The ignore files ripgrep reads in every directory.
const IGNORE_FILES: [&str; 3] = [".gitignore", ".ignore", ".rgignore"];

/// What to walk. Equal specs give the same list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WalkSpec {
    /// A directory, or one file.
    pub root: PathBuf,
    /// `rg --glob` values in order. A value that starts with `!` excludes.
    pub globs: Vec<String>,
    /// The directory a glob with a `/` is anchored at.
    pub glob_base: PathBuf,
    /// An `rg --type` name.
    pub file_type: Option<String>,
    /// A walked file larger than this is left out.
    pub max_file_bytes: Option<u64>,
}

impl WalkSpec {
    /// Every file under `root` that ripgrep would search by default.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        WalkSpec {
            glob_base: root.clone(),
            root,
            globs: Vec::new(),
            file_type: None,
            max_file_bytes: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkError {
    /// The spec names a glob or a type that does not parse. The text is ripgrep's.
    Invalid(String),
    /// The tree is too large to hold a list of it.
    TooManyFiles { root: PathBuf, limit: usize },
}

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalkError::Invalid(message) => f.write_str(message),
            WalkError::TooManyFiles { root, limit } => write!(
                f,
                "{} holds more than {limit} files. Name a smaller folder",
                root.display()
            ),
        }
    }
}

impl std::error::Error for WalkError {}

/// The size and the modification time of one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    fn of(path: &Path) -> Option<Stamp> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// The files of one walk, in path order.
#[derive(Debug)]
pub struct FileList {
    /// Each path is the root joined with the path below it, as ripgrep prints it.
    pub files: Vec<PathBuf>,
    /// What the walk could not read. ripgrep prints one error for each.
    pub errors: Vec<String>,
    /// How long the walk took. Zero when the list came from memory.
    pub walk_time: Duration,
    dirs: Vec<(PathBuf, Stamp)>,
    ignore_files: Vec<(PathBuf, Option<Stamp>)>,
    walked_at: SystemTime,
    built: Instant,
    change_count: Option<u64>,
}

impl FileList {
    /// The list of one file the caller named. No disk is read.
    #[must_use]
    pub fn one(path: PathBuf) -> FileList {
        FileList {
            files: vec![path],
            errors: Vec::new(),
            walk_time: Duration::ZERO,
            dirs: Vec::new(),
            ignore_files: Vec::new(),
            walked_at: SystemTime::now(),
            built: Instant::now(),
            change_count: None,
        }
    }

    /// About how much memory the list takes.
    fn heap_bytes(&self) -> usize {
        let path = |path: &PathBuf| path.as_os_str().len() + ALLOC_OVERHEAD;
        self.files
            .iter()
            .map(|p| path(p) + size_of::<PathBuf>())
            .sum::<usize>()
            + self
                .dirs
                .iter()
                .map(|(p, _)| path(p) + size_of::<(PathBuf, Stamp)>())
                .sum::<usize>()
    }
}

/// Reports a number that changes when any file under a root changes. `None` means it cannot tell.
pub type ChangeSource = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

#[derive(Default)]
struct Lists {
    /// Each list with its [`FileList::heap_bytes`].
    kept: HashMap<WalkSpec, (Arc<FileList>, usize)>,
    /// The specs whose tree was too large, and when.
    refused: HashMap<WalkSpec, Instant>,
}

impl Lists {
    fn bytes(&self) -> usize {
        self.kept.values().map(|(_, bytes)| bytes).sum()
    }

    /// Hold `list`, and let go of old lists and of lists nobody can use again.
    fn keep(&mut self, spec: WalkSpec, list: Arc<FileList>, max_bytes: usize) {
        let bytes = list.heap_bytes();
        self.kept.remove(&spec);
        self.kept
            .retain(|_, (list, _)| list.built.elapsed() <= MAX_AGE);
        if bytes > max_bytes {
            return;
        }
        while self.kept.len() >= MAX_LISTS || self.bytes() + bytes > max_bytes {
            let oldest = self
                .kept
                .iter()
                .min_by_key(|(_, (list, _))| list.built)
                .map(|(spec, _)| spec.clone());
            let Some(oldest) = oldest else { break };
            self.kept.remove(&oldest);
        }
        self.kept.insert(spec, (list, bytes));
    }
}

pub struct Catalog {
    lists: Mutex<Lists>,
    change: Mutex<Option<ChangeSource>>,
    max_bytes: usize,
    max_files: usize,
}

impl Default for Catalog {
    fn default() -> Self {
        Catalog::with_limits(MAX_LISTS_BYTES, MAX_FILES)
    }
}

/// The lists of the searches that belong to no index, for any root.
pub fn shared() -> &'static Catalog {
    static SHARED: LazyLock<Catalog> = LazyLock::new(Catalog::default);
    &SHARED
}

impl Catalog {
    fn with_limits(max_bytes: usize, max_files: usize) -> Self {
        Catalog {
            lists: Mutex::default(),
            change: Mutex::new(None),
            max_bytes,
            max_files,
        }
    }

    fn too_many(&self, spec: &WalkSpec) -> WalkError {
        WalkError::TooManyFiles {
            root: spec.root.clone(),
            limit: self.max_files,
        }
    }

    /// Use `source` to tell whether the tree changed. Without one, each list is checked against its directories.
    pub fn set_change_source(&self, source: ChangeSource) {
        *self.change.lock() = Some(source);
    }

    fn change_count(&self) -> Option<u64> {
        let source = self.change.lock().clone();
        source.and_then(|source| source())
    }

    /// The files `spec` names. The second value is true when the list came from memory.
    pub fn list(&self, spec: &WalkSpec) -> Result<(Arc<FileList>, bool), WalkError> {
        let kept = {
            let mut lists = self.lists.lock();
            lists.refused.retain(|_, at| at.elapsed() <= MAX_AGE);
            if lists.refused.contains_key(spec) {
                return Err(self.too_many(spec));
            }
            lists.kept.get(spec).map(|(list, _)| Arc::clone(list))
        };
        let count = self.change_count();
        if let Some(list) = kept
            && is_fresh(&list, count)
        {
            return Ok((list, true));
        }
        let Some(list) = walk(spec, count, self.max_files)? else {
            let mut lists = self.lists.lock();
            lists.kept.remove(spec);
            lists.refused.insert(spec.clone(), Instant::now());
            return Err(self.too_many(spec));
        };
        let list = Arc::new(list);
        self.lists
            .lock()
            .keep(spec.clone(), Arc::clone(&list), self.max_bytes);
        Ok((list, false))
    }

    /// Forget every kept list.
    pub fn clear(&self) {
        *self.lists.lock() = Lists::default();
    }
}

/// True when `dir` is the top of a clone or of a worktree. A submodule is a part of the repository around it.
fn is_own_checkout(dir: &Path) -> bool {
    let git = dir.join(".git");
    let Ok(kind) = std::fs::symlink_metadata(&git).map(|meta| meta.file_type()) else {
        return false;
    };
    if !kind.is_file() {
        return true;
    }
    let target = std::fs::read(&git).unwrap_or_default();
    let target = String::from_utf8_lossy(&target).replace('\\', "/");
    !target.contains("/modules/")
}

/// Call `visit` with each file `spec` names, on `threads` low-priority threads. No list of the files is made.
/// The walk leaves out every other checkout below the root, and returns their folders.
/// It stops with an error after `max_entries` files and folders.
pub(crate) fn each_file(
    spec: &WalkSpec,
    threads: usize,
    max_entries: Option<usize>,
    visit: &(dyn Fn(&Path) + Sync),
) -> Result<Vec<PathBuf>, WalkError> {
    let other_checkouts = Arc::new(Mutex::new(Vec::new()));
    let count = AtomicUsize::new(0);
    let limit = max_entries.unwrap_or(usize::MAX);
    let mut builder = walk_builder(spec)?;
    builder.threads(threads);
    let found = Arc::clone(&other_checkouts);
    builder.filter_entry(move |entry| {
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        if entry.depth() == 0 || !is_dir || !is_own_checkout(entry.path()) {
            return true;
        }
        found.lock().push(entry.path().to_path_buf());
        false
    });
    let seen = &count;
    builder.build_parallel().run(|| {
        let mut is_new_thread = true;
        Box::new(move |entry| {
            if std::mem::take(&mut is_new_thread) {
                crate::background::lower_thread_priority();
            }
            if seen.fetch_add(1, Ordering::Relaxed) >= limit {
                return WalkState::Quit;
            }
            if let Ok(entry) = entry
                && entry.file_type().is_some_and(|kind| kind.is_file())
            {
                visit(entry.path());
            }
            WalkState::Continue
        })
    });
    if count.into_inner() > limit {
        return Err(WalkError::TooManyFiles {
            root: spec.root.clone(),
            limit,
        });
    }
    let others = std::mem::take(&mut *other_checkouts.lock());
    Ok(others)
}

/// Tells whether a file that a wider walk met belongs to `spec`. Ignore files are the walk's own work.
pub(crate) struct SpecFilter {
    root: PathBuf,
    globs: ignore::overrides::Override,
    types: ignore::types::Types,
}

impl SpecFilter {
    pub(crate) fn new(spec: &WalkSpec) -> Result<SpecFilter, WalkError> {
        Ok(SpecFilter {
            root: spec.root.clone(),
            globs: overrides(spec)?,
            types: types(spec)?,
        })
    }

    pub(crate) fn has(&self, path: &Path) -> bool {
        let Ok(below) = path.strip_prefix(&self.root) else {
            return false;
        };
        !self.globs.matched(path, false).is_ignore()
            && !self.types.matched(path, false).is_ignore()
            // A glob can leave out a directory, and with it every file below.
            && !below
                .ancestors()
                .skip(1)
                .filter(|dir| !dir.as_os_str().is_empty())
                .any(|dir| self.globs.matched(self.root.join(dir), true).is_ignore())
    }
}

fn overrides(spec: &WalkSpec) -> Result<ignore::overrides::Override, WalkError> {
    let mut overrides = OverrideBuilder::new(&spec.glob_base);
    for glob in &spec.globs {
        overrides
            .add(glob)
            .map_err(|e| WalkError::Invalid(e.to_string()))?;
    }
    overrides
        .build()
        .map_err(|e| WalkError::Invalid(e.to_string()))
}

fn types(spec: &WalkSpec) -> Result<ignore::types::Types, WalkError> {
    let Some(file_type) = spec.file_type.as_deref().filter(|t| !t.is_empty()) else {
        return Ok(ignore::types::Types::empty());
    };
    let mut types = TypesBuilder::new();
    types.add_defaults();
    types.select(file_type);
    types.build().map_err(|e| WalkError::Invalid(e.to_string()))
}

fn is_fresh(list: &FileList, count: Option<u64>) -> bool {
    if list.built.elapsed() > MAX_AGE {
        return false;
    }
    // The watcher saw no event since the walk: nothing to check.
    if let (Some(now), Some(then)) = (count, list.change_count)
        && now == then
    {
        return true;
    }
    let settled = list.walked_at.checked_sub(SETTLE);
    let dir_ok = |(path, stamp): &(PathBuf, Stamp)| {
        let Some(now) = Stamp::of(path) else {
            return false;
        };
        if now.modified != stamp.modified {
            return false;
        }
        // A directory still changing at walk time is not trusted until it is walked again.
        match (stamp.modified, settled) {
            (Some(modified), Some(settled)) => modified <= settled,
            _ => false,
        }
    };
    let ignore_ok = |(path, stamp): &(PathBuf, Option<Stamp>)| Stamp::of(path) == *stamp;
    if list.dirs.len() > 256 {
        list.dirs.par_iter().all(dir_ok) && list.ignore_files.iter().all(ignore_ok)
    } else {
        list.dirs.iter().all(dir_ok) && list.ignore_files.iter().all(ignore_ok)
    }
}

/// Build the walker ripgrep builds for `rg <root>` with the spec's globs and type.
pub(crate) fn walk_builder(spec: &WalkSpec) -> Result<WalkBuilder, WalkError> {
    let mut builder = WalkBuilder::new(&spec.root);
    builder
        .follow_links(false)
        .hidden(true)
        .parents(true)
        .ignore(true)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(true)
        .require_git(true)
        .add_custom_ignore_filename(".rgignore");
    if let Some(max) = spec.max_file_bytes {
        builder.max_filesize(Some(max));
    }
    if !spec.globs.is_empty() {
        builder.overrides(overrides(spec)?);
    }
    if spec.file_type.as_deref().is_some_and(|t| !t.is_empty()) {
        builder.types(types(spec)?);
    }
    Ok(builder)
}

/// The files `spec` names. `None` when there are more than `max_files`.
fn walk(
    spec: &WalkSpec,
    change_count: Option<u64>,
    max_files: usize,
) -> Result<Option<FileList>, WalkError> {
    let started = Instant::now();
    let walked_at = SystemTime::now();
    let builder = walk_builder(spec)?;
    let found = Found::default();
    builder.build_parallel().visit(&mut CollectorBuilder {
        found: &found,
        max_entries: max_files,
    });
    if found.count.load(Ordering::Relaxed) > max_files {
        return Ok(None);
    }
    let mut files = found.files.into_inner();
    let mut dir_paths = found.dirs.into_inner();
    let errors = found.errors.into_inner();
    files.sort_unstable();
    files.dedup();
    dir_paths.sort_unstable();
    dir_paths.dedup();

    let dirs: Vec<(PathBuf, Stamp)> = dir_paths
        .par_iter()
        .filter_map(|dir| Stamp::of(dir).map(|stamp| (dir.clone(), stamp)))
        .collect();
    let mut ignore_files: Vec<(PathBuf, Option<Stamp>)> = dir_paths
        .par_iter()
        .flat_map_iter(|dir| {
            IGNORE_FILES.iter().filter_map(move |name| {
                let path = dir.join(name);
                Stamp::of(&path).map(|stamp| (path, Some(stamp)))
            })
        })
        .collect();
    // An ignore file above the root also decides what the walk skips.
    for ancestor in spec.root.ancestors().skip(1) {
        for name in IGNORE_FILES {
            let path = ancestor.join(name);
            let stamp = Stamp::of(&path);
            if stamp.is_some() {
                ignore_files.push((path, stamp));
            }
        }
        let exclude = ancestor.join(".git/info/exclude");
        if ancestor.join(".git").exists() {
            ignore_files.push((exclude.clone(), Stamp::of(&exclude)));
            break;
        }
    }
    let exclude = spec.root.join(".git/info/exclude");
    ignore_files.push((exclude.clone(), Stamp::of(&exclude)));

    files.shrink_to_fit();
    Ok(Some(FileList {
        files,
        errors,
        walk_time: started.elapsed(),
        dirs,
        ignore_files,
        walked_at,
        built: Instant::now(),
        change_count,
    }))
}

/// What every thread of one walk found.
#[derive(Default)]
struct Found {
    files: Mutex<Vec<PathBuf>>,
    dirs: Mutex<Vec<PathBuf>>,
    errors: Mutex<Vec<String>>,
    /// Files and directories so far.
    count: AtomicUsize,
}

struct CollectorBuilder<'a> {
    found: &'a Found,
    max_entries: usize,
}

impl<'s, 'a: 's> ignore::ParallelVisitorBuilder<'s> for CollectorBuilder<'a> {
    fn build(&mut self) -> Box<dyn ignore::ParallelVisitor + 's> {
        Box::new(Collector {
            found: self.found,
            max_entries: self.max_entries,
            files: Vec::new(),
            dirs: Vec::new(),
        })
    }
}

/// One walk thread. It keeps a batch and hands it over when the batch is full and when the thread ends.
struct Collector<'a> {
    found: &'a Found,
    max_entries: usize,
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl Collector<'_> {
    fn flush(&mut self) {
        if !self.files.is_empty() {
            self.found.files.lock().append(&mut self.files);
        }
        if !self.dirs.is_empty() {
            self.found.dirs.lock().append(&mut self.dirs);
        }
    }
}

impl ignore::ParallelVisitor for Collector<'_> {
    fn visit(&mut self, entry: Result<ignore::DirEntry, ignore::Error>) -> WalkState {
        if self.found.count.fetch_add(1, Ordering::Relaxed) >= self.max_entries {
            return WalkState::Quit;
        }
        match entry {
            Ok(entry) => match entry.file_type() {
                Some(kind) if kind.is_dir() => self.dirs.push(entry.into_path()),
                // ripgrep searches a regular file, and the root whatever it is.
                Some(kind) if kind.is_file() || entry.depth() == 0 => {
                    self.files.push(entry.into_path());
                }
                _ => {}
            },
            Err(error) => self.found.errors.lock().push(error.to_string()),
        }
        if self.files.len() + self.dirs.len() >= 1024 {
            self.flush();
        }
        WalkState::Continue
    }
}

impl Drop for Collector<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests;
