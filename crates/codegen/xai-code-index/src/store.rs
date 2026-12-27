//! The outline of each file, kept while the file does not change.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::lang::Lang;
use crate::outline::{BodyPrint, OUTLINE_VERSION, Outline, outline};

mod bodies;

pub use bodies::{Copy, MIN_TABLE_SIMILARITY};
pub(crate) use bodies::{comparable, copy_similarity};

/// The body table is built again after more files than this changed.
const REBUILD_AFTER: usize = 256;

/// A larger file gets no outline. It is data, or generated code nobody reads by symbol.
pub const MAX_PARSE_BYTES: u64 = 2 * 1024 * 1024;

const MAGIC: &[u8; 8] = b"GROKCIDX";

/// The layout of the cache file. Bump it when [`Saved`] changes.
const FILE_VERSION: u32 = 1;

struct Record {
    mtime_ns: u64,
    len: u64,
    outline: Arc<Outline>,
}

#[derive(Serialize, Deserialize)]
struct Saved<F> {
    file_version: u32,
    outline_version: u32,
    root: String,
    files: Vec<F>,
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
pub struct Store {
    files: RwLock<HashMap<PathBuf, Record>>,
    /// Outlines parsed since the last save.
    dirty: AtomicUsize,
    /// Outlines served from memory, and outlines parsed, since the process started.
    hits: AtomicUsize,
    parses: AtomicUsize,
    bodies: RwLock<Option<Arc<bodies::BodyTable>>>,
    /// A caller that needs `files` or `bodies` too locks this last.
    changes: Mutex<Changes>,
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
        {
            let mut files = self.files.write();
            files.insert(
                path.to_path_buf(),
                Record {
                    mtime_ns,
                    len,
                    outline: Arc::clone(&parsed),
                },
            );
            let mut changes = self.changes.lock();
            changes.count += 1;
            let count = changes.count;
            if let Some(changed) = changes.files.as_mut() {
                changed.insert(path.to_path_buf(), count);
            }
        }
        self.dirty.fetch_add(1, Ordering::Relaxed);
        Ok((parsed, text.filter(|_| want_text)))
    }

    /// The outline of every path, on every core. A file that cannot be read is left out.
    pub fn outlines(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Arc<Outline>)> {
        paths
            .par_iter()
            .filter_map(|path| self.outline(path).ok().map(|o| (path.clone(), o)))
            .collect()
    }

    /// Parse each path whose kept outline does not match the file on disk.
    pub fn warm(&self, paths: &[PathBuf]) {
        paths.par_iter().for_each(|path| {
            // A file that cannot be read gets no outline.
            let _ = self.outline(path);
        });
    }

    /// Every outline held now.
    pub fn snapshot(&self) -> Vec<(PathBuf, Arc<Outline>)> {
        self.files
            .read()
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
                    let record = files.get(path)?;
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
            self.files.read().len(),
        )
    }

    /// Read the outlines a former process saved for `root`. A file from another version is ignored.
    pub fn load(&self, root: &Path, cache_file: &Path) -> io::Result<usize> {
        let mut raw = Vec::new();
        std::fs::File::open(cache_file)?.read_to_end(&mut raw)?;
        let body = raw
            .strip_prefix(MAGIC.as_slice())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a code index file"))?;
        let bytes = zstd::decode_all(body)?;
        let saved: Saved<SavedFile<Outline>> = bincode::deserialize(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        if saved.file_version != FILE_VERSION
            || saved.outline_version != OUTLINE_VERSION
            || Path::new(&saved.root) != root
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "code index file is from another version or another root",
            ));
        }
        let count = saved.files.len();
        let mut files = self.files.write();
        for file in saved.files {
            // A file parsed in this process is newer than the saved one.
            files.entry(root.join(&file.path)).or_insert(Record {
                mtime_ns: file.mtime_ns,
                len: file.len,
                outline: Arc::new(file.outline),
            });
        }
        Ok(count)
    }

    /// Write the outlines of the files under `root`. The file appears whole or not at all.
    pub fn save(&self, root: &Path, cache_file: &Path) -> io::Result<usize> {
        let pending = self.dirty.swap(0, Ordering::Relaxed);
        // Share the outlines and let go of the lock before the slow part.
        let held: Vec<SavedFile<Arc<Outline>>> = self
            .files
            .read()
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
        let files: Vec<SavedFile<&Outline>> = held
            .iter()
            .map(|file| SavedFile {
                path: file.path.clone(),
                mtime_ns: file.mtime_ns,
                len: file.len,
                outline: &*file.outline,
            })
            .collect();
        let count = files.len();
        let saved = Saved {
            file_version: FILE_VERSION,
            outline_version: OUTLINE_VERSION,
            root: root.to_string_lossy().into_owned(),
            files,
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
                bincode::serialize_into(&mut packer, &saved)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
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
        let live: std::collections::HashSet<&Path> = live.iter().map(PathBuf::as_path).collect();
        self.files
            .write()
            .retain(|path, _| !path.starts_with(root) || live.contains(path.as_path()));
    }
}

#[cfg(test)]
mod tests;
