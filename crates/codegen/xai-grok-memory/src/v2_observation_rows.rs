//! Observation rows, and the line between the rows and the files of a scope.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, TransactionBehavior, params};
use xai_sqlite_journal::JournalMode;

use super::facts::edits::{SyncSidecar, TOMBSTONES_FILE, merge_topics, sidecar};
use super::facts::{
    TopicFile, drawn_topics, retire_topic, set_file_hash, sync_files, take_in_topics, topic_path,
};
use super::{Result, V2ConsolidationError, content_hash, io_error, path_text};

/// The largest becomes a row. A longer file in the inbox is not a note.
const MAX_NOTE_BYTES: u64 = crate::MAX_MANUAL_OBSERVATION_BYTES as u64;
const MAX_TOPIC_FILE_BYTES: u64 = super::MAX_TOPIC_BYTES as u64;
const INBOX: &str = "observations/_inbox";
/// The `meta` key that says the rows of a scope were read from its files one time.
const ROWS_READ_KEY: &str = "memory_rows_read";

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
    // to hold, so it goes, and the next plans write the sources again.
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

pub(super) fn is_excluded(
    connection: &rusqlite::Connection,
    relative: &str,
) -> rusqlite::Result<bool> {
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

/// A regular file as text. `None` for a file that is no bounded UTF-8 text, which is no
/// note and no topic.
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

/// Writes a mirror file in one step: a reader sees the text or the new text.
fn write_mirror(path: &Path, text: &str) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Err(V2ConsolidationError::Invalid(format!(
            "mirror path has no directory: {}",
            path.display()
        )));
    };
    std::fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
    let mut file =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| io_error(parent, source))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|source| io_error(path, source))?;
    file.persist(path)
        .map_err(|error| io_error(path, error.error))?;
    Ok(())
}

fn mark_archived_from_ledger(
    connection: &rusqlite::Connection,
    source_path: &str,
    operation_id: &str,
    archive_path: &str,
    now: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE memory_observations SET
            archived_by = (
                SELECT operation_id FROM consolidation_operations WHERE operation_id = ?2
            ),
            archived_at = COALESCE((
                SELECT completed_at FROM consolidation_operations WHERE operation_id = ?2
            ), ?4),
            archive_path = ?3
         WHERE source_path = ?1 AND archived_at IS NULL",
        params![source_path, operation_id, archive_path, now],
    )?;
    Ok(())
}

/// Keeps the rows true to the ledgers of the same database, with no file
/// read. A an operation archived is marked. A note whose archive the
/// retention removed loses its text and keeps its row, for the facts that
/// name it.
fn follow_ledgers(connection: &rusqlite::Connection, now: i64) -> Result<()> {
    let pending = connection
        .prepare(
            "SELECT o.source_path, a.operation_id, a.archive_path
             FROM memory_observations o
             JOIN consolidation_archives a
               ON REPLACE(a.source_path, char(92), '/') = o.source_path
             WHERE o.archived_at IS NULL AND o.removed_at IS NULL",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source_path, operation_id, archive_path) in pending {
        mark_archived_from_ledger(connection, &source_path, &operation_id, &archive_path, now)?;
    }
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

/// Reads the notes of a scope directory into rows. Those notes are as a trusted import:
/// the inbox, and the notes that an operation archived before the rows existed. A row
/// whose note left the inbox with no archive is removed.
fn import_observations(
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
    follow_ledgers(connection, now)?;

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
        if !in_inbox.contains(&source_path) {
            connection.execute(
                "UPDATE memory_observations SET removed_at = ?2, content = NULL
                 WHERE observation_id = ?1",
                params![observation_id, now],
            )?;
        }
    }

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
        mark_archived_from_ledger(connection, &source_path, &operation_id, &archive_path, now)?;
    }
    Ok(())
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

/// Reads every file of a scope directory into rows. Only a trusted caller runs this: the
/// first read of a scope, and an import that the host starts.
fn import_files(connection: &rusqlite::Connection, scope_dir: &Path, now: i64) -> Result<()> {
    let topics = topic_files(connection, scope_dir)?;
    sync_files(connection, &topics, now)?;
    import_observations(connection, scope_dir, now)?;
    connection.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![ROWS_READ_KEY, now.to_string()],
    )?;
    Ok(())
}

