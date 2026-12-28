//! The outline of each file, kept while the file does not change.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use bincode::Options;
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::lang::Lang;
use crate::outline::{ALLOC_OVERHEAD, BodyPrint, OUTLINE_VERSION, Outline, outline};

mod body_table;

use body_table::{BodyTable, Builder};
pub use body_table::{Copy, MIN_TABLE_SIMILARITY};
pub(crate) use body_table::{comparable, copy_similarity};

/// The body table is built again after more files than this changed.
const REBUILD_AFTER: usize = 256;

/// A larger file gets no outline. It is data, or generated code nobody reads by symbol.
pub const MAX_PARSE_BYTES: u64 = 2 * 1024 * 1024;

/// The outlines of one workspace take at most about this much memory.
pub const MAX_HELD_BYTES: usize = 128 * 1024 * 1024;

const MAGIC: &[u8; 8] = b"GROKCIDX";

/// The layout of the cache file. Bump it when [`SavedHeader`] or [`SavedFile`] changes.
const FILE_VERSION: u32 = 2;

/// One value of a cache file is never larger. A damaged length must not ask for all memory.
const MAX_SAVED_VALUE_BYTES: u64 = 64 * 1024 * 1024;

struct Record {
    mtime_ns: u64,
    len: u64,
    outline: Arc<Outline>,
}

impl Record {
    /// About how much memory the record and its key `path` take.
    fn bytes(&self, path: &Path) -> usize {
        size_of::<(PathBuf, Record)>()
            + 2 * ALLOC_OVERHEAD
            + path.as_os_str().len()
            + self.outline.heap_bytes()
    }
}

/// The start of a cache file.
#[derive(Serialize, Deserialize)]
struct SavedHeader {
    file_version: u32,
    outline_version: u32,
    root: String,
    files: u64,
}

/// `O` is an `Outline` on read and a borrowed one on write. Both have one form on disk.
#[derive(Serialize, Deserialize)]
struct SavedFile<O> {
    /// Relative to the root.
    path: String,
    mtime_ns: u64,
    len: u64,
    outline: O,
}

/// What tells one version of a file from the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    /// The modification time, in nanoseconds.
    mtime_ns: u64,
    len: u64,
}

/// The line and the print of each function of one file.
type Bodies = Vec<(u32, BodyPrint)>;

fn bodies_of(outline: &Outline) -> Bodies {
    outline
        .symbols
        .iter()
        .filter_map(|symbol| Some((symbol.start_line, symbol.print.clone()?)))
        .collect()
}

struct Change {
    /// Its place in the order of changes.
    number: u64,
    stamp: Stamp,
    bodies: Arc<Bodies>,
}

/// The files that differ from the body table.
#[derive(Default)]
struct Changes {
    count: u64,
    /// `None` until the first table is under way.
    files: Option<HashMap<PathBuf, Change>>,
}

/// One group of functions that repeat each other, from the body table.
pub struct TableGroup {
    /// The path and the line of each function, up to the limit the caller gave.
    pub places: Vec<(PathBuf, u32)>,
    /// How many functions the group holds.
    pub size: usize,
    pub tokens: u32,
}

/// What a comparison of the whole body table found.
pub struct TableGroups {
    /// The group that repeats the most code comes first, and groups of tests come last.
    pub groups: Vec<TableGroup>,
    pub total: usize,
    pub files: usize,
    pub functions: usize,
}

#[derive(Default)]
struct Files {
    records: HashMap<PathBuf, Record>,
    /// The sum of [`Record::bytes`].
    bytes: usize,
}

impl Files {
    fn remove(&mut self, path: &Path) -> bool {
        let Some(old) = self.records.remove(path) else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(old.bytes(path));
        true
    }
}

