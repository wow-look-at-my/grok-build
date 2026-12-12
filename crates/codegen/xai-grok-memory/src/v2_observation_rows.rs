//! Observation rows.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, TransactionBehavior, params};
use xai_sqlite_journal::JournalMode;

use super::facts::{TopicFile, sync_files};
use super::{Result, V2ConsolidationError, content_hash, io_error, path_text};

/// The largest becomes a row. A longer file in the inbox is not a note.
const MAX_NOTE_BYTES: u64 = crate::MAX_MANUAL_OBSERVATION_BYTES as u64;
const MAX_TOPIC_FILE_BYTES: u64 = super::MAX_TOPIC_BYTES as u64;
const INBOX: &str = "observations/_inbox";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS memory_observations (
        observation_id INTEGER PRIMARY KEY,
        source_path TEXT NOT NULL UNIQUE,
        content_hash TEXT NOT NULL,
        content TEXT,
        kind TEXT NOT NULL DEFAULT '',
        statement TEXT NOT NULL DEFAULT '',
        session_id TEXT,
        job_id TEXT REFERENCES capture_jobs(job_id) ON DELETE SET NULL,
        created_at INTEGER NOT NULL,
        archived_by TEXT REFERENCES consolidation_operations(operation_id),
        archived_at INTEGER,
        archive_path TEXT,
        removed_at INTEGER,
        purged_at INTEGER,
        CHECK(content IS NOT NULL OR removed_at IS NOT NULL OR purged_at IS NOT NULL),
        CHECK(archived_by IS NULL OR archived_at IS NOT NULL)
    );
    CREATE INDEX IF NOT EXISTS memory_observations_pending
        ON memory_observations(source_path)
        WHERE archived_at IS NULL AND removed_at IS NULL;
    CREATE TABLE IF NOT EXISTS memory_fact_sources (
        fact_id INTEGER NOT NULL REFERENCES memory_facts(fact_id),
        observation_id INTEGER NOT NULL REFERENCES memory_observations(observation_id),
        PRIMARY KEY(fact_id, observation_id)
    );";

/// Creates the observation tables.
pub(super) fn migrate(transaction: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    // A source is an observation row. A table that names a source by its path has no key
    // to hold. It goes and the sources are written again by the next plans.
    let names_path = transaction
        .prepare("PRAGMA table_info(memory_fact_sources)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|column| column == "source_path");
    if names_path {
        transaction.execute_batch("DROP TABLE memory_fact_sources")?;
    }
    transaction.execute_batch(SCHEMA)?;
    let claim_has_key = transaction
        .prepare("PRAGMA table_info(consolidation_claim_items)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|column| column == "observation_id");
    if !claim_has_key {
        transaction.execute_batch(
            "ALTER TABLE consolidation_claim_items
             ADD COLUMN observation_id INTEGER REFERENCES memory_observations(observation_id)",
        )?;
    }
    Ok(())
}

/// What the frontmatter of a note says about it.
struct NoteFields {
    kind: String,
    statement: String,
    session_id: Option<String>,
    job_id: Option<String>,
    created_at: Option<i64>,
}

fn note_fields(text: &str) -> NoteFields {
    let mut fields = NoteFields {
        kind: String::new(),
        statement: crate::v2_capture::note_statement_and_body(text)
            .0
            .trim()
            .to_owned(),
        session_id: None,
        job_id: None,
        created_at: None,
    };
    let Some(frontmatter) = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(frontmatter, _)| frontmatter)
    else {
        return fields;
    };
    // A value is a JSON string, or bare text.
    let text_of = |value: &str| {
        serde_json::from_str::<String>(value).unwrap_or_else(|_| value.trim().to_owned())
    };
    for line in frontmatter.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "type" => fields.kind = text_of(value),
            "session_id" => fields.session_id = Some(text_of(value)),
            "job_id" => fields.job_id = Some(text_of(value)),
            "created_at" => fields.created_at = value.parse().ok(),
            _ => {}
        }
    }
    fields
}