/// Writes again each mirror file that is not the text of its row: a topic file, and the
/// file of a pending note. No text goes from a file to a row here.
pub(super) fn repair_mirror(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    now: i64,
) -> Result<()> {
    follow_ledgers(connection, now)?;
    for topic in drawn_topics(connection)? {
        let relative = topic_path(&topic.slug);
        if is_excluded(connection, &path_text(&relative)?)? {
            continue;
        }
        let path = scope_dir.join(&relative);
        let on_disk = std::fs::read(&path).ok().map(|bytes| content_hash(&bytes));
        if on_disk.is_some() && on_disk == topic.file_hash {
            continue;
        }
        write_mirror(&path, &topic.text)?;
        set_file_hash(
            connection,
            &topic.slug,
            &content_hash(topic.text.as_bytes()),
        )?;
    }
    let pending = connection
        .prepare(
            "SELECT source_path, content_hash, content FROM memory_observations
             WHERE archived_at IS NULL AND removed_at IS NULL AND content IS NOT NULL",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source_path, hash, text) in pending {
        if !source_path.starts_with(INBOX) || is_excluded(connection, &source_path)? {
            continue;
        }
        let path = scope_dir.join(&source_path);
        let on_disk = std::fs::read(&path).ok().map(|bytes| content_hash(&bytes));
        if on_disk.as_deref() != Some(hash.as_str()) {
            write_mirror(&path, &text)?;
        }
    }
    Ok(())
}

fn rows_were_read(connection: &rusqlite::Connection) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key = ?1)",
        params![ROWS_READ_KEY],
        |row| row.get(0),
    )
}

/// Brings a scope and its rows in line. A scope that was never read becomes rows, from its
/// files. A scope that was read keeps its rows, and each file that differs is drawn again.
pub(super) fn bring_in_line(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    now: i64,
) -> Result<()> {
    if rows_were_read(connection)? {
        repair_mirror(connection, scope_dir, now)
    } else {
        import_files(connection, scope_dir, now)
    }
}

/// True when a reader may trust the files of this scope only where they are
/// the text of a row.
pub(crate) fn is_row_backed(connection: &rusqlite::Connection) -> bool {
    rows_were_read(connection).unwrap_or(false)
}

