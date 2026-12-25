//! The list of files a search reads, kept between searches.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use rayon::prelude::*;

/// A kept list older than this is walked again, whatever the directories say.
const MAX_AGE: Duration = Duration::from_secs(120);

/// A directory changed this close to the walk can change again inside the same clock tick.
const SETTLE: Duration = Duration::from_secs(2);

/// How many lists stay in memory.
const MAX_LISTS: usize = 48;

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
}

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalkError::Invalid(message) => f.write_str(message),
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

/// Reports a number that changes when any file under a root changes. `None` means it cannot tell.
pub type ChangeSource = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

#[derive(Default)]
pub struct Catalog {
    lists: Mutex<HashMap<WalkSpec, Arc<FileList>>>,
    change: Mutex<Option<ChangeSource>>,
}

impl Catalog {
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
        let kept = self.lists.lock().get(spec).cloned();
        let count = self.change_count();
        if let Some(list) = kept
            && is_fresh(&list, count)
        {
            return Ok((list, true));
        }
        let list = Arc::new(walk(spec, count)?);
        let mut lists = self.lists.lock();
        if lists.len() >= MAX_LISTS {
            // Drop the oldest half. A walk is cheap next to an unbounded map.
            let mut ages: Vec<(Instant, WalkSpec)> =
                lists.iter().map(|(k, v)| (v.built, k.clone())).collect();
            ages.sort_by_key(|(built, _)| *built);
            for (_, key) in ages.into_iter().take(MAX_LISTS / 2) {
                lists.remove(&key);
            }
        }
        lists.insert(spec.clone(), Arc::clone(&list));
        Ok((list, false))
    }

    /// Forget every kept list.
    pub fn clear(&self) {
        self.lists.lock().clear();
    }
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
        let mut overrides = OverrideBuilder::new(&spec.glob_base);
        for glob in &spec.globs {
            overrides
                .add(glob)
                .map_err(|e| WalkError::Invalid(e.to_string()))?;
        }
        let overrides = overrides
            .build()
            .map_err(|e| WalkError::Invalid(e.to_string()))?;
        builder.overrides(overrides);
    }
    if let Some(file_type) = spec.file_type.as_deref().filter(|t| !t.is_empty()) {
        let mut types = TypesBuilder::new();
        types.add_defaults();
        types.select(file_type);
        let types = types
            .build()
            .map_err(|e| WalkError::Invalid(e.to_string()))?;
        builder.types(types);
    }
    Ok(builder)
}

fn walk(spec: &WalkSpec, change_count: Option<u64>) -> Result<FileList, WalkError> {
    let started = Instant::now();
    let walked_at = SystemTime::now();
    let builder = walk_builder(spec)?;
    let found = Found::default();
    builder
        .build_parallel()
        .visit(&mut CollectorBuilder { found: &found });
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

    Ok(FileList {
        files,
        errors,
        walk_time: started.elapsed(),
        dirs,
        ignore_files,
        walked_at,
        built: Instant::now(),
        change_count,
    })
}

/// What every thread of one walk found.
#[derive(Default)]
struct Found {
    files: Mutex<Vec<PathBuf>>,
    dirs: Mutex<Vec<PathBuf>>,
    errors: Mutex<Vec<String>>,
}

struct CollectorBuilder<'a> {
    found: &'a Found,
}

impl<'s, 'a: 's> ignore::ParallelVisitorBuilder<'s> for CollectorBuilder<'a> {
    fn build(&mut self) -> Box<dyn ignore::ParallelVisitor + 's> {
        Box::new(Collector {
            found: self.found,
            files: Vec::new(),
            dirs: Vec::new(),
        })
    }
}

/// One walk thread. It keeps a batch and hands it over when the batch is full and when the thread ends.
struct Collector<'a> {
    found: &'a Found,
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