/// Writes the row of one note, or brings it in line with new text. `job_id` is kept only
/// when that capture job is on record.
pub(crate) fn record_observation(
    connection: &rusqlite::Connection,
    source_path: &str,
    hash: &str,
    text: &str,
    job_id: Option<&str>,
    now: i64,
) -> rusqlite::Result<i64> {
    let fields = note_fields(text);
    let job_id = job_id.or(fields.job_id.as_deref());
    connection.execute(
        "INSERT INTO memory_observations(
            source_path, content_hash, content, kind, statement, session_id, job_id, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            (SELECT job_id FROM capture_jobs WHERE job_id = ?7),
            ?8
         )
         ON CONFLICT(source_path) DO UPDATE SET
            content_hash = excluded.content_hash,
            content = excluded.content,
            kind = excluded.kind,
            statement = excluded.statement,
            session_id = COALESCE(excluded.session_id, session_id),
            job_id = COALESCE(excluded.job_id, job_id),
            removed_at = NULL,
            purged_at = NULL",
        params![
            source_path,
            hash,
            text,
            fields.kind,
            fields.statement,
            fields.session_id,
            job_id,
            fields.created_at.unwrap_or(now)
        ],
    )?;
    connection.query_row(
        "SELECT observation_id FROM memory_observations WHERE source_path = ?1",
        params![source_path],
        |row| row.get(0),
    )
}

/// Marks the row of a an operation archived, in the transaction of the
/// archive.
pub(super) fn mark_archived(
    connection: &rusqlite::Connection,
    source_path: &str,
    operation_id: &str,
    archive_path: &str,
    now: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE memory_observations
         SET archived_by = ?2, archived_at = ?4, archive_path = ?3
         WHERE source_path = ?1 AND archived_at IS NULL",
        params![source_path, operation_id, archive_path, now],
    )?;
    Ok(())
}

fn is_excluded(connection: &rusqlite::Connection, relative: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM memory_v2_tombstones WHERE relative_path = ?1
            UNION ALL
            SELECT 1 FROM memory_v2_quarantined_paths WHERE relative_path = ?1
         )",
        params![relative],
        |row| row.get(0),
    )
}

/// A regular Markdown file of `dir` as text. `None` for a file that is no bounded UTF-8
/// text, which is no note and no topic.
fn read_text(path: &Path, max_bytes: u64) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > max_bytes {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn markdown_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(io_error(dir, source)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| io_error(dir, source))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || path.extension().and_then(|value| value.to_str()) != Some("md")
        {
            continue;
        }
        files.push((name, path));
    }
    files.sort();
    Ok(files)
}

