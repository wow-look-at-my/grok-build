//! Topic rows. `memory_state.sqlite` holds every topic of a scope as rows
//! with foreign keys: a topic, its sections, its facts.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, TransactionBehavior, params};
use serde::Serialize;

use super::fact_markdown::{
    FactStyle, ParsedSection, bullet, parse_topic, render_topic, statement_key,
};
use super::{
    ConsolidationLease, ConsolidationResult, ConsolidationStatus, MAX_TOPIC_BYTES,
    MAX_TOPIC_OPERATIONS, Result, V2ConsolidationError, V2ConsolidationStore, content_hash,
    is_placeholder_only, is_template_token, path_text, reject_unheld_notes, specific_terms,
    stand_in_line, validate_evidence, validate_lease_tx, validate_timestamp,
};

const MAX_STATEMENT_BYTES: usize = 2048;
const MAX_TITLE_BYTES: usize = 160;
const MAX_SUMMARY_BYTES: usize = 400;
const MAX_HEADING_BYTES: usize = 120;
const MAX_SLUG_BYTES: usize = 96;
/// A fact at least this long cannot be replaced by text under a quarter of its size.
const REPLACE_GUARD_MIN_BYTES: usize = 256;
const REPLACE_GUARD_RATIO: usize = 4;
/// One plan retires at most this share of the facts it was shown, and always this many.
const RETIRE_MAX_PERCENT: usize = 25;
const RETIRE_FLOOR: usize = 3;
/// Fact text one plan is shown in full. The topics over it are listed by name.
pub const DEFAULT_SHOWN_FACT_BYTES: usize = 256 * 1024;
/// A word of a note at least this long helps choose the topics a plan is shown.
const MIN_RANK_WORD_CHARS: usize = 5;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS memory_topics (
        topic_id INTEGER PRIMARY KEY,
        slug TEXT NOT NULL UNIQUE CHECK(length(slug) > 0),
        title TEXT NOT NULL CHECK(length(trim(title)) > 0),
        summary TEXT NOT NULL,
        file_hash TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS memory_sections (
        section_id INTEGER PRIMARY KEY,
        topic_id INTEGER NOT NULL REFERENCES memory_topics(topic_id),
        heading TEXT NOT NULL,
        level INTEGER NOT NULL CHECK(level BETWEEN 1 AND 6),
        position INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS memory_sections_by_topic
        ON memory_sections(topic_id, position);
    CREATE TABLE IF NOT EXISTS memory_facts (
        fact_id INTEGER PRIMARY KEY,
        section_id INTEGER NOT NULL REFERENCES memory_sections(section_id),
        statement TEXT NOT NULL CHECK(length(trim(statement)) > 0),
        style TEXT NOT NULL CHECK(style IN ('bullet', 'block')),
        position INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        created_by TEXT REFERENCES consolidation_operations(operation_id),
        retired_at INTEGER,
        retired_by TEXT REFERENCES consolidation_operations(operation_id),
        replaced_by INTEGER REFERENCES memory_facts(fact_id),
        CHECK(replaced_by IS NULL OR retired_at IS NOT NULL),
        CHECK(retired_by IS NULL OR retired_at IS NOT NULL)
    );
    CREATE INDEX IF NOT EXISTS memory_facts_by_section
        ON memory_facts(section_id, position);
    CREATE TABLE IF NOT EXISTS memory_facts_shown (
        operation_id TEXT NOT NULL REFERENCES consolidation_operations(operation_id),
        fact_id INTEGER NOT NULL REFERENCES memory_facts(fact_id),
        PRIMARY KEY(operation_id, fact_id)
    );
    CREATE TABLE IF NOT EXISTS memory_topic_redirects (
        old_slug TEXT PRIMARY KEY,
        topic_id INTEGER NOT NULL REFERENCES memory_topics(topic_id)
    );";

pub(super) fn migrate(transaction: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    transaction.execute_batch(SCHEMA)
}

/// One change to the topic rows. Every operation cites a claimed observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactOperation {
    /// A new fact in a section of a topic that exists.
    Add {
        topic: String,
        section: String,
        statement: String,
        evidence: Vec<PathBuf>,
    },
    /// New text for one fact. The text stays as a retired row.
    Replace {
        fact: i64,
        statement: String,
        evidence: Vec<PathBuf>,
    },
    /// One fact that no longer holds.
    Retire { fact: i64, evidence: Vec<PathBuf> },
    /// One fact, put in another section or topic.
    Move {
        fact: i64,
        topic: String,
        section: String,
        evidence: Vec<PathBuf>,
    },
    /// A new topic, or a new title and summary for one that exists.
    Topic {
        topic: String,
        title: String,
        summary: String,
        evidence: Vec<PathBuf>,
    },
    /// Every fact of the sources, moved into `topic`. The source names then lead to it.
    Merge {
        sources: Vec<String>,
        topic: String,
        evidence: Vec<PathBuf>,
    },
    /// The cited observations add nothing to the topics.
    NoChange { evidence: Vec<PathBuf> },
}

impl FactOperation {
    fn evidence(&self) -> &[PathBuf] {
        match self {
            Self::Add { evidence, .. }
            | Self::Replace { evidence, .. }
            | Self::Retire { evidence, .. }
            | Self::Move { evidence, .. }
            | Self::Topic { evidence, .. }
            | Self::Merge { evidence, .. }
            | Self::NoChange { evidence } => evidence,
        }
    }

    /// The topic this operation writes into, as the plan names it.
    fn destination(&self) -> Option<&str> {
        match self {
            Self::Add { topic, .. }
            | Self::Move { topic, .. }
            | Self::Topic { topic, .. }
            | Self::Merge { topic, .. } => Some(topic),
            Self::Replace { .. } | Self::Retire { .. } | Self::NoChange { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FactView {
    pub fact: i64,
    pub statement: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SectionView {
    pub section: String,
    pub facts: Vec<FactView>,
}

/// One topic with every live fact and its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicView {
    pub topic: String,
    pub title: String,
    pub summary: String,
    pub sections: Vec<SectionView>,
}

/// One topic by name only. A plan can add to it. It cannot change a fact it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicOutline {
    pub topic: String,
    pub title: String,
    pub summary: String,
    pub sections: Vec<String>,
    pub facts: usize,
}

/// What one consolidation pass reads: the claimed observations and the topic rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactInput {
    pub operation_id: String,
    pub observations: Vec<(PathBuf, String)>,
    pub topics: Vec<TopicView>,
    pub other_topics: Vec<TopicOutline>,
}

/// One topic file as it is on disk.
pub(super) struct TopicFile {
    pub(super) slug: String,
    pub(super) text: String,
}

struct FactRow {
    fact_id: i64,
    statement: String,
    style: FactStyle,
}

struct SectionRows {
    section_id: i64,
    heading: String,
    level: u8,
    facts: Vec<FactRow>,
}

struct TopicRow {
    topic_id: i64,
    slug: String,
    title: String,
    summary: String,
    file_hash: Option<String>,
}

fn invalid(message: String) -> V2ConsolidationError {
    V2ConsolidationError::Invalid(message)
}

pub(super) fn topic_path(slug: &str) -> PathBuf {
    Path::new("topics").join(format!("{slug}.md"))
}

fn title_of_slug(slug: &str) -> String {
    let title = slug.replace(['-', '_'], " ");
    let title = title.trim();
    if title.is_empty() {
        slug.to_owned()
    } else {
        title.to_owned()
    }
}

fn topic_row(connection: &rusqlite::Connection, slug: &str) -> Result<Option<TopicRow>> {
    Ok(connection
        .query_row(
            "SELECT topic_id, slug, title, summary, file_hash FROM memory_topics WHERE slug = ?1",
            params![slug],
            read_topic_row,
        )
        .optional()?)
}

fn topic_row_by_id(connection: &rusqlite::Connection, topic_id: i64) -> Result<TopicRow> {
    Ok(connection.query_row(
        "SELECT topic_id, slug, title, summary, file_hash FROM memory_topics
         WHERE topic_id = ?1",
        params![topic_id],
        read_topic_row,
    )?)
}

fn read_topic_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TopicRow> {
    Ok(TopicRow {
        topic_id: row.get(0)?,
        slug: row.get(1)?,
        title: row.get(2)?,
        summary: row.get(3)?,
        file_hash: row.get(4)?,
    })
}

/// The topic a plan means by `slug`: the topic of that name, or the one that took it in.
fn resolve_topic(connection: &rusqlite::Connection, slug: &str) -> Result<Option<i64>> {
    if let Some(row) = topic_row(connection, slug)? {
        return Ok(Some(row.topic_id));
    }
    Ok(connection
        .query_row(
            "SELECT topic_id FROM memory_topic_redirects WHERE old_slug = ?1",
            params![slug],
            |row| row.get(0),
        )
        .optional()?)
}

/// Every section of a topic in file order, each with its live facts.
fn topic_sections(connection: &rusqlite::Connection, topic_id: i64) -> Result<Vec<SectionRows>> {
    let mut sections = connection
        .prepare(
            "SELECT section_id, heading, level FROM memory_sections
             WHERE topic_id = ?1 ORDER BY position, section_id",
        )?
        .query_map(params![topic_id], |row| {
            Ok(SectionRows {
                section_id: row.get(0)?,
                heading: row.get(1)?,
                level: row.get(2)?,
                facts: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let by_id: HashMap<i64, usize> = sections
        .iter()
        .enumerate()
        .map(|(index, section)| (section.section_id, index))
        .collect();
    let mut statement = connection.prepare(
        "SELECT f.section_id, f.fact_id, f.statement, f.style
         FROM memory_facts f JOIN memory_sections s ON s.section_id = f.section_id
         WHERE s.topic_id = ?1 AND f.retired_at IS NULL
         ORDER BY f.position, f.fact_id",
    )?;
    let facts = statement.query_map(params![topic_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            FactRow {
                fact_id: row.get(1)?,
                statement: row.get(2)?,
                style: FactStyle::from_sql(&row.get::<_, String>(3)?),
            },
        ))
    })?;
    for fact in facts {
        let (section_id, fact) = fact?;
        if let Some(section) = by_id
            .get(&section_id)
            .and_then(|index| sections.get_mut(*index))
        {
            section.facts.push(fact);
        }
    }
    Ok(sections)
}

fn insert_section(
    connection: &rusqlite::Connection,
    topic_id: i64,
    heading: &str,
    level: u8,
    position: i64,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO memory_sections(topic_id, heading, level, position)
         VALUES (?1, ?2, ?3, ?4)",
        params![topic_id, heading, level, position],
    )?;
    Ok(connection.last_insert_rowid())
}

/// The section of that heading, made at the end of the topic when there is none. The text
/// before the first heading has the empty heading and comes first.
fn section_for(
    connection: &rusqlite::Connection,
    topic_id: i64,
    heading: &str,
    level: u8,
) -> Result<i64> {
    let found = connection
        .query_row(
            "SELECT section_id FROM memory_sections
             WHERE topic_id = ?1 AND lower(heading) = lower(?2)
             ORDER BY position, section_id LIMIT 1",
            params![topic_id, heading],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(section_id) = found {
        return Ok(section_id);
    }
    let edge = if heading.is_empty() {
        "COALESCE(MIN(position), 0) - 1"
    } else {
        "COALESCE(MAX(position), -1) + 1"
    };
    let position: i64 = connection.query_row(
        &format!("SELECT {edge} FROM memory_sections WHERE topic_id = ?1"),
        params![topic_id],
        |row| row.get(0),
    )?;
    insert_section(connection, topic_id, heading, level, position)
}

fn next_fact_position(connection: &rusqlite::Connection, section_id: i64) -> Result<i64> {
    Ok(connection.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM memory_facts WHERE section_id = ?1",
        params![section_id],
        |row| row.get(0),
    )?)
}

fn insert_fact(
    connection: &rusqlite::Connection,
    section_id: i64,
    statement: &str,
    style: FactStyle,
    position: i64,
    now: i64,
    operation_id: Option<&str>,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO memory_facts(section_id, statement, style, position, created_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            section_id,
            statement,
            style.as_sql(),
            position,
            now,
            operation_id
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

fn retire_fact(
    connection: &rusqlite::Connection,
    fact_id: i64,
    now: i64,
    operation_id: Option<&str>,
    replaced_by: Option<i64>,
) -> Result<()> {
    connection.execute(
        "UPDATE memory_facts SET retired_at = ?2, retired_by = ?3, replaced_by = ?4
         WHERE fact_id = ?1 AND retired_at IS NULL",
        params![fact_id, now, operation_id, replaced_by],
    )?;
    Ok(())
}

/// Brings the rows in line with the topic files. A file with no topic row is read in. A
/// file that changed outside these rows is read again: a fact it still states keeps its
/// row, a fact it dropped is retired. A topic whose file is gone keeps its rows, retired.
pub(super) fn sync_files(
    connection: &rusqlite::Connection,
    files: &[TopicFile],
    now: i64,
) -> Result<()> {
    for file in files {
        // A stand-in file states no fact. The rows keep what the topic said, and the next
        // plan that changes the topic draws the file from them.
        if is_placeholder_only(&file.text) {
            continue;
        }
        let hash = content_hash(file.text.as_bytes());
        match topic_row(connection, &file.slug)? {
            None => import_topic(connection, file, &hash, now)?,
            Some(row) if row.file_hash.as_deref() == Some(hash.as_str()) => {}
            Some(row) => reconcile_topic(connection, &row, file, &hash, now)?,
        }
    }
    let on_disk: BTreeSet<&str> = files.iter().map(|file| file.slug.as_str()).collect();
    let drawn = connection
        .prepare("SELECT topic_id, slug FROM memory_topics WHERE file_hash IS NOT NULL")?
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (topic_id, slug) in drawn {
        if on_disk.contains(slug.as_str()) {
            continue;
        }
        connection.execute(
            "UPDATE memory_facts SET retired_at = ?2
             WHERE retired_at IS NULL AND section_id IN (
                 SELECT section_id FROM memory_sections WHERE topic_id = ?1
             )",
            params![topic_id, now],
        )?;
        connection.execute(
            "UPDATE memory_topics SET file_hash = NULL, updated_at = ?2 WHERE topic_id = ?1",
            params![topic_id, now],
        )?;
    }
    Ok(())
}

fn import_topic(
    connection: &rusqlite::Connection,
    file: &TopicFile,
    hash: &str,
    now: i64,
) -> Result<()> {
    let parsed = parse_topic(&file.text);
    let title = parsed
        .title
        .clone()
        .unwrap_or_else(|| title_of_slug(&file.slug));
    connection.execute(
        "DELETE FROM memory_topic_redirects WHERE old_slug = ?1",
        params![file.slug],
    )?;
    connection.execute(
        "INSERT INTO memory_topics(slug, title, summary, file_hash, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![file.slug, title, parsed.summary, hash, now],
    )?;
    let topic_id = connection.last_insert_rowid();
    for (position, section) in parsed.sections.iter().enumerate() {
        if section.facts.is_empty() {
            continue;
        }
        let section_id = insert_section(
            connection,
            topic_id,
            &section.heading,
            section.level,
            position as i64,
        )?;
        for (index, (statement, style)) in section.facts.iter().enumerate() {
            insert_fact(
                connection,
                section_id,
                statement,
                *style,
                index as i64,
                now,
                None,
            )?;
        }
    }
    Ok(())
}

fn reconcile_topic(
    connection: &rusqlite::Connection,
    row: &TopicRow,
    file: &TopicFile,
    hash: &str,
    now: i64,
) -> Result<()> {
    let parsed = parse_topic(&file.text);
    let existing = topic_sections(connection, row.topic_id)?;
    let mut live: HashMap<String, Vec<i64>> = HashMap::new();
    for fact in existing.iter().flat_map(|section| &section.facts) {
        live.entry(statement_key(&fact.statement))
            .or_default()
            .push(fact.fact_id);
    }
    let mut kept_sections = BTreeSet::new();
    for (position, section) in parsed.sections.iter().enumerate() {
        if section.facts.is_empty() {
            continue;
        }
        let position = position as i64;
        let known = existing.iter().find(|old| {
            !kept_sections.contains(&old.section_id)
                && old.heading == section.heading
                && old.level == section.level
        });
        let section_id = match known {
            Some(old) => {
                connection.execute(
                    "UPDATE memory_sections SET position = ?2 WHERE section_id = ?1",
                    params![old.section_id, position],
                )?;
                old.section_id
            }
            None => insert_section(
                connection,
                row.topic_id,
                &section.heading,
                section.level,
                position,
            )?,
        };
        kept_sections.insert(section_id);
        for (index, (statement, style)) in section.facts.iter().enumerate() {
            let same = live
                .get_mut(&statement_key(statement))
                .filter(|ids| !ids.is_empty())
                .map(|ids| ids.remove(0));
            match same {
                Some(fact_id) => {
                    connection.execute(
                        "UPDATE memory_facts
                         SET section_id = ?2, statement = ?3, style = ?4, position = ?5
                         WHERE fact_id = ?1",
                        params![fact_id, section_id, statement, style.as_sql(), index as i64],
                    )?;
                }
                None => {
                    insert_fact(
                        connection,
                        section_id,
                        statement,
                        *style,
                        index as i64,
                        now,
                        None,
                    )?;
                }
            }
        }
    }
    for fact_id in live.into_values().flatten() {
        retire_fact(connection, fact_id, now, None, None)?;
    }
    let after = parsed.sections.len() as i64;
    for old in &existing {
        if kept_sections.contains(&old.section_id) {
            continue;
        }
        // A section that only retired facts name stays for them, after the live ones.
        connection.execute(
            "DELETE FROM memory_sections WHERE section_id = ?1
             AND NOT EXISTS (SELECT 1 FROM memory_facts WHERE section_id = ?1)",
            params![old.section_id],
        )?;
        connection.execute(
            "UPDATE memory_sections SET position = position + ?2 WHERE section_id = ?1",
            params![old.section_id, after],
        )?;
    }
    connection.execute(
        "UPDATE memory_topics SET title = ?2, summary = ?3, file_hash = ?4, updated_at = ?5
         WHERE topic_id = ?1",
        params![
            row.topic_id,
            parsed.title.as_deref().unwrap_or(&row.title),
            parsed.summary,
            hash,
            now
        ],
    )?;
    Ok(())
}

/// The topics one plan reads, and the facts it may change. A scope with more fact text
/// than `max_shown_bytes` shows in full the topics that share the most terms with the
/// claimed observations. The other topics are listed by name.
pub(super) fn views(
    connection: &rusqlite::Connection,
    operation_id: &str,
    observations: &[(PathBuf, String)],
    max_shown_bytes: usize,
) -> Result<(Vec<TopicView>, Vec<TopicOutline>)> {
    let rows = connection
        .prepare(
            "SELECT topic_id, slug, title, summary, file_hash FROM memory_topics ORDER BY slug",
        )?
        .query_map([], read_topic_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut topics = Vec::new();
    for row in rows {
        let sections: Vec<SectionRows> = topic_sections(connection, row.topic_id)?
            .into_iter()
            .filter(|section| !section.facts.is_empty())
            .collect();
        if sections.is_empty() {
            continue;
        }
        topics.push((row, sections));
    }
    let bytes = |sections: &[SectionRows]| -> usize {
        sections
            .iter()
            .flat_map(|section| &section.facts)
            .map(|fact| fact.statement.len())
            .sum()
    };
    let total: usize = topics.iter().map(|(_, sections)| bytes(sections)).sum();
    let mut shown: BTreeSet<i64> = topics.iter().map(|(row, _)| row.topic_id).collect();
    if total > max_shown_bytes {
        let terms = rank_terms(observations);
        let mut ranked: Vec<(usize, &str, i64, usize)> = topics
            .iter()
            .map(|(row, sections)| {
                let mut text = format!("{}\n{}\n", row.title, row.summary).to_lowercase();
                for fact in sections.iter().flat_map(|section| &section.facts) {
                    text.push_str(&fact.statement.to_lowercase());
                    text.push('\n');
                }
                let score = terms
                    .iter()
                    .filter(|term| text.contains(term.as_str()))
                    .count();
                (score, row.slug.as_str(), row.topic_id, bytes(sections))
            })
            .collect();
        ranked.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(right.1)));
        shown.clear();
        let mut used = 0usize;
        for (_, _, topic_id, size) in ranked {
            if !shown.is_empty() && used + size > max_shown_bytes {
                continue;
            }
            used += size;
            shown.insert(topic_id);
        }
    }

    // One operation plans at a time, so the rows of every earlier one are of no more use.
    connection.execute("DELETE FROM memory_facts_shown", [])?;
    let mut full = Vec::new();
    let mut outlines = Vec::new();
    for (row, sections) in topics {
        if !shown.contains(&row.topic_id) {
            outlines.push(TopicOutline {
                topic: row.slug,
                title: row.title,
                summary: row.summary,
                facts: sections.iter().map(|section| section.facts.len()).sum(),
                sections: sections
                    .into_iter()
                    .map(|section| section.heading)
                    .filter(|heading| !heading.is_empty())
                    .collect(),
            });
            continue;
        }
        let mut views = Vec::with_capacity(sections.len());
        for section in sections {
            let mut facts = Vec::with_capacity(section.facts.len());
            for fact in section.facts {
                connection.execute(
                    "INSERT INTO memory_facts_shown(operation_id, fact_id) VALUES (?1, ?2)",
                    params![operation_id, fact.fact_id],
                )?;
                facts.push(FactView {
                    fact: fact.fact_id,
                    statement: fact.statement,
                });
            }
            views.push(SectionView {
                section: section.heading,
                facts,
            });
        }
        full.push(TopicView {
            topic: row.slug,
            title: row.title,
            summary: row.summary,
            sections: views,
        });
    }
    Ok((full, outlines))
}

fn rank_terms(observations: &[(PathBuf, String)]) -> BTreeSet<String> {
    let mut terms = BTreeSet::new();
    for (_, text) in observations {
        let (statement, body) = crate::v2_capture::note_statement_and_body(text);
        for part in [statement, body] {
            terms.extend(specific_terms(part));
            terms.extend(
                part.split(|character: char| !character.is_alphanumeric())
                    .filter(|word| word.chars().count() >= MIN_RANK_WORD_CHARS)
                    .map(str::to_lowercase),
            );
        }
    }
    terms
}

fn clean_line(name: &str, value: &str, max_bytes: usize) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > max_bytes || value.contains(['\n', '\r']) {
        return Err(invalid(format!(
            "{name} must be one line of 1..={max_bytes} bytes"
        )));
    }
    if is_template_token(value) {
        return Err(invalid(format!(
            "{name} is {value:?}, which stands in for text that is not there"
        )));
    }
    Ok(value.to_owned())
}

fn clean_slug(slug: &str) -> Result<()> {
    let is_valid = !slug.is_empty()
        && slug.len() <= MAX_SLUG_BYTES
        && slug.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
        && slug.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        });
    if is_valid {
        return Ok(());
    }
    Err(invalid(format!(
        "`{slug}` is not a topic name. A new topic name is lowercase letters, digits and \
         hyphens, at most {MAX_SLUG_BYTES} bytes, with no `topics/` and no `.md`"
    )))
}

/// The text of one fact as a plan may write it: one statement, no heading, no stand-in.
fn clean_statement(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let raw = bullet(raw).unwrap_or(raw);
    let mut statement = String::with_capacity(raw.len());
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence {
            if line.trim().is_empty() {
                continue;
            }
            let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
            let is_heading = line
                .get(hashes..)
                .is_some_and(|rest| rest.starts_with([' ', '\t']));
            if (1..=6).contains(&hashes) && is_heading {
                return Err(invalid(format!(
                    "a statement holds the heading {line:?}. A statement is one fact: name its \
                     heading in `section`"
                )));
            }
        }
        if !statement.is_empty() {
            statement.push('\n');
        }
        statement.push_str(line.trim_end());
    }
    if statement.trim().is_empty() {
        return Err(invalid(
            "a statement is empty. To leave a fact as it is, leave it out of the plan".to_owned(),
        ));
    }
    if statement.len() > MAX_STATEMENT_BYTES {
        return Err(invalid(format!(
            "a statement is {} bytes, over the {MAX_STATEMENT_BYTES} byte limit of one fact. \
             Write it as two or more facts",
            statement.len()
        )));
    }
    if let Some(line) = stand_in_line(&statement) {
        return Err(invalid(format!(
            "a statement is {line:?}, which stands in for text that is not there. Write the \
             fact itself"
        )));
    }
    Ok(statement)
}

struct ShownFact {
    section_id: i64,
    topic_id: i64,
    statement: String,
    position: i64,
}

/// A live fact that the input of this operation showed with its id.
fn shown_fact(
    connection: &rusqlite::Connection,
    operation_id: &str,
    fact_id: i64,
) -> Result<ShownFact> {
    connection
        .query_row(
            "SELECT f.section_id, s.topic_id, f.statement, f.position
             FROM memory_facts f
             JOIN memory_sections s ON s.section_id = f.section_id
             JOIN memory_facts_shown shown
               ON shown.fact_id = f.fact_id AND shown.operation_id = ?1
             WHERE f.fact_id = ?2 AND f.retired_at IS NULL",
            params![operation_id, fact_id],
            |row| {
                Ok(ShownFact {
                    section_id: row.get(0)?,
                    topic_id: row.get(1)?,
                    statement: row.get(2)?,
                    position: row.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| {
            invalid(format!(
                "fact {fact_id} is not a fact of the input. Use only a `fact` id that \
                 `topics` lists, and use each id in one operation only"
            ))
        })
}

fn live_statement_keys(
    connection: &rusqlite::Connection,
    topic_id: i64,
) -> Result<BTreeSet<String>> {
    Ok(topic_sections(connection, topic_id)?
        .iter()
        .flat_map(|section| &section.facts)
        .map(|fact| statement_key(&fact.statement))
        .collect())
}

fn missing_topic(operation: &str, topic: &str) -> V2ConsolidationError {
    invalid(format!(
        "{operation} names topic `{topic}`, which does not exist. Name a topic of the input, \
         or put a `topic` operation with its title and summary before it"
    ))
}

/// Keeps one row of each statement a topic states more than one time.
fn fold_duplicates(
    connection: &rusqlite::Connection,
    topic_id: i64,
    now: i64,
    operation_id: &str,
) -> Result<()> {
    let mut first: HashMap<String, i64> = HashMap::new();
    for fact in topic_sections(connection, topic_id)?
        .iter()
        .flat_map(|section| &section.facts)
    {
        match first.get(&statement_key(&fact.statement)) {
            Some(kept) => {
                retire_fact(
                    connection,
                    fact.fact_id,
                    now,
                    Some(operation_id),
                    Some(*kept),
                )?;
            }
            None => {
                first.insert(statement_key(&fact.statement), fact.fact_id);
            }
        }
    }
    Ok(())
}

/// Ties a new fact to the claimed notes it came from. Each one is an observation row.
fn add_sources(
    connection: &rusqlite::Connection,
    fact_id: i64,
    evidence: &[PathBuf],
    claimed: &BTreeSet<PathBuf>,
) -> Result<()> {
    for path in evidence.iter().filter(|path| claimed.contains(*path)) {
        connection.execute(
            "INSERT OR IGNORE INTO memory_fact_sources(fact_id, observation_id)
             SELECT ?1, observation_id FROM memory_observations WHERE source_path = ?2",
            params![fact_id, path_text(path)?],
        )?;
    }
    Ok(())
}

/// Every topic that has a live fact, drawn as Markdown, with its count of live facts.
pub(super) fn drawn_topics(
    connection: &rusqlite::Connection,
) -> Result<Vec<(String, String, usize)>> {
    let rows = connection
        .prepare(
            "SELECT topic_id, slug, title, summary, file_hash FROM memory_topics ORDER BY slug",
        )?
        .query_map([], read_topic_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut drawn = Vec::new();
    for row in rows {
        let sections: Vec<ParsedSection> = topic_sections(connection, row.topic_id)?
            .into_iter()
            .map(|section| ParsedSection {
                heading: section.heading,
                level: section.level,
                facts: section
                    .facts
                    .into_iter()
                    .map(|fact| (fact.statement, fact.style))
                    .collect(),
            })
            .collect();
        let facts: usize = sections.iter().map(|section| section.facts.len()).sum();
        if facts == 0 {
            continue;
        }
        drawn.push((
            row.slug,
            render_topic(&row.title, &row.summary, &sections),
            facts,
        ));
    }
    Ok(drawn)
}

/// Applies one plan to the rows. It returns the topic files it changes: the new text of a
/// topic, or `None` for a file that goes. The caller commits or rolls back.
pub(super) fn apply(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    operation_id: &str,
    operations: &[FactOperation],
    claimed: &BTreeSet<PathBuf>,
    now: i64,
) -> Result<BTreeMap<PathBuf, Option<String>>> {
    let mut touched = BTreeSet::new();
    let mut removed = Vec::new();
    let mut unchanged = BTreeSet::new();
    let mut has_no_change = false;
    let mut retired = 0usize;
    for operation in operations {
        validate_evidence(operation.evidence(), claimed)?;
        match operation {
            FactOperation::NoChange { evidence } => {
                has_no_change = true;
                unchanged.extend(evidence.iter().cloned());
            }
            FactOperation::Topic {
                topic,
                title,
                summary,
                ..
            } => {
                let title = clean_line("a topic title", title, MAX_TITLE_BYTES)?;
                let summary = clean_line("a topic summary", summary, MAX_SUMMARY_BYTES)?;
                let topic_id = match topic_row(connection, topic)? {
                    Some(row) => {
                        connection.execute(
                            "UPDATE memory_topics SET title = ?2, summary = ?3, updated_at = ?4
                             WHERE topic_id = ?1",
                            params![row.topic_id, title, summary, now],
                        )?;
                        row.topic_id
                    }
                    None => {
                        clean_slug(topic)?;
                        connection.execute(
                            "DELETE FROM memory_topic_redirects WHERE old_slug = ?1",
                            params![topic],
                        )?;
                        connection.execute(
                            "INSERT INTO memory_topics(slug, title, summary, created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?4)",
                            params![topic, title, summary, now],
                        )?;
                        connection.last_insert_rowid()
                    }
                };
                touched.insert(topic_id);
            }
            FactOperation::Add {
                topic,
                section,
                statement,
                evidence,
            } => {
                let topic_id =
                    resolve_topic(connection, topic)?.ok_or_else(|| missing_topic("add", topic))?;
                let statement = clean_statement(statement)?;
                // A fact the topic states already is held: its notes are judged as `no_change`.
                if live_statement_keys(connection, topic_id)?.contains(&statement_key(&statement)) {
                    has_no_change = true;
                    unchanged.extend(evidence.iter().cloned());
                    continue;
                }
                let heading = section_heading(section)?;
                let section_id = section_for(connection, topic_id, &heading, 2)?;
                let fact_id = insert_fact(
                    connection,
                    section_id,
                    &statement,
                    FactStyle::of_statement(&statement),
                    next_fact_position(connection, section_id)?,
                    now,
                    Some(operation_id),
                )?;
                add_sources(connection, fact_id, evidence, claimed)?;
                touched.insert(topic_id);
            }
            FactOperation::Replace {
                fact,
                statement,
                evidence,
            } => {
                let old = shown_fact(connection, operation_id, *fact)?;
                let statement = clean_statement(statement)?;
                if statement_key(&statement) == statement_key(&old.statement) {
                    has_no_change = true;
                    unchanged.extend(evidence.iter().cloned());
                    continue;
                }
                if old.statement.len() >= REPLACE_GUARD_MIN_BYTES
                    && statement.len() * REPLACE_GUARD_RATIO < old.statement.len()
                {
                    return Err(invalid(format!(
                        "the new text of fact {fact} is {} bytes and replaces {} bytes. Repeat \
                         every part of the fact that still holds. When no part of it holds, \
                         use retire",
                        statement.len(),
                        old.statement.len()
                    )));
                }
                let fact_id = insert_fact(
                    connection,
                    old.section_id,
                    &statement,
                    FactStyle::of_statement(&statement),
                    old.position,
                    now,
                    Some(operation_id),
                )?;
                add_sources(connection, fact_id, evidence, claimed)?;
                retire_fact(connection, *fact, now, Some(operation_id), Some(fact_id))?;
                touched.insert(old.topic_id);
            }
            FactOperation::Retire { fact, .. } => {
                let old = shown_fact(connection, operation_id, *fact)?;
                retire_fact(connection, *fact, now, Some(operation_id), None)?;
                retired += 1;
                touched.insert(old.topic_id);
            }
            FactOperation::Move {
                fact,
                topic,
                section,
                ..
            } => {
                let old = shown_fact(connection, operation_id, *fact)?;
                let topic_id = resolve_topic(connection, topic)?
                    .ok_or_else(|| missing_topic("move", topic))?;
                let heading = section_heading(section)?;
                let section_id = section_for(connection, topic_id, &heading, 2)?;
                if section_id == old.section_id {
                    continue;
                }
                connection.execute(
                    "UPDATE memory_facts SET section_id = ?2, position = ?3 WHERE fact_id = ?1",
                    params![
                        fact,
                        section_id,
                        next_fact_position(connection, section_id)?
                    ],
                )?;
                touched.insert(old.topic_id);
                touched.insert(topic_id);
            }
            FactOperation::Merge { sources, topic, .. } => {
                let topic_id = resolve_topic(connection, topic)?
                    .ok_or_else(|| missing_topic("merge", topic))?;
                if sources.is_empty() {
                    return Err(invalid(
                        "merge requires one or more source topics".to_owned(),
                    ));
                }
                for source in sources {
                    let Some(row) = topic_row(connection, source)? else {
                        // A source another merge took in is in its place already.
                        if resolve_topic(connection, source)?.is_some() {
                            continue;
                        }
                        return Err(missing_topic("merge", source));
                    };
                    if row.topic_id == topic_id {
                        continue;
                    }
                    merge_topic(connection, &row, topic_id)?;
                    touched.remove(&row.topic_id);
                    removed.push((row.slug, row.file_hash));
                }
                fold_duplicates(connection, topic_id, now, operation_id)?;
                touched.insert(topic_id);
            }
        }
    }

    let shown: usize = connection.query_row(
        "SELECT COUNT(*) FROM memory_facts_shown WHERE operation_id = ?1",
        params![operation_id],
        |row| row.get::<_, i64>(0),
    )? as usize;
    let retire_limit = (shown * RETIRE_MAX_PERCENT / 100).max(RETIRE_FLOOR);
    if retired > retire_limit {
        return Err(invalid(format!(
            "the plan retires {retired} facts, and one plan retires at most {retire_limit}. \
             Retire only a fact that a claimed observation contradicts or reports as finished. \
             Leave every other fact as it is"
        )));
    }

    let mut changes = BTreeMap::new();
    for (slug, file_hash) in removed {
        if let Some(hash) = file_hash {
            reject_outside_change(scope_dir, &slug, Some(&hash))?;
            changes.insert(topic_path(&slug), None);
        }
    }
    for topic_id in touched {
        let row = topic_row_by_id(connection, topic_id)?;
        let sections: Vec<ParsedSection> = topic_sections(connection, topic_id)?
            .into_iter()
            .map(|section| ParsedSection {
                heading: section.heading,
                level: section.level,
                facts: section
                    .facts
                    .into_iter()
                    .map(|fact| (fact.statement, fact.style))
                    .collect(),
            })
            .collect();
        let path = topic_path(&row.slug);
        // A name that a merge freed in this plan was checked with the topic that held it.
        if !changes.contains_key(&path) {
            reject_outside_change(scope_dir, &row.slug, row.file_hash.as_deref())?;
        }
        if sections.iter().all(|section| section.facts.is_empty()) {
            // A topic with no live fact has no file.
            if row.file_hash.is_some() {
                changes.insert(path, None);
            } else {
                changes.remove(&path);
            }
            connection.execute(
                "UPDATE memory_topics SET file_hash = NULL, updated_at = ?2 WHERE topic_id = ?1",
                params![topic_id, now],
            )?;
            continue;
        }
        let text = render_topic(&row.title, &row.summary, &sections);
        if text.len() > MAX_TOPIC_BYTES {
            return Err(invalid(format!(
                "topic `{}` would hold {} bytes, over the {MAX_TOPIC_BYTES} byte limit of one \
                 topic. Make a new topic for one part of it and move facts there",
                row.slug,
                text.len()
            )));
        }
        let hash = content_hash(text.as_bytes());
        if row.file_hash.as_deref() == Some(hash.as_str()) {
            continue;
        }
        connection.execute(
            "UPDATE memory_topics SET file_hash = ?2, updated_at = ?3 WHERE topic_id = ?1",
            params![topic_id, hash, now],
        )?;
        changes.insert(path, Some(text));
    }

    if changes.is_empty() && !has_no_change {
        return Err(invalid(
            "the plan changes no topic. Add, replace, retire or move a fact, or return one \
             no_change operation that cites the observations"
                .to_owned(),
        ));
    }
    if !unchanged.is_empty() {
        let mut held = String::new();
        let mut statement = connection.prepare(
            "SELECT title || char(10) || summary FROM memory_topics
             UNION ALL
             SELECT statement FROM memory_facts WHERE retired_at IS NULL",
        )?;
        for text in statement.query_map([], |row| row.get::<_, String>(0))? {
            held.push_str(&text?.to_lowercase());
            held.push('\n');
        }
        reject_unheld_notes(
            scope_dir,
            &unchanged,
            &held,
            "write its facts into a topic with add",
        )?;
    }
    Ok(changes)
}

/// Refuses a plan for a topic whose file changed after the rows were brought in line with
/// it. The plan was made from the rows, so its text would overwrite that change.
fn reject_outside_change(scope_dir: &Path, slug: &str, file_hash: Option<&str>) -> Result<()> {
    let path = scope_dir.join(topic_path(slug));
    let on_disk = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => return Err(super::io_error(&path, source)),
    };
    let is_unchanged = match (&on_disk, file_hash) {
        (None, None) => true,
        (Some(bytes), Some(hash)) => content_hash(bytes) == hash,
        _ => false,
    };
    // A stand-in file holds no text to lose.
    let is_stand_in = on_disk
        .as_deref()
        .is_some_and(|bytes| std::str::from_utf8(bytes).is_ok_and(is_placeholder_only));
    if is_unchanged || is_stand_in {
        return Ok(());
    }
    Err(V2ConsolidationError::Conflict(format!(
        "topic `{slug}` changed on disk after this pass read it"
    )))
}

fn section_heading(section: &str) -> Result<String> {
    let section = section.trim().trim_start_matches('#').trim();
    if section.is_empty() {
        return Ok(String::new());
    }
    clean_line("a section", section, MAX_HEADING_BYTES)
}

/// Moves every fact of `source` into `topic_id`, live and retired, and leaves its name as
/// a redirect.
fn merge_topic(connection: &rusqlite::Connection, source: &TopicRow, topic_id: i64) -> Result<()> {
    let sections = connection
        .prepare(
            "SELECT section_id, heading, level FROM memory_sections
             WHERE topic_id = ?1 ORDER BY position, section_id",
        )?
        .query_map(params![source.topic_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u8>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (section_id, heading, level) in sections {
        let destination = section_for(connection, topic_id, &heading, level)?;
        let offset = next_fact_position(connection, destination)?;
        connection.execute(
            "UPDATE memory_facts SET section_id = ?2, position = position + ?3
             WHERE section_id = ?1",
            params![section_id, destination, offset],
        )?;
        connection.execute(
            "DELETE FROM memory_sections WHERE section_id = ?1",
            params![section_id],
        )?;
    }
    connection.execute(
        "UPDATE memory_topic_redirects SET topic_id = ?2 WHERE topic_id = ?1",
        params![source.topic_id, topic_id],
    )?;
    connection.execute(
        "DELETE FROM memory_topics WHERE topic_id = ?1",
        params![source.topic_id],
    )?;
    connection.execute(
        "INSERT INTO memory_topic_redirects(old_slug, topic_id) VALUES (?1, ?2)
         ON CONFLICT(old_slug) DO UPDATE SET topic_id = excluded.topic_id",
        params![source.slug, topic_id],
    )?;
    Ok(())
}

impl V2ConsolidationStore {
    /// Reads the claimed observations and brings the topic rows in line with the files.
    pub fn fact_input(
        &self,
        lease: &ConsolidationLease,
        now: i64,
        max_shown_bytes: usize,
    ) -> Result<FactInput> {
        self.validate_lease(lease, now)?;
        let observations = self.read_claimed_observations(lease)?;
        let files = self.read_topic_files()?;
        let mut connection = self.open_state()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_lease_tx(&transaction, lease, now)?;
        sync_files(&transaction, &files, now)?;
        super::observation_rows::sync_observations(&transaction, &self.scope_dir, now)?;
        // Each claimed note is an observation row from here on.
        transaction.execute(
            "UPDATE consolidation_claim_items SET observation_id = (
                 SELECT observation_id FROM memory_observations o
                 WHERE o.source_path = REPLACE(consolidation_claim_items.source_path, char(92), '/')
             ) WHERE operation_id = ?1",
            params![lease.operation_id],
        )?;
        let (topics, other_topics) = views(
            &transaction,
            &lease.operation_id,
            &observations,
            max_shown_bytes,
        )?;
        transaction.commit()?;
        Ok(FactInput {
            operation_id: lease.operation_id.clone(),
            observations,
            topics,
            other_topics,
        })
    }

    /// Says whether `commit_facts` accepts this plan. It keeps nothing and keeps the lease.
    pub fn check_fact_plan(
        &self,
        lease: &ConsolidationLease,
        operations: &[FactOperation],
    ) -> Result<()> {
        self.fact_changes(lease, operations).map(|_| ())
    }

    /// Writes the plan to the rows, draws the changed topics, archives the claim.
    pub fn commit_facts(
        &self,
        lease: &ConsolidationLease,
        operations: &[FactOperation],
        now: i64,
    ) -> Result<ConsolidationResult> {
        validate_timestamp(now)?;
        if let Some(result) = self.completed_result(lease)? {
            return Ok(result);
        }
        self.validate_fact_plan(operations)?;
        {
            let mut connection = self.open_state()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            validate_lease_tx(&transaction, lease, now)?;
            let is_planned = transaction.query_row(
                "SELECT plan_hash IS NOT NULL FROM consolidation_operations
                 WHERE operation_id = ?1",
                params![lease.operation_id],
                |row| row.get::<_, bool>(0),
            )?;
            // A plan that is durable already changed the rows in the same transaction.
            if !is_planned {
                let changes = apply(
                    &transaction,
                    &self.scope_dir,
                    &lease.operation_id,
                    operations,
                    &claimed_paths(lease),
                    now,
                )?;
                super::persist_plan(&transaction, lease, &changes)?;
            }
            transaction.commit()?;
        }
        self.apply_and_archive(lease, now)?;
        self.converge_operation(&lease.operation_id)?;
        self.finish_operation(lease, now, ConsolidationStatus::Committed)
    }

    /// Checks a shadow plan and releases its claim. No row and no topic changes.
    pub fn complete_shadow_facts(
        &self,
        lease: &ConsolidationLease,
        operations: &[FactOperation],
        now: i64,
    ) -> Result<ConsolidationResult> {
        let result = validate_timestamp(now)
            .and_then(|()| self.fact_changes(lease, operations))
            .and_then(|changes| self.finish_shadow(lease, changes.into_keys().collect(), now));
        if let Err(error) = &result {
            let _ = self.fail_retryable(lease, now, &error.to_string());
        }
        result
    }

    /// The topic files the plan would change. The rows are rolled back.
    fn fact_changes(
        &self,
        lease: &ConsolidationLease,
        operations: &[FactOperation],
    ) -> Result<BTreeMap<PathBuf, Option<String>>> {
        self.validate_fact_plan(operations)?;
        let mut connection = self.open_state()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        apply(
            &transaction,
            &self.scope_dir,
            &lease.operation_id,
            operations,
            &claimed_paths(lease),
            self.clock.now_unix_seconds(),
        )
    }

    fn validate_fact_plan(&self, operations: &[FactOperation]) -> Result<()> {
        if operations.len() > MAX_TOPIC_OPERATIONS {
            return Err(invalid(format!(
                "plan exceeds the {MAX_TOPIC_OPERATIONS}-operation limit"
            )));
        }
        let named: BTreeSet<&str> = operations
            .iter()
            .filter_map(FactOperation::destination)
            .collect();
        for slug in named {
            self.validate_topic_path(&topic_path(slug))?;
        }
        Ok(())
    }

    /// Every topic file of the scope that memory may read.
    fn read_topic_files(&self) -> Result<Vec<TopicFile>> {
        let topics_dir = self.scope_dir.join("topics");
        let entries = match std::fs::read_dir(&topics_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(super::io_error(&topics_dir, source)),
        };
        let connection = self.open_state()?;
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| super::io_error(&topics_dir, source))?;
            let path = entry.path();
            let is_topic = entry
                .file_type()
                .map_err(|source| super::io_error(&path, source))?
                .is_file()
                && path.extension().and_then(|value| value.to_str()) == Some("md");
            let Some(slug) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|_| is_topic)
            else {
                continue;
            };
            let is_excluded = connection.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM memory_v2_tombstones WHERE relative_path = ?1
                    UNION ALL
                    SELECT 1 FROM memory_v2_quarantined_paths WHERE relative_path = ?1
                 )",
                params![path_text(&topic_path(slug))?],
                |row| row.get::<_, bool>(0),
            )?;
            if is_excluded {
                continue;
            }
            files.push(TopicFile {
                slug: slug.to_owned(),
                text: self.read_policy_file(&path, MAX_TOPIC_BYTES as u64)?,
            });
        }
        files.sort_by(|left, right| left.slug.cmp(&right.slug));
        Ok(files)
    }
}

fn claimed_paths(lease: &ConsolidationLease) -> BTreeSet<PathBuf> {
    lease
        .observations
        .iter()
        .map(|observation| observation.relative_path.clone())
        .collect()
}

#[cfg(test)]
#[path = "v2_facts_tests.rs"]
mod tests;
