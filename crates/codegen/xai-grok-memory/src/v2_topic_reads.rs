//! Per-topic read ledger that ranks the compact memory index by use.
//!
//! Only the tool-facing `MemoryV2Access::record_read` counts a read, so Dream,
//! forget, and carry-over reads never skew the ranking. Counting runs for every
//! v2 user so the ledger is warm when `compact_index_enabled` turns on. The
//! ledger is advisory: a failed count or a failed lookup degrades to path order
//! and never fails the read, the render, or the browse listing.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{OpenFlags, params};
use xai_sqlite_journal::JournalMode;

use crate::v2::{Result, V2StorageError};

/// Declared by `initialize_state_db` so the read path never runs DDL.
pub(crate) const TOPIC_READS_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS memory_v2_topic_reads (
    relative_path TEXT PRIMARY KEY,
    read_count INTEGER NOT NULL,
    last_read_at INTEGER NOT NULL
);";

/// A model `read_file` must not stall behind Dream or capture holding the
/// scope write lock; losing one count is cheaper than a slow read.
const COUNT_BUSY_TIMEOUT: Duration = Duration::from_millis(100);

/// Order two topics the way the compact index does: most read first, then by
/// path. Browse listings use the same rule so the modal matches the next render.
pub(crate) fn compare_topics_by_use(left: (&str, u64), right: (&str, u64)) -> Ordering {
    right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0))
}

/// Order two inbox observations newest first. Observation files are written
/// once, so modification time is when the note entered the inbox; the path is
/// a deterministic tiebreak.
pub(crate) fn compare_observations_newest_first(
    left: (Option<SystemTime>, &str),
    right: (Option<SystemTime>, &str),
) -> Ordering {
    right.0.cmp(&left.0).then_with(|| right.1.cmp(left.1))
}

/// Count one ordinary model read of `relative_path` in the scope at `scope_dir`.
///
/// Opens without `CREATE`, so a read racing `/memory clear` can never leave a
/// bare database behind; a database that is missing, symlinked, or not
/// openable is skipped.
///
/// # Errors
///
/// Returns [`V2StorageError::Database`] if the upsert fails, including when
/// the scope's write lock is held longer than [`COUNT_BUSY_TIMEOUT`].
pub(crate) fn record_topic_read(scope_dir: &Path, relative_path: &str) -> Result<()> {
    let Some((connection, state_path)) = open_ledger(scope_dir)? else {
        return Ok(());
    };
    connection
        .execute(
            "INSERT INTO memory_v2_topic_reads(relative_path, read_count, last_read_at)
             VALUES (?1, 1, ?2)
             ON CONFLICT(relative_path) DO UPDATE
             SET read_count = read_count + 1, last_read_at = excluded.last_read_at",
            params![relative_path.replace('\\', "/"), sql_seconds(unix_now())],
        )
        .map(|_| ())
        .map_err(|source| V2StorageError::Database {
            database: "state",
            path: state_path,
            source,
        })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// SQLite stores signed 64-bit integers, so a unix time is written through i64.
fn sql_seconds(seconds: u64) -> i64 {
    i64::try_from(seconds).unwrap_or(i64::MAX)
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Declared by `initialize_state_db`, beside the read ledger.
pub(crate) const RECALL_SHOWN_TABLE_SQL: &str =
    "CREATE TABLE IF NOT EXISTS memory_v2_recall_shown (
    relative_path TEXT PRIMARY KEY,
    shown_count INTEGER NOT NULL,
    first_shown_at INTEGER NOT NULL,
    last_shown_at INTEGER NOT NULL
);";

/// Recall shows a file this many times with no read of it, and then no more.
const UNOPENED_SHOWN_LIMIT: i64 = 5;

/// Counts one showing of each file by recall. `shown` holds each relative path and the
/// time its file last changed. A file that changed, or that was read since its first
/// showing, starts its count again.
pub(crate) fn record_recall_shown(
    scope_dir: &Path,
    shown: &[(String, Option<SystemTime>)],
) -> Result<()> {
    let Some((connection, state_path)) = open_ledger(scope_dir)? else {
        return Ok(());
    };
    let now = unix_now();
    for (relative_path, modified) in shown {
        connection
            .execute(
                "INSERT INTO memory_v2_recall_shown(
                    relative_path, shown_count, first_shown_at, last_shown_at
                 ) VALUES (?1, 1, ?2, ?2)
                 ON CONFLICT(relative_path) DO UPDATE SET
                    shown_count = CASE WHEN ?3 > last_shown_at OR COALESCE((
                            SELECT last_read_at FROM memory_v2_topic_reads
                            WHERE relative_path = ?1
                        ), 0) >= first_shown_at
                        THEN 1 ELSE shown_count + 1 END,
                    first_shown_at = CASE WHEN ?3 > last_shown_at OR COALESCE((
                            SELECT last_read_at FROM memory_v2_topic_reads
                            WHERE relative_path = ?1
                        ), 0) >= first_shown_at
                        THEN ?2 ELSE first_shown_at END,
                    last_shown_at = ?2",
                params![
                    relative_path.replace('\\', "/"),
                    sql_seconds(now),
                    sql_seconds(modified.map_or(0, unix_seconds))
                ],
            )
            .map_err(|source| V2StorageError::Database {
                database: "state",
                path: state_path.clone(),
                source,
            })?;
    }
    Ok(())
}