/// Brings the observation rows in line with the scope directory. A note in the inbox with
/// no row is read in. A row whose note left the inbox is archived when an operation holds
/// it, and removed when nothing does. A removed or expired note keeps its row and loses
/// its text.
pub(super) fn sync_observations(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    now: i64,
) -> Result<()> {
    let mut in_inbox = BTreeSet::new();
    for (name, path) in markdown_files(&scope_dir.join(INBOX))? {
        let relative = format!("{INBOX}/{name}");
        if is_excluded(connection, &relative)? {
            continue;
        }
        let Some(text) = read_text(&path, MAX_NOTE_BYTES) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let hash = content_hash(text.as_bytes());
        let known: Option<(String, bool)> = connection
            .query_row(
                "SELECT content_hash, content IS NOT NULL AND removed_at IS NULL
                 FROM memory_observations WHERE source_path = ?1",
                params![relative],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if known.is_none_or(|(known_hash, is_live)| known_hash != hash || !is_live) {
            record_observation(connection, &relative, &hash, &text, None, now)?;
        }
        in_inbox.insert(relative);
    }

    let pending = connection
        .prepare(
            "SELECT observation_id, source_path FROM memory_observations
             WHERE archived_at IS NULL AND removed_at IS NULL",
        )?
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (observation_id, source_path) in pending {
        if in_inbox.contains(&source_path) {
            continue;
        }
        let archive: Option<(String, String)> = connection
            .query_row(
                "SELECT operation_id, archive_path FROM consolidation_archives
                 WHERE REPLACE(source_path, char(92), '/') = ?1",
                params![source_path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match archive {
            Some((operation_id, archive_path)) => {
                connection.execute(
                    "UPDATE memory_observations SET
                        archived_by = (
                            SELECT operation_id FROM consolidation_operations
                            WHERE operation_id = ?2
                        ),
                        archived_at = COALESCE((
                            SELECT completed_at FROM consolidation_operations
                            WHERE operation_id = ?2
                        ), ?4),
                        archive_path = ?3
                     WHERE observation_id = ?1",
                    params![observation_id, operation_id, archive_path, now],
                )?;
            }
            None => {
                connection.execute(
                    "UPDATE memory_observations SET removed_at = ?2, content = NULL
                     WHERE observation_id = ?1",
                    params![observation_id, now],
                )?;
            }
        }
    }

    // Notes that an operation archived before the rows existed.
    let unread = connection
        .prepare(
            "SELECT REPLACE(a.source_path, char(92), '/'), a.operation_id,
                    REPLACE(a.archive_path, char(92), '/')
             FROM consolidation_archives a
             LEFT JOIN memory_observations o
               ON o.source_path = REPLACE(a.source_path, char(92), '/')
             WHERE o.observation_id IS NULL",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source_path, operation_id, archive_path) in unread {
        let Some(text) = read_text(&scope_dir.join(&archive_path), MAX_NOTE_BYTES) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let hash = content_hash(text.as_bytes());
        record_observation(connection, &source_path, &hash, &text, None, now)?;
        connection.execute(
            "UPDATE memory_observations SET
                archived_by = (
                    SELECT operation_id FROM consolidation_operations WHERE operation_id = ?2
                ),
                archived_at = COALESCE((
                    SELECT completed_at FROM consolidation_operations WHERE operation_id = ?2
                ), ?4),
                archive_path = ?3
             WHERE source_path = ?1",
            params![source_path, operation_id, archive_path, now],
        )?;
    }

    // Retention removed the archived file: the row stays for the facts that name it.
    connection.execute(
        "UPDATE memory_observations SET content = NULL, purged_at = ?1
         WHERE archived_at IS NOT NULL AND content IS NOT NULL
           AND NOT EXISTS (
               SELECT 1 FROM consolidation_archives a
               WHERE REPLACE(a.source_path, char(92), '/') = memory_observations.source_path
           )",
        params![now],
    )?;
    Ok(())
}

fn open_state(scope_dir: &Path) -> Result<Option<rusqlite::Connection>> {
    let state_path = scope_dir.join("memory_state.sqlite");
    if !state_path.is_file() {
        return Ok(None);
    }
    let connection = JournalMode::for_db_path(&state_path).open(&state_path)?;
    connection.pragma_update(None, "foreign_keys", true)?;
    Ok(Some(connection))
}

fn topic_files(connection: &rusqlite::Connection, scope_dir: &Path) -> Result<Vec<TopicFile>> {
    let mut files = Vec::new();
    for (name, path) in markdown_files(&scope_dir.join("topics"))? {
        if is_excluded(connection, &format!("topics/{name}"))? {
            continue;
        }
        let (Some(slug), Some(text)) = (
            Path::new(&name).file_stem().and_then(|stem| stem.to_str()),
            read_text(&path, MAX_TOPIC_FILE_BYTES),
        ) else {
            continue;
        };
        files.push(TopicFile {
            slug: slug.to_owned(),
            text,
        });
    }
    Ok(files)
}

/// Brings every row of a scope in line with its directory: topics, sections, facts and
/// observations. It reads a store that held only files into rows, and it reads in a file
/// that changed outside the rows. A scope with no state database is left alone.
pub fn sync_scope_rows(scope_dir: &Path, now: i64) -> Result<()> {
    let Some(mut connection) = open_state(scope_dir)? else {
        return Ok(());
    };
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::ensure_schema(&transaction)?;
    let topics = topic_files(&transaction, scope_dir)?;
    sync_files(&transaction, &topics, now)?;
    sync_observations(&transaction, scope_dir, now)?;
    transaction.commit()?;
    Ok(())
}

/// Brings the rows in line right after a write to the scope directory. The write itself
/// stands when this fails: the next plan or the next session start reads the files again.
pub(crate) fn sync_rows_now(scope_dir: &Path) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX));
    if let Err(error) = sync_scope_rows(scope_dir, now) {
        tracing::warn!(
            target: crate::MEMORY_LOG_TARGET,
            scope = %scope_dir.display(),
            %error,
            "memory rows could not be brought in line with the files"
        );
    }
}