/// The hash each mirror file of a scope must have: a topic file, and the file of a pending
/// note. A file with another hash, or a file with no entry, is not memory.
pub(crate) fn mirror_hashes(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<std::collections::BTreeMap<String, String>> {
    let mut statement = connection.prepare(
        "SELECT 'topics/' || slug || '.md', file_hash FROM memory_topics
         WHERE file_hash IS NOT NULL
         UNION ALL
         SELECT source_path, content_hash FROM memory_observations
         WHERE archived_at IS NULL AND removed_at IS NULL AND content IS NOT NULL",
    )?;
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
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

/// Opens the state database of a scope with every table in place, in one transaction.
pub(super) fn with_schema<T>(
    scope_dir: &Path,
    run: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<Option<T>> {
    let Some(mut connection) = open_state(scope_dir)? else {
        return Ok(None);
    };
    with_schema_on(&mut connection, run).map(Some)
}

fn with_schema_on<T>(
    connection: &mut rusqlite::Connection,
    run: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    )?;
    super::ensure_schema(&transaction)?;
    crate::v2_maintenance::migrate_v2_hardening(&transaction)
        .map_err(|error| V2ConsolidationError::Convergence(Box::new(error)))?;
    let value = run(&transaction)?;
    transaction.commit()?;
    Ok(value)
}

/// Brings a scope and its rows in line when no writer holds the database. A writer that
/// holds it brings the files in line itself, so this does not wait for it.
pub(crate) fn sync_scope_rows_if_free(scope_dir: &Path, now: i64) -> Result<()> {
    let Some(mut connection) = open_state(scope_dir)? else {
        return Ok(());
    };
    connection.busy_timeout(std::time::Duration::ZERO)?;
    let synced = with_schema_on(&mut connection, |transaction| {
        bring_in_line(transaction, scope_dir, now)
    });
    match synced {
        Err(V2ConsolidationError::Database(rusqlite::Error::SqliteFailure(error, _)))
            if matches!(
                error.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Brings a scope and its rows in line: see `bring_in_line`. A scope with no state database
/// is left alone.
pub fn sync_scope_rows(scope_dir: &Path, now: i64) -> Result<()> {
    with_schema(scope_dir, |transaction| {
        bring_in_line(transaction, scope_dir, now)
    })?;
    Ok(())
}

/// Reads every file of a scope directory into its rows. Only a test starts
/// this, to store a topic the way an earlier version left it.
#[cfg(any(test, feature = "test-support"))]
pub fn import_scope_rows(scope_dir: &Path, now: i64) -> Result<()> {
    with_schema(scope_dir, |transaction| {
        import_files(transaction, scope_dir, now)
    })?;
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn warn_out_of_line(scope_dir: &Path, error: &V2ConsolidationError) {
    tracing::warn!(
        target: crate::MEMORY_LOG_TARGET,
        scope = %scope_dir.display(),
        %error,
        "memory rows and files of a scope could not be brought in line"
    );
}

/// Records a the host wrote to the inbox for the user, as a row. The file
/// stands when this fails, and the next first read of the scope takes it in.
pub(crate) fn record_note_file(scope_dir: &Path, path: &Path, text: &str) {
    let Ok(relative) = path.strip_prefix(scope_dir).map(Path::to_path_buf) else {
        return;
    };
    let now = unix_now();
    let recorded = with_schema(scope_dir, |transaction| {
        let hash = content_hash(text.as_bytes());
        record_observation(transaction, &path_text(&relative)?, &hash, text, None, now)?;
        Ok(())
    });
    if let Err(error) = recorded {
        warn_out_of_line(scope_dir, &error);
    }
}

/// Takes a forgotten file out of the rows. A topic loses every live fact. A note loses its
/// text. The rows stay, so nothing puts the file back.
pub(crate) fn forget_rows(scope_dir: &Path, relative_path: &str) {
    let relative = relative_path.replace('\\', "/");
    let now = unix_now();
    let forgotten = with_schema(scope_dir, |transaction| {
        let slug = relative
            .strip_prefix("topics/")
            .and_then(|name| name.strip_suffix(".md"));
        match slug {
            Some(slug) => retire_topic(transaction, slug, now)?,
            None => {
                transaction.execute(
                    "UPDATE memory_observations
                     SET content = NULL, removed_at = COALESCE(removed_at, ?2)
                     WHERE source_path = ?1 OR archive_path = ?1",
                    params![relative, now],
                )?;
            }
        }
        Ok(())
    });
    if let Err(error) = forgotten {
        warn_out_of_line(scope_dir, &error);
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
/// The tree has the layout of a scope directory.
pub fn export_scope_rows(scope_dir: &Path, out_dir: &Path) -> Result<ScopeRowCounts> {
    export_scope(scope_dir, out_dir, false)
}

/// `export_scope_rows`, with the retired facts in `tombstones.json`. With `topics_only`,
/// no note is written.
fn export_scope(scope_dir: &Path, out_dir: &Path, topics_only: bool) -> Result<ScopeRowCounts> {
    let mut counts = ScopeRowCounts::default();
    let Some(connection) = open_state(scope_dir)? else {
        return Ok(counts);
    };
    for topic in drawn_topics(&connection)? {
        write_mirror(&out_dir.join(topic_path(&topic.slug)), &topic.text)?;
        counts.topics += 1;
        counts.facts += topic.facts;
    }
    let sidecar = serde_json::to_string_pretty(&sidecar(&connection)?)
        .map_err(|error| V2ConsolidationError::Invalid(error.to_string()))?;
    write_mirror(&out_dir.join(TOMBSTONES_FILE), &format!("{sidecar}\n"))?;
    counts.retired_facts = usize::try_from(connection.query_row(
        "SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NOT NULL",
        [],
        |row| row.get::<_, i64>(0),
    )?)
    .unwrap_or(0);
    if topics_only {
        return Ok(counts);
    }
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
        write_mirror(&out_dir.join(relative), &text)?;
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

/// Brings every scope under `memory_root` and its rows in line, and returns how many scopes
/// it went through. This is what reads an existing store into rows. A scope that fails is
/// logged and the others go on.
pub fn sync_all_scope_rows(memory_root: &Path, always: &[PathBuf], now: i64) -> usize {
    let mut synced = 0;
    for (_, dir) in scope_dirs(memory_root) {
        // A scope of another workspace is touched one time only, to read it into rows.
        let was_read = open_state(&dir)
            .ok()
            .flatten()
            .is_some_and(|connection| is_row_backed(&connection));
        if was_read && !always.contains(&dir) {
            continue;
        }
        match sync_scope_rows(&dir, now) {
            Ok(()) => synced += 1,
            Err(error) => warn_out_of_line(&dir, &error),
        }
    }
    synced
}

/// Writes every scope under `memory_root` as a Markdown tree under `out_dir`, one directory
/// for each scope.
pub fn export_all_scope_rows(
    memory_root: &Path,
    out_dir: &Path,
    now: i64,
) -> Result<Vec<(String, ScopeRowCounts)>> {
    export_scopes(memory_root, out_dir, &ExportOptions::default(), now)
}

/// Which scopes an export writes, and what of each.
#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// Write the topics and `tombstones.json` only, and no note.
    pub topics_only: bool,
    /// The scopes to write. Empty for every scope.
    pub scopes: Vec<String>,
}

/// Which scopes an import reads, and how.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Read the topics and `tombstones.json` only, and no note.
    pub topics_only: bool,
    /// Keep each fact that the tree lacks. Retire only what `tombstones.json` lists.
    pub merge: bool,
    /// Make the database of a scope that the tree holds and this store lacks.
    pub create_missing_scopes: bool,
    /// The scopes to read. Empty for every scope of the tree.
    pub scopes: Vec<String>,
}

/// What an import did to one scope.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ImportedScope {
    pub scope: String,
    pub created: bool,
    pub facts_added: usize,
    pub facts_retired: usize,
}

/// The name of a scope as a directory under the memory root: `global`, or
/// `workspaces/<name>`. `workspace:<name>` is the same scope as `workspaces/<name>`.
pub fn scope_names(scopes: &[String]) -> Result<Vec<String>> {
    scopes
        .iter()
        .map(|scope| {
            let scope = scope.trim();
            let workspace = scope
                .strip_prefix("workspace:")
                .or_else(|| scope.strip_prefix("workspaces/"));
            let is_name = |name: &str| {
                let mut parts = Path::new(name).components();
                matches!(parts.next(), Some(std::path::Component::Normal(_)))
                    && parts.next().is_none()
            };
            match workspace {
                None if scope == "global" => Ok("global".to_owned()),
                Some(name) if is_name(name) => Ok(format!("workspaces/{name}")),
                _ => Err(V2ConsolidationError::Invalid(format!(
                    "`{scope}` is not a scope. A scope is `global` or `workspace:<name>`"
                ))),
            }
        })
        .collect()
}

/// The names of the scopes under `memory_root` that hold a state database.
pub fn stored_scopes(memory_root: &Path) -> Vec<String> {
    scope_dirs(memory_root)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The scopes of `found` that `wanted` names. An empty `wanted` names all of them. A wanted
/// scope that is not found is an error.
fn chosen_scopes(
    found: Vec<(String, PathBuf)>,
    wanted: &[String],
) -> Result<Vec<(String, PathBuf)>> {
    let wanted = scope_names(wanted)?;
    if wanted.is_empty() {
        return Ok(found);
    }
    if let Some(missing) = wanted
        .iter()
        .find(|name| !found.iter().any(|(found, _)| found == *name))
    {
        return Err(V2ConsolidationError::Invalid(format!(
            "scope `{missing}` is not there"
        )));
    }
    Ok(found
        .into_iter()
        .filter(|(name, _)| wanted.contains(name))
        .collect())
}

/// Writes the chosen scopes under `memory_root` as a Markdown tree under `out_dir`, one
/// directory for each scope.
pub fn export_scopes(
    memory_root: &Path,
    out_dir: &Path,
    options: &ExportOptions,
    now: i64,
) -> Result<Vec<(String, ScopeRowCounts)>> {
    let mut exported = Vec::new();
    for (name, dir) in chosen_scopes(scope_dirs(memory_root), &options.scopes)? {
        sync_scope_rows(&dir, now)?;
        let counts = export_scope(&dir, &out_dir.join(&name), options.topics_only)?;
        exported.push((name, counts));
    }
    Ok(exported)
}

/// The scope directories of an exported tree: the global scope, then each workspace by name.
fn tree_scopes(from_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut scopes = vec![("global".to_owned(), from_dir.join("global"))];
    let workspaces = from_dir.join("workspaces");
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
    scopes.retain(|(_, dir)| dir.is_dir());
    scopes
}

fn fact_counts(connection: &rusqlite::Connection) -> rusqlite::Result<(i64, i64)> {
    connection.query_row(
        "SELECT COUNT(*), COUNT(retired_at) FROM memory_facts",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// Takes one exported scope into the rows. Each topic of the tree makes its rows state what
/// its file states. Each inbox note of the tree becomes a pending row, or brings the pending
/// row of that path in line. Nothing that the tree lacks changes: an old export removes
/// no newer memory.
fn import_tree(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    source: &Path,
    options: &ImportOptions,
    now: i64,
) -> Result<(usize, usize)> {
    bring_in_line(connection, scope_dir, now)?;
    let (rows_before, retired_before) = fact_counts(connection)?;
    let mut topics = Vec::new();
    for (name, path) in markdown_files(&source.join("topics"))? {
        if is_excluded(connection, &format!("topics/{name}"))? {
            continue;
        }
        let (Some(slug), Some(text)) = (
            Path::new(&name).file_stem().and_then(|stem| stem.to_str()),
            read_text(&path, MAX_TOPIC_FILE_BYTES),
        ) else {
            continue;
        };
        topics.push(TopicFile {
            slug: slug.to_owned(),
            text,
        });
    }
    if options.merge {
        let listed = match std::fs::read_to_string(source.join(TOMBSTONES_FILE)) {
            Ok(text) => serde_json::from_str::<SyncSidecar>(&text).map_err(|error| {
                V2ConsolidationError::Invalid(format!(
                    "{} is not a tombstone list: {error}",
                    source.join(TOMBSTONES_FILE).display()
                ))
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SyncSidecar::default(),
            Err(error) => return Err(io_error(source.join(TOMBSTONES_FILE), error)),
        };
        merge_topics(connection, scope_dir, &topics, &listed, now)?;
    } else {
        take_in_topics(connection, &topics, now)?;
    }
    let notes = if options.topics_only {
        Vec::new()
    } else {
        markdown_files(&source.join(INBOX))?
    };
    for (name, path) in notes {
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
        // A was archived or forgotten since the export stays as it is.
        let known: Option<(String, bool)> = connection
            .query_row(
                "SELECT content_hash, archived_at IS NULL AND removed_at IS NULL
                 FROM memory_observations WHERE source_path = ?1",
                params![relative],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match known {
            Some((_, false)) => {}
            Some((known_hash, true)) if known_hash == hash => {}
            _ => {
                record_observation(connection, &relative, &hash, &text, None, now)?;
            }
        }
    }
    repair_mirror(connection, scope_dir, now)?;
    let (rows_after, retired_after) = fact_counts(connection)?;
    Ok((
        usize::try_from(rows_after - rows_before).unwrap_or(0),
        usize::try_from(retired_after - retired_before).unwrap_or(0),
    ))
}

/// Takes an exported tree back in, one scope of `memory_root` for each directory of that
/// name under `from_dir`. A fact that a topic of the tree still states keeps its row. A
/// fact that the topic dropped is retired. Returns the scopes it took in.
pub fn import_all_scope_rows(memory_root: &Path, from_dir: &Path, now: i64) -> Result<Vec<String>> {
    Ok(
        import_scopes(memory_root, from_dir, &ImportOptions::default(), now)?
            .into_iter()
            .map(|scope| scope.scope)
            .collect(),
    )
}

/// Takes the chosen scopes of an exported tree into the rows under `memory_root`.
pub fn import_scopes(
    memory_root: &Path,
    from_dir: &Path,
    options: &ImportOptions,
    now: i64,
) -> Result<Vec<ImportedScope>> {
    let mut imported = Vec::new();
    for (name, source) in chosen_scopes(tree_scopes(from_dir), &options.scopes)? {
        let dir = memory_root.join(&name);
        let is_missing = !dir.join("memory_state.sqlite").is_file();
        if is_missing {
            if !options.create_missing_scopes {
                continue;
            }
            let scope = if name == "global" {
                crate::v2::V2MemoryScope::Global
            } else {
                crate::v2::V2MemoryScope::Workspace
            };
            crate::ensure_scope_initialized(memory_root, &dir, scope)
                .map_err(|error| V2ConsolidationError::Convergence(Box::new(error)))?;
        }
        let (facts_added, facts_retired) = with_schema(&dir, |transaction| {
            import_tree(transaction, &dir, &source, options, now)
        })?
        .unwrap_or_default();
        imported.push(ImportedScope {
            scope: name,
            created: is_missing,
            facts_added,
            facts_retired,
        });
    }
    Ok(imported)
}
#[cfg(test)]
#[path = "v2_observation_rows_tests.rs"]
mod tests;