/// The files that recall showed `UNOPENED_SHOWN_LIMIT` times in a row with no read, each
/// with the time of its last showing. A file that changed after that time is new text.
pub(crate) fn unopened_recall_paths(scope_dir: &Path) -> Result<BTreeMap<String, u64>> {
    let Some((connection, state_path)) = open_ledger(scope_dir)? else {
        return Ok(BTreeMap::new());
    };
    let read = || -> rusqlite::Result<BTreeMap<String, u64>> {
        let mut statement = connection.prepare(
            "SELECT s.relative_path, s.last_shown_at FROM memory_v2_recall_shown s
             LEFT JOIN memory_v2_topic_reads r ON r.relative_path = s.relative_path
             WHERE s.shown_count >= ?1 AND COALESCE(r.last_read_at, 0) < s.first_shown_at",
        )?;
        let rows = statement.query_map(params![UNOPENED_SHOWN_LIMIT], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        rows.map(|row| row.map(|(path, shown)| (path, u64::try_from(shown).unwrap_or(0))))
            .collect()
    };
    read().map_err(|source| V2StorageError::Database {
        database: "state",
        path: state_path,
        source,
    })
}

/// True when the file at `modified` is still the text that recall showed last at `shown_at`.
pub(crate) fn is_unchanged_since(modified: Option<SystemTime>, shown_at: u64) -> bool {
    modified.is_none_or(|modified| unix_seconds(modified) <= shown_at)
}

/// Opens the state database of a scope for a use count. `None` when there is no database
/// to count in: missing, a symlink, or not openable.
fn open_ledger(scope_dir: &Path) -> Result<Option<(rusqlite::Connection, std::path::PathBuf)>> {
    let state_path = scope_dir.join("memory_state.sqlite");
    let journal_mode = JournalMode::for_db_path(&state_path);
    let effective_path = journal_mode.effective_db_path(&state_path);
    match std::fs::symlink_metadata(&effective_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => return Ok(None),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(V2StorageError::Io {
                operation: "inspect v2 state read ledger",
                path: state_path,
                source,
            });
        }
    }
    let database_error = |source| V2StorageError::Database {
        database: "state",
        path: state_path.clone(),
        source,
    };
    let connection = match rusqlite::Connection::open_with_flags(
        &effective_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::CannotOpen =>
        {
            return Ok(None);
        }
        Err(source) => return Err(database_error(source)),
    };
    journal_mode
        .apply_with_retry_until(&connection, Instant::now() + COUNT_BUSY_TIMEOUT)
        .and_then(|()| connection.busy_timeout(COUNT_BUSY_TIMEOUT))
        .map_err(database_error)?;
    Ok(Some((connection, state_path)))
}

/// Read counts per topic path from an already open state connection. A
/// missing ledger table means nothing has been read yet.
pub(crate) fn read_counts_from_state(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<BTreeMap<String, u64>> {
    let table_exists = connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'memory_v2_topic_reads'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !table_exists {
        return Ok(BTreeMap::new());
    }
    let mut statement =
        connection.prepare("SELECT relative_path, read_count FROM memory_v2_topic_reads")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    rows.map(|row| row.map(|(path, count)| (path, u64::try_from(count).unwrap_or(0))))
        .collect()
}