pub struct Store {
    files: RwLock<Files>,
    max_bytes: usize,
    /// An outline did not fit. The store then takes no new file.
    full: AtomicBool,
    /// Outlines parsed since the last save.
    dirty: AtomicUsize,
    /// Outlines served from memory, and outlines parsed, since the process started.
    hits: AtomicUsize,
    parses: AtomicUsize,
    bodies: RwLock<Option<Arc<BodyTable>>>,
    /// Held while a body table is written.
    building: Mutex<()>,
    /// A caller that needs `files` or `bodies` too locks this last.
    changes: Mutex<Changes>,
}

impl Default for Store {
    fn default() -> Self {
        Store::with_max_bytes(MAX_HELD_BYTES)
    }
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    let meta = std::fs::metadata(path)?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Ok(Stamp {
        mtime_ns,
        len: meta.len(),
    })
}

/// True when the first bytes hold a NUL, which no source file does.
fn looks_binary(text: &[u8]) -> bool {
    let head = text.get(..text.len().min(8192)).unwrap_or(text);
    memchr::memchr(0, head).is_some()
}

fn empty_outline() -> Outline {
    Outline {
        lang: Lang::Other,
        lines: 0,
        symbols: Vec::new(),
        has_errors: false,
    }
}

impl Store {
    /// A store whose outlines take at most about `max_bytes` of memory.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Store {
            files: RwLock::default(),
            max_bytes,
            full: AtomicBool::new(false),
            dirty: AtomicUsize::new(0),
            hits: AtomicUsize::new(0),
            parses: AtomicUsize::new(0),
            bodies: RwLock::new(None),
            building: Mutex::new(()),
            changes: Mutex::default(),
        }
    }

    /// True when an outline was left out because the store has no room.
    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    /// About how much memory the outlines take.
    pub fn held_bytes(&self) -> usize {
        self.files.read().bytes
    }

    /// Put `record` in `files` when it fits, in place of the one. Returns
    /// false when it does not fit.
    fn keep(&self, files: &mut Files, path: PathBuf, record: Record) -> bool {
        files.remove(&path);
        let bytes = record.bytes(&path);
        if files.bytes.saturating_add(bytes) > self.max_bytes {
            self.full.store(true, Ordering::Relaxed);
            return false;
        }
        files.bytes += bytes;
        files.records.insert(path, record);
        true
    }

    /// The outline of `path`. It is parsed now unless the kept one still matches the file on disk.
    pub fn outline(&self, path: &Path) -> io::Result<Arc<Outline>> {
        self.outline_and_text(path, false, true)
            .map(|(outline, _)| outline)
    }

    /// The outline and the text of `path`, from one read of the file.
    pub fn outline_with_text(&self, path: &Path) -> io::Result<(Arc<Outline>, Vec<u8>)> {
        let (outline, text) = self.outline_and_text(path, true, true)?;
        Ok((outline, text.unwrap_or_default()))
    }

    /// `is_lookup` is false for the walk that writes the body table, which records no change.
    fn outline_and_text(
        &self,
        path: &Path,
        want_text: bool,
        is_lookup: bool,
    ) -> io::Result<(Arc<Outline>, Option<Vec<u8>>)> {
        let stamp = stamp(path)?;
        let Stamp { mtime_ns, len } = stamp;
        let kept = self
            .files
            .read()
            .records
            .get(path)
            .filter(|r| r.mtime_ns == mtime_ns && r.len == len)
            .map(|r| Arc::clone(&r.outline));
        if let Some(outline) = kept {
            self.hits.fetch_add(1, Ordering::Relaxed);
            let text = if want_text {
                Some(std::fs::read(path)?)
            } else {
                None
            };
            return Ok((outline, text));
        }
        let (parsed, text) = if len > MAX_PARSE_BYTES {
            let text = if want_text {
                Some(std::fs::read(path)?)
            } else {
                None
            };
            (empty_outline(), text)
        } else {
            let text = std::fs::read(path)?;
            let parsed = if looks_binary(&text) {
                empty_outline()
            } else {
                outline(Lang::detect(path, &text), &text)
            };
            (parsed, Some(text))
        };
        self.parses.fetch_add(1, Ordering::Relaxed);
        let parsed = Arc::new(parsed);
        let record = Record {
            mtime_ns,
            len,
            outline: Arc::clone(&parsed),
        };
        if self.keep(&mut self.files.write(), path.to_path_buf(), record) {
            self.dirty.fetch_add(1, Ordering::Relaxed);
        }
        if is_lookup {
            self.note_change(path, stamp, &parsed);
        }
        Ok((parsed, text.filter(|_| want_text)))
    }

    /// Remember the functions of `path` when the body table holds another version of the file.
    fn note_change(&self, path: &Path, stamp: Stamp, outline: &Outline) {
        let table = self.bodies.read().clone();
        let is_in_table = table.is_some_and(|table| has_version(&table, path, stamp));
        let mut changes = self.changes.lock();
        changes.count += 1;
        let number = changes.count;
        let Some(files) = changes.files.as_mut() else {
            return;
        };
        if is_in_table {
            files.remove(path);
            return;
        }
        let change = Change {
            number,
            stamp,
            bodies: Arc::new(bodies_of(outline)),
        };
        files.insert(path.to_path_buf(), change);
    }

    /// The outline of every path, on every core. A file that cannot be read is left out.
    pub fn outlines(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Arc<Outline>)> {
        paths
            .par_iter()
            .filter_map(|path| self.outline(path).ok().map(|o| (path.clone(), o)))
            .collect()
    }

    /// Every outline held now.
    pub fn snapshot(&self) -> Vec<(PathBuf, Arc<Outline>)> {
        self.files
            .read()
            .records
            .iter()
            .map(|(path, record)| (path.clone(), Arc::clone(&record.outline)))
            .collect()
    }

    /// Write the table that holds every function under `root`, whatever its size, to `table_file`.
    /// `walk` calls its argument with each source file. Only a file that changed since the last table is parsed.
    /// Without `table_file` the table has no name and ends with the store.
    pub(crate) fn write_table<E>(
        &self,
        root: &Path,
        table_file: Option<&Path>,
        walk: impl FnOnce(&(dyn Fn(&Path) + Sync)) -> Result<(), E>,
    ) -> Result<(), E> {
        let _one = self.building.lock();
        let started = {
            let mut changes = self.changes.lock();
            changes.files.get_or_insert_with(HashMap::new);
            changes.count
        };
        let old = self.bodies.read().clone().or_else(|| {
            let file = table_file.filter(|file| file.exists())?;
            match BodyTable::open(file, root) {
                Ok(table) => Some(Arc::new(table)),
                Err(error) => {
                    tracing::debug!(%error, "the saved body table is not used");
                    None
                }
            }
        });
        let builder = Builder::new(table_file);
        walk(&|path| {
            let Ok(stamp) = stamp(path) else {
                return;
            };
            let known = old
                .as_ref()
                .and_then(|table| table.unchanged(path, stamp).ok().flatten());
            let bodies = known.or_else(|| {
                let (outline, _) = self.outline_and_text(path, false, false).ok()?;
                Some(bodies_of(&outline))
            });
            if let (Ok(builder), Some(bodies)) = (&builder, bodies) {
                builder.add(path, stamp, bodies);
            }
        })?;
        match builder.and_then(|builder| builder.finish(root, table_file)) {
            Ok(table) => self.use_table(table, started),
            Err(error) => tracing::warn!(
                %error,
                "cannot write the table of function bodies; the duplicate check compares only the outlines in memory"
            ),
        }
        Ok(())
    }

    /// Answer from `table`. A change from before its walk is in it, or in a file the walk leaves out.
    fn use_table(&self, table: BodyTable, started: u64) {
        let mut slot = self.bodies.write();
        if let Some(files) = self.changes.lock().files.as_mut() {
            files.retain(|path, change| {
                change.number > started && !has_version(&table, path, change.stamp)
            });
        }
        *slot = Some(Arc::new(table));
    }

    /// How many files and how many functions the body table holds.
    pub fn table_counts(&self) -> (usize, usize) {
        self.bodies
            .read()
            .as_ref()
            .map_or((0, 0), |table| table.counts())
    }

    /// True when so many files changed that a new body table costs less than the comparisons.
    pub fn needs_new_table(&self) -> bool {
        let changes = self.changes.lock();
        changes.files.as_ref().map_or(0, HashMap::len) > REBUILD_AFTER
    }

    /// For each print, the functions of the workspace that repeat it. No source file is read.
    pub fn copies_of(&self, prints: &[&BodyPrint], min_similarity: u32) -> Vec<Vec<Copy>> {
        // One lock covers both, so no build falls between them.
        let (table, changed) = {
            let slot = self.bodies.read();
            let changed: HashMap<Arc<PathBuf>, Arc<Bodies>> = self
                .changes
                .lock()
                .files
                .iter()
                .flatten()
                .map(|(path, change)| (Arc::new(path.clone()), Arc::clone(&change.bodies)))
                .collect();
            (slot.clone(), changed)
        };
        let table = table.filter(|_| min_similarity >= MIN_TABLE_SIMILARITY);
        // The table holds an old version of these files. Without a table, that is every file.
        let loose = if table.is_some() {
            changed
        } else {
            self.snapshot()
                .into_iter()
                .map(|(path, outline)| (Arc::new(path), Arc::new(bodies_of(&outline))))
                .collect()
        };
        prints
            .iter()
            .map(|print| {
                let mut out = Vec::new();
                if let Some(table) = &table {
                    let skip = |path: &Path| loose.contains_key(&path.to_path_buf());
                    if let Err(error) = table.find(print, min_similarity, &skip, &mut out) {
                        tracing::warn!(%error, "cannot read the table of function bodies");
                    }
                }
                for (path, bodies) in &loose {
                    body_table::scan(path, bodies, print, min_similarity, &mut out);
                }
                out
            })
            .collect()
    }

    /// Compare every function of the body table with every other one.
    /// `wanted` gives `None` for a file to leave out, else whether it holds tests.
    /// Up to `max_groups` groups come back, each with the place of up to `max_places` functions.
    pub fn table_groups(
        &self,
        min_similarity: u32,
        min_tokens: u32,
        max_groups: usize,
        max_places: usize,
        wanted: &dyn Fn(&Path) -> Option<bool>,
    ) -> io::Result<TableGroups> {
        let Some(table) = self.bodies.read().clone() else {
            return Err(io::Error::other("there is no table of function bodies"));
        };
        let (mut groups, files, functions) = table.groups(min_similarity, min_tokens, wanted)?;
        let total = groups.len();
        groups.sort_by_key(|group| {
            let copies = u64::try_from(group.bodies.len() - 1).unwrap_or(u64::MAX);
            (
                group.all_tests,
                std::cmp::Reverse(copies.saturating_mul(u64::from(group.tokens))),
                group.bodies.first().copied(),
            )
        });
        groups.truncate(max_groups);
        let groups = groups
            .into_iter()
            .map(|group| {
                let places = group
                    .bodies
                    .iter()
                    .take(max_places)
                    .map(|number| table.place(&table.body(*number)?))
                    .collect::<io::Result<Vec<_>>>()?;
                Ok(TableGroup {
                    places,
                    size: group.bodies.len(),
                    tokens: group.tokens,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(TableGroups {
            groups,
            total,
            files,
            functions,
        })
    }

    /// How many outlines were parsed since the last save.
    pub fn dirty(&self) -> usize {
        self.dirty.load(Ordering::Relaxed)
    }

    /// Outlines served from memory, outlines parsed, and outlines held.
    pub fn stats(&self) -> (usize, usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.parses.load(Ordering::Relaxed),
            self.files.read().records.len(),
        )
    }

    /// Read the outlines a former process saved for `root`, while there is room.
    /// A file from another version is ignored.
    pub fn load(&self, root: &Path, cache_file: &Path) -> io::Result<usize> {
        let mut file = std::fs::File::open(cache_file)?;
        let mut magic = [0u8; MAGIC.len()];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a code index file",
            ));
        }
        let mut body = io::BufReader::new(zstd::Decoder::new(file)?);
        let header: SavedHeader = read_value(&mut body)?;
        if header.file_version != FILE_VERSION
            || header.outline_version != OUTLINE_VERSION
            || Path::new(&header.root) != root
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "code index file is from another version or another root",
            ));
        }
        let mut count = 0;
        for _ in 0..header.files {
            let file: SavedFile<Outline> = read_value(&mut body)?;
            if self.keep_saved(root, file).is_break() {
                break;
            }
            count += 1;
        }
        Ok(count)
    }

    /// Hold one saved outline. Breaks when there is no room for it.
    fn keep_saved(&self, root: &Path, file: SavedFile<Outline>) -> ControlFlow<()> {
        let path = root.join(&file.path);
        let mut files = self.files.write();
        // A file parsed in this process is newer than the saved one.
        if files.records.contains_key(&path) {
            return ControlFlow::Continue(());
        }
        let record = Record {
            mtime_ns: file.mtime_ns,
            len: file.len,
            outline: Arc::new(file.outline),
        };
        if self.keep(&mut files, path, record) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    /// Write the outlines of the files under `root`. The file appears whole or not at all.
    pub fn save(&self, root: &Path, cache_file: &Path) -> io::Result<usize> {
        let pending = self.dirty.swap(0, Ordering::Relaxed);
        // Share the outlines and let go of the lock before the slow part.
        let held: Vec<SavedFile<Arc<Outline>>> = self
            .files
            .read()
            .records
            .iter()
            .filter_map(|(path, record)| {
                let relative = path.strip_prefix(root).ok()?.to_str()?;
                Some(SavedFile {
                    path: relative.to_owned(),
                    mtime_ns: record.mtime_ns,
                    len: record.len,
                    outline: Arc::clone(&record.outline),
                })
            })
            .collect();
        let count = held.len();
        let header = SavedHeader {
            file_version: FILE_VERSION,
            outline_version: OUTLINE_VERSION,
            root: root.to_string_lossy().into_owned(),
            files: count as u64,
        };
        let result = (|| {
            if let Some(dir) = cache_file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let temp = cache_file.with_extension(format!("tmp{}", std::process::id()));
            {
                let mut out = std::fs::File::create(&temp)?;
                out.write_all(MAGIC)?;
                // Pack while writing, so that no copy of the whole index is in memory.
                let mut packer = io::BufWriter::new(zstd::Encoder::new(out, 1)?);
                write_value(&mut packer, &header)?;
                for file in held {
                    write_value(
                        &mut packer,
                        &SavedFile {
                            path: file.path,
                            mtime_ns: file.mtime_ns,
                            len: file.len,
                            outline: &*file.outline,
                        },
                    )?;
                }
                let packer = packer
                    .into_inner()
                    .map_err(io::IntoInnerError::into_error)?;
                packer.finish()?;
            }
            std::fs::rename(&temp, cache_file)
        })();
        if result.is_err() {
            // The outlines are still unsaved.
            self.dirty.fetch_add(pending, Ordering::Relaxed);
        }
        result.map(|()| count)
    }

    /// Forget the outlines of files that no longer exist.
    pub fn prune(&self) {
        let held: Vec<PathBuf> = self.files.read().records.keys().cloned().collect();
        let gone: Vec<PathBuf> = held.into_par_iter().filter(|path| !path.exists()).collect();
        let mut files = self.files.write();
        for path in gone {
            files.remove(&path);
        }
    }
}

/// True when `table` holds this version of `path`.
fn has_version(table: &BodyTable, path: &Path, stamp: Stamp) -> bool {
    table.stamp(path).is_ok_and(|held| held == Some(stamp))
}

fn saved_options() -> impl Options {
    bincode::options()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(MAX_SAVED_VALUE_BYTES)
}

fn read_value<T: serde::de::DeserializeOwned>(from: &mut impl Read) -> io::Result<T> {
    saved_options()
        .deserialize_from(from)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

fn write_value(to: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    saved_options()
        .serialize_into(to, value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

#[cfg(test)]
mod tests;