/// How many rows a scope holds, for a report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScopeRowCounts {
    pub topics: usize,
    pub facts: usize,
    pub retired_facts: usize,
    pub pending_observations: usize,
    pub archived_observations: usize,
}

/// Writes the rows of a scope as a Markdown tree under `out_dir`. Each topic as it is drawn,
/// each pending note in the inbox, each archived note under the operation that archived it.
/// The tree has the layout of a scope directory, so it can stand in for one.
pub fn export_scope_rows(scope_dir: &Path, out_dir: &Path) -> Result<ScopeRowCounts> {
    let mut counts = ScopeRowCounts::default();
    let Some(connection) = open_state(scope_dir)? else {
        return Ok(counts);
    };
    let write = |relative: &str, text: &str| -> Result<()> {
        let path = out_dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
        }
        std::fs::write(&path, text).map_err(|source| io_error(&path, source))
    };
    for (slug, text, facts) in super::facts::drawn_topics(&connection)? {
        write(&path_text(&super::facts::topic_path(&slug))?, &text)?;
        counts.topics += 1;
        counts.facts += facts;
    }
    counts.retired_facts = usize::try_from(connection.query_row(
        "SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NOT NULL",
        [],
        |row| row.get::<_, i64>(0),
    )?)
    .unwrap_or(0);
    let notes = connection
        .prepare(
            "SELECT source_path, archive_path, content FROM memory_observations
             WHERE content IS NOT NULL ORDER BY source_path",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source_path, archive_path, text) in notes {
        let relative = archive_path.as_deref().unwrap_or(&source_path);
        // A path of a row is relative to the scope. One that is not stays out of the tree.
        let is_inside = Path::new(relative)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !is_inside {
            return Err(V2ConsolidationError::Invalid(format!(
                "observation row names a path outside the scope: {relative}"
            )));
        }
        write(relative, &text)?;
        if archive_path.is_some() {
            counts.archived_observations += 1;
        } else {
            counts.pending_observations += 1;
        }
    }
    Ok(counts)
}

/// The scope directories under one memory root that hold a state database: the global
/// scope, then each workspace by name.
fn scope_dirs(memory_root: &Path) -> Vec<(String, PathBuf)> {
    let mut scopes = vec![("global".to_owned(), memory_root.join("global"))];
    let workspaces = memory_root.join("workspaces");
    let mut names: Vec<String> = std::fs::read_dir(&workspaces)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        scopes.push((format!("workspaces/{name}"), workspaces.join(&name)));
    }
    scopes.retain(|(_, dir)| dir.join("memory_state.sqlite").is_file());
    scopes
}

/// Brings the rows of every scope under `memory_root` in line with its files, and returns
/// how many scopes it read. This is what reads an existing store into rows. A scope that
/// fails is logged and the others go on.
pub fn sync_all_scope_rows(memory_root: &Path, now: i64) -> usize {
    let mut synced = 0;
    for (name, dir) in scope_dirs(memory_root) {
        match sync_scope_rows(&dir, now) {
            Ok(()) => synced += 1,
            Err(error) => tracing::warn!(
                target: crate::MEMORY_LOG_TARGET,
                scope = %name,
                %error,
                "memory rows of a scope could not be brought in line with its files"
            ),
        }
    }
    synced
}

/// Writes every scope under `memory_root` as a Markdown tree under `out_dir`, one directory
/// for each scope. Each scope is brought in line with its files first.
pub fn export_all_scope_rows(
    memory_root: &Path,
    out_dir: &Path,
    now: i64,
) -> Result<Vec<(String, ScopeRowCounts)>> {
    let mut exported = Vec::new();
    for (name, dir) in scope_dirs(memory_root) {
        sync_scope_rows(&dir, now)?;
        let counts = export_scope_rows(&dir, &out_dir.join(&name))?;
        exported.push((name, counts));
    }
    Ok(exported)
}

#[cfg(test)]
#[path = "v2_observation_rows_tests.rs"]
mod tests;
