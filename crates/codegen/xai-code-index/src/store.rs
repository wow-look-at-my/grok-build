//! The outline of each file, kept while the file does not change.

use std::collections::{HashMap, HashSet};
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

mod bodies;

pub use bodies::{Copy, MIN_TABLE_SIMILARITY};
pub(crate) use bodies::{comparable, copy_similarity};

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

/// The start of a cache file. Then come `files` values of [`SavedFile`], one after another,
/// so that neither side holds a second copy of the index.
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

/// The files that got a new outline since the body table was built.
#[derive(Default)]
struct Changes {
    count: u64,
    /// Each file with its place in the order of changes. `None` until a table is built.
    files: Option<HashMap<PathBuf, u64>>,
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
    bodies: RwLock<Option<Arc<bodies::BodyTable>>>,
    /// A caller that needs `files` or `bodies` too locks this last.
    changes: Mutex<Changes>,
}

impl Default for Store {
    fn default() -> Self {
        Store::with_max_bytes(MAX_HELD_BYTES)
    }
}

/// The modification time, in nanoseconds, and the size of `path`.
fn stamp(path: &Path) -> io::Result<(u64, u64)> {
    let meta = std::fs::metadata(path)?;
    let nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Ok((nanos, meta.len()))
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

    /// Put `record` in `files` when it fits, in place of the old one. Returns false when it does not fit.
    fn keep(&self, files: &mut Files, path: PathBuf, record: Record) -> bool {
        files.remove(&path);
        let bytes = record.bytes(&path);
        if files.bytes.saturating_add(bytes) > self.max_bytes {
            if !self.full.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    held = files.records.len(),
                    max_bytes = self.max_bytes,
                    "the code index is full; the duplicate check skips the files it does not hold"
                );
            }
            return false;
        }
        files.bytes += bytes;
        files.records.insert(path, record);
        true
    }

    /// The outline of `path`. It is parsed now unless the kept one still matches the file on disk.
    pub fn outline(&self, path: &Path) -> io::Result<Arc<Outline>> {
        self.outline_and_text(path, false)
            .map(|(outline, _)| outline)
    }

    /// The outline and the text of `path`, from one read of the file.
    pub fn outline_with_text(&self, path: &Path) -> io::Result<(Arc<Outline>, Vec<u8>)> {
        let (outline, text) = self.outline_and_text(path, true)?;
        Ok((outline, text.unwrap_or_default()))
    }

    fn outline_and_text(
        &self,
        path: &Path,
        want_text: bool,
    ) -> io::Result<(Arc<Outline>, Option<Vec<u8>>)> {
        let (mtime_ns, len) = stamp(path)?;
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
        let kept = {
            let mut files = self.files.write();
            let was_held = files.records.contains_key(path);
            let kept = self.keep(&mut files, path.to_path_buf(), record);
            let mut changes = self.changes.lock();
            changes.count += 1;
            let count = changes.count;
            if let Some(changed) = changes.files.as_mut()
                && (kept || was_held)
            {
                changed.insert(path.to_path_buf(), count);
            }
            kept
        };
        if kept {
            self.dirty.fetch_add(1, Ordering::Relaxed);
        }
        Ok((parsed, text.filter(|_| want_text)))
    }

    /// The outline of every path, on every core. A file that cannot be read is left out.
    pub fn outlines(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Arc<Outline>)> {
        paths
            .par_iter()
            .filter_map(|path| self.outline(path).ok().map(|o| (path.clone(), o)))
            .collect()
    }

    /// Parse each path whose kept outline does not match the file on disk. A full store parses no new file.
    pub fn warm(&self, paths: &[PathBuf]) {
        paths.par_iter().for_each(|path| self.warm_one(path));
    }

    pub(crate) fn warm_one(&self, path: &Path) {
        if self.is_full() && !self.files.read().records.contains_key(path) {
            return;
        }
        // A file that cannot be read gets no outline.
        let _ = self.outline(path);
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

    /// Build the table that [`Store::copies_of`] reads.
    pub fn build_bodies(&self) {
        let (held, upto) = {
            let files = self.files.read();
            let mut changes = self.changes.lock();
            changes.files.get_or_insert_with(HashMap::new);
            let held = files
                .records
                .iter()
                .map(|(path, record)| (path.clone(), Arc::clone(&record.outline)))
                .collect();
            (held, changes.count)
        };
        let table = Arc::new(bodies::BodyTable::build(held));
        let mut slot = self.bodies.write();
        *slot = Some(table);
        if let Some(changed) = self.changes.lock().files.as_mut() {
            changed.retain(|_, at| *at > upto);
        }
    }

    /// Build the body table again when too many files changed since the last build.
    pub fn refresh_bodies(&self) {
        let changed = self.changes.lock().files.as_ref().map_or(0, HashMap::len);
        if changed > REBUILD_AFTER {
            self.build_bodies();
        }
    }

    /// For each print, the held functions that repeat it. No file is read.
    pub fn copies_of(&self, prints: &[&BodyPrint], min_similarity: u32) -> Vec<Vec<Copy>> {
        // One lock covers both, so no build falls between them.
        let (table, changed) = {
            let slot = self.bodies.read();
            let changed: HashSet<PathBuf> = self
                .changes
                .lock()
                .files
                .as_ref()
                .map(|files| files.keys().cloned().collect())
                .unwrap_or_default();
            (slot.clone(), changed)
        };
        let table = table.filter(|_| min_similarity >= MIN_TABLE_SIMILARITY);
        // The table holds old outlines of these files. Without a table, that is every file.
        let loose: Vec<(Arc<PathBuf>, Arc<Outline>)> = if table.is_some() {
            let files = self.files.read();
            changed
                .iter()
                .filter_map(|path| {
                    let record = files.records.get(path)?;
                    Some((Arc::new(path.clone()), Arc::clone(&record.outline)))
                })
                .collect()
        } else {
            self.snapshot()
                .into_iter()
                .map(|(path, outline)| (Arc::new(path), outline))
                .collect()
        };
        prints
            .iter()
            .map(|print| {
                let mut out = Vec::new();
                if let Some(table) = &table {
                    let skip = |path: &Path| changed.contains(path);
                    table.find(print, min_similarity, &skip, &mut out);
                }
                for (path, outline) in &loose {
                    bodies::scan(path, outline, print, min_similarity, &mut out);
                }
                out
            })
            .collect()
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

    /// Forget the outlines of files that no longer exist under `root`.
    pub fn prune(&self, root: &Path, live: &[PathBuf]) {
        let live: HashSet<&Path> = live.iter().map(PathBuf::as_path).collect();
        let mut files = self.files.write();
        let gone: Vec<PathBuf> = files
            .records
            .keys()
            .filter(|path| path.starts_with(root) && !live.contains(path.as_path()))
            .cloned()
            .collect();
        for path in gone {
            files.remove(&path);
        }
    }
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
