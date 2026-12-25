//! The outline of each file, kept while the file does not change.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use parking_lot::RwLock;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::lang::Lang;
use crate::outline::{OUTLINE_VERSION, Outline, outline};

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
struct Saved {
    file_version: u32,
    outline_version: u32,
    root: String,
    files: Vec<SavedFile>,
}

#[derive(Serialize, Deserialize)]
struct SavedFile {
    /// Relative to the root.
    path: String,
    mtime_ns: u64,
    len: u64,
    outline: Outline,
}

#[derive(Default)]
pub struct Store {
    files: RwLock<HashMap<PathBuf, Record>>,
    /// Outlines parsed since the last save.
    dirty: AtomicUsize,
    /// Outlines served from memory, and outlines parsed, since the process started.
    hits: AtomicUsize,
    parses: AtomicUsize,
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
        self.files.write().insert(
            path.to_path_buf(),
            Record {
                mtime_ns,
                len,
                outline: Arc::clone(&parsed),
            },
        );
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

    /// Every outline held now.
    pub fn snapshot(&self) -> Vec<(PathBuf, Arc<Outline>)> {
        self.files
            .read()
            .iter()
            .map(|(path, record)| (path.clone(), Arc::clone(&record.outline)))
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
        let saved: Saved = bincode::deserialize(&bytes)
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
        let files: Vec<SavedFile> = self
            .files
            .read()
            .iter()
            .filter_map(|(path, record)| {
                let relative = path.strip_prefix(root).ok()?.to_str()?;
                Some(SavedFile {
                    path: relative.to_owned(),
                    mtime_ns: record.mtime_ns,
                    len: record.len,
                    outline: (*record.outline).clone(),
                })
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
            let bytes = bincode::serialize(&saved)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let packed = zstd::encode_all(bytes.as_slice(), 1)?;
            if let Some(dir) = cache_file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let temp = cache_file.with_extension(format!("tmp{}", std::process::id()));
            {
                let mut out = std::fs::File::create(&temp)?;
                out.write_all(MAGIC)?;
                out.write_all(&packed)?;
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
