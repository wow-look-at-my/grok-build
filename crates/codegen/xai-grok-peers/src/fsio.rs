//! File reads and writes that a reader in another process never sees half done.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

const JSON_EXT: &str = "json";

/// Write `value` to `path` through a temporary file and a rename.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let tmp = temp_sibling(path)?;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Write `value` to `path` only when no file is there. `Ok(false)` means the name is taken.
pub(crate) fn write_json_new<T: Serialize>(path: &Path, value: &T) -> io::Result<bool> {
    let tmp = temp_sibling(path)?;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, bytes)?;
    // `hard_link` fails on a name that exists. `rename` replaces it.
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

fn temp_sibling(path: &Path) -> io::Result<PathBuf> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no parent"))?;
    fs::create_dir_all(dir)?;
    Ok(dir.join(format!(".{}.tmp", uuid::Uuid::new_v4().simple())))
}

/// Read one JSON file. A missing file is `None`. A file that does not parse is `None` with a warning.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "peer store: the file does not parse; skipped");
            Ok(None)
        }
    }
}

/// The `.json` files of `dir`, sorted by name. A missing directory is empty.
pub(crate) fn json_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == JSON_EXT) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The file name of `path` without its extension.
pub(crate) fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Remove a file. A file that is already gone is not an error.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// A name that sorts by time: the microseconds of `at`, then a random part. Writes of one
/// process are more than a microsecond apart, so they keep their order.
pub(crate) fn time_ordered_name(at: chrono::DateTime<chrono::Utc>) -> String {
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{:016}-{}",
        at.timestamp_micros().max(0),
        random.get(..8).unwrap_or(&random)
    )
}

/// A file name for any session id. Letters, digits, `-` and `_` stay. Every
/// other byte becomes `~` and its hex value, so no id leaves its directory and
/// no ids share a name.
pub(crate) fn file_key(id: &str) -> String {
    let mut key = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            key.push(char::from(byte));
        } else {
            key.push_str(&format!("~{byte:02x}"));
        }
    }
    key
}

/// Keep a name inside its directory: letters, digits, `-` and `_` only.
pub(crate) fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}
