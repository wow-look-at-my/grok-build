//! Direct edits of fact rows, and the merge of an exported tree into the rows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::super::fact_markdown::{
    FactStyle, ParsedSection, parse_topic, render_topic, statement_key,
};
use super::super::observation_rows::{bring_in_line, is_excluded, repair_mirror, with_schema};
use super::super::{
    MAX_TOPIC_BYTES, Result, V2ConsolidationError, content_hash, io_error, is_placeholder_only,
    path_text,
};
use super::{
    MAX_TITLE_BYTES, TopicFile, clean_line, clean_slug, clean_statement, insert_fact, invalid,
    next_fact_position, resolve_topic, retire_fact, section_for, section_heading, title_of_slug,
    topic_path, topic_row_by_id, topic_sections,
};

const MAX_SOURCE_BYTES: usize = 200;
const MAX_REASON_BYTES: usize = 400;

/// The file of a scope in an exported tree that lists retired facts and the age of live ones.
pub const TOMBSTONES_FILE: &str = "tombstones.json";

/// The SHA-256 of the statement key of a fact, in lowercase hex. Facts with the same hash
/// say the same thing.
pub fn statement_key_hash(statement: &str) -> String {
    Sha256::digest(statement_key(statement).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What one direct edit did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FactEditOutcome {
    pub topic: String,
    pub fact_id: i64,
    pub superseded_id: Option<i64>,
    pub statement_key: String,
    /// The topic file that was drawn. `None` when the topic has no live fact.
    pub rendered_path: Option<PathBuf>,
}

/// A fact to add to a topic. A topic that does not exist is made.
#[derive(Debug, Clone, Copy)]
pub struct NewFact<'a> {
    pub topic: &'a str,
    pub title: Option<&'a str>,
    pub section: &'a str,
    pub text: &'a str,
    pub source: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedFact {
    pub id: i64,
    pub statement: String,
    pub statement_key: String,
    pub created_at: i64,
    pub retired_at: Option<i64>,
    pub replaced_by: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedSection {
    pub section: String,
    pub facts: Vec<ListedFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedTopic {
    pub topic: String,
    pub title: String,
    pub summary: String,
    /// The topic file, relative to the scope. `None` when the topic has no live fact.
    pub path: Option<String>,
    pub read_count: u64,
    pub sections: Vec<ListedSection>,
}

/// One retired fact of an exported scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub topic: String,
    #[serde(default)]
    pub section: String,
    pub statement_key: String,
    pub retired_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
}

/// When one live fact of an exported scope was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactStamp {
    pub topic: String,
    pub statement_key: String,
    pub created_at: i64,
}

/// The content of `tombstones.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSidecar {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub tombstones: Vec<Tombstone>,
    #[serde(default)]
    pub facts: Vec<FactStamp>,
}

fn no_database(scope_dir: &Path) -> V2ConsolidationError {
    invalid(format!("{} holds no memory database", scope_dir.display()))
}

fn excluded(slug: &str) -> V2ConsolidationError {
    V2ConsolidationError::Conflict(format!("topic `{slug}` was forgotten or is quarantined"))
}

/// Runs one edit on the rows of a scope in one transaction, then draws the files.
fn edit<T>(
    scope_dir: &Path,
    now: i64,
    run: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<T> {
    with_schema(scope_dir, |transaction| {
        bring_in_line(transaction, scope_dir, now)?;
        let value = run(transaction)?;
        repair_mirror(transaction, scope_dir, now)?;
        Ok(value)
    })?
    .ok_or_else(|| no_database(scope_dir))
}

fn drawn_sections(connection: &rusqlite::Connection, topic_id: i64) -> Result<Vec<ParsedSection>> {
    Ok(topic_sections(connection, topic_id)?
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
        .collect())
}

/// Sets the hash of the file that the rows of a topic draw now. The mirror repair then
/// writes that file. A topic with no live fact loses its file.
fn redraw(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    topic_id: i64,
    now: i64,
) -> Result<Option<PathBuf>> {
    let row = topic_row_by_id(connection, topic_id)?;
    let path = scope_dir.join(topic_path(&row.slug));
    let sections = drawn_sections(connection, topic_id)?;
    if sections.iter().all(|section| section.facts.is_empty()) {
        connection.execute(
            "UPDATE memory_topics SET file_hash = NULL, updated_at = ?2 WHERE topic_id = ?1",
            params![topic_id, now],
        )?;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(&path, source)),
        }
        return Ok(None);
    }
    let text = render_topic(&row.title, &row.summary, &sections);
    if text.len() > MAX_TOPIC_BYTES {
        return Err(invalid(format!(
            "topic `{}` would hold {} bytes, over the {MAX_TOPIC_BYTES} byte limit of one topic",
            row.slug,
            text.len()
        )));
    }
    connection.execute(
        "UPDATE memory_topics SET file_hash = ?2, updated_at = ?3 WHERE topic_id = ?1",
        params![topic_id, content_hash(text.as_bytes()), now],
    )?;
    Ok(Some(path))
}

struct Located {
    topic_id: i64,
    slug: String,
    section_id: i64,
    statement: String,
    style: FactStyle,
    position: i64,
    is_retired: bool,
}

fn locate(connection: &rusqlite::Connection, fact_id: i64) -> Result<Located> {
    let located = connection
        .query_row(
            "SELECT t.topic_id, t.slug, f.section_id, f.statement, f.style, f.position,
                    f.retired_at IS NOT NULL
             FROM memory_facts f
             JOIN memory_sections s ON s.section_id = f.section_id
             JOIN memory_topics t ON t.topic_id = s.topic_id
             WHERE f.fact_id = ?1",
            params![fact_id],
            |row| {
                Ok(Located {
                    topic_id: row.get(0)?,
                    slug: row.get(1)?,
                    section_id: row.get(2)?,
                    statement: row.get(3)?,
                    style: FactStyle::from_sql(&row.get::<_, String>(4)?),
                    position: row.get(5)?,
                    is_retired: row.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| invalid(format!("no fact has the id {fact_id}")))?;
    if is_excluded(connection, &path_text(&topic_path(&located.slug))?)? {
        return Err(excluded(&located.slug));
    }
    Ok(located)
}

/// The live fact of a topic that has this statement key.
fn live_fact_with_key(
    connection: &rusqlite::Connection,
    topic_id: i64,
    key: &str,
) -> Result<Option<i64>> {
    Ok(topic_sections(connection, topic_id)?
        .iter()
        .flat_map(|section| &section.facts)
        .find(|fact| statement_key(&fact.statement) == key)
        .map(|fact| fact.fact_id))
}

fn optional_line(name: &str, value: Option<&str>, max_bytes: usize) -> Result<Option<String>> {
    value
        .filter(|value| !value.trim().is_empty())
        .map(|value| clean_line(name, value, max_bytes))
        .transpose()
}

fn record_edit(
    connection: &rusqlite::Connection,
    fact_id: i64,
    action: &str,
    source: Option<&str>,
    reason: Option<&str>,
    superseded_id: Option<i64>,
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO memory_fact_edits(fact_id, action, source, reason, superseded_id, edited_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            fact_id,
            action,
            optional_line("a source", source, MAX_SOURCE_BYTES)?,
            optional_line("a reason", reason, MAX_REASON_BYTES)?,
            superseded_id,
            now
        ],
    )?;
    Ok(())
}

/// Adds one fact to a topic of a scope. A fact that the topic states already is returned
/// as it is.
pub fn add_fact(scope_dir: &Path, new: &NewFact<'_>, now: i64) -> Result<FactEditOutcome> {
    edit(scope_dir, now, |connection| {
        let statement = clean_statement(new.text)?;
        let heading = section_heading(new.section)?;
        let topic_id = match resolve_topic(connection, new.topic)? {
            Some(topic_id) => topic_id,
            None => {
                clean_slug(new.topic)?;
                let title = match new.title.filter(|title| !title.trim().is_empty()) {
                    Some(title) => clean_line("a topic title", title, MAX_TITLE_BYTES)?,
                    None => title_of_slug(new.topic),
                };
                connection.execute(
                    "INSERT INTO memory_topics(slug, title, summary, created_at, updated_at)
                     VALUES (?1, ?2, '', ?3, ?3)",
                    params![new.topic, title, now],
                )?;
                connection.last_insert_rowid()
            }
        };
        let slug = topic_row_by_id(connection, topic_id)?.slug;
        if is_excluded(connection, &path_text(&topic_path(&slug))?)? {
            return Err(excluded(&slug));
        }
        let key = statement_key(&statement);
        if let Some(fact_id) = live_fact_with_key(connection, topic_id, &key)? {
            return Ok(FactEditOutcome {
                rendered_path: redraw(connection, scope_dir, topic_id, now)?,
                topic: slug,
                fact_id,
                superseded_id: None,
                statement_key: statement_key_hash(&statement),
            });
        }
        let section_id = section_for(connection, topic_id, &heading, 2)?;
        let fact_id = insert_fact(
            connection,
            section_id,
            &statement,
            FactStyle::of_statement(&statement),
            next_fact_position(connection, section_id)?,
            now,
            None,
        )?;
        record_edit(connection, fact_id, "add", new.source, None, None, now)?;
        Ok(FactEditOutcome {
            rendered_path: redraw(connection, scope_dir, topic_id, now)?,
            topic: slug,
            fact_id,
            superseded_id: None,
            statement_key: statement_key_hash(&statement),
        })
    })
}

/// Gives one live fact new text. The text stays as a retired row.
pub fn replace_fact(
    scope_dir: &Path,
    fact_id: i64,
    text: &str,
    source: Option<&str>,
    now: i64,
) -> Result<FactEditOutcome> {
    edit(scope_dir, now, |connection| {
        let old = locate(connection, fact_id)?;
        if old.is_retired {
            return Err(invalid(format!(
                "fact {fact_id} is retired. Restore it before a replace"
            )));
        }
        let statement = clean_statement(text)?;
        let key = statement_key(&statement);
        let style = FactStyle::of_statement(&statement);
        if key == statement_key(&old.statement) {
            connection.execute(
                "UPDATE memory_facts SET statement = ?2, style = ?3 WHERE fact_id = ?1",
                params![fact_id, statement, style.as_sql()],
            )?;
            record_edit(connection, fact_id, "replace", source, None, None, now)?;
            return Ok(FactEditOutcome {
                rendered_path: redraw(connection, scope_dir, old.topic_id, now)?,
                topic: old.slug,
                fact_id,
                superseded_id: None,
                statement_key: statement_key_hash(&statement),
            });
        }
        if let Some(other) = live_fact_with_key(connection, old.topic_id, &key)? {
            return Err(V2ConsolidationError::Conflict(format!(
                "fact {other} of topic `{}` states the new text already",
                old.slug
            )));
        }
        let new_id = insert_fact(
            connection,
            old.section_id,
            &statement,
            style,
            old.position,
            now,
            None,
        )?;
        retire_fact(connection, fact_id, now, None, Some(new_id))?;
        record_edit(
            connection,
            new_id,
            "replace",
            source,
            None,
            Some(fact_id),
            now,
        )?;
        Ok(FactEditOutcome {
            rendered_path: redraw(connection, scope_dir, old.topic_id, now)?,
            topic: old.slug,
            fact_id: new_id,
            superseded_id: Some(fact_id),
            statement_key: statement_key_hash(&statement),
        })
    })
}

/// Retires one fact. Its row stays.
pub fn retire_fact_by_id(
    scope_dir: &Path,
    fact_id: i64,
    reason: Option<&str>,
    source: Option<&str>,
    now: i64,
) -> Result<FactEditOutcome> {
    edit(scope_dir, now, |connection| {
        let old = locate(connection, fact_id)?;
        if !old.is_retired {
            retire_fact(connection, fact_id, now, None, None)?;
            record_edit(connection, fact_id, "retire", source, reason, None, now)?;
        }
        Ok(FactEditOutcome {
            rendered_path: redraw(connection, scope_dir, old.topic_id, now)?,
            topic: old.slug,
            fact_id,
            superseded_id: None,
            statement_key: statement_key_hash(&old.statement),
        })
    })
}

/// Puts a retired fact back as a new live row in its section.
pub fn restore_fact(
    scope_dir: &Path,
    fact_id: i64,
    source: Option<&str>,
    now: i64,
) -> Result<FactEditOutcome> {
    edit(scope_dir, now, |connection| {
        let old = locate(connection, fact_id)?;
        let key_hash = statement_key_hash(&old.statement);
        if !old.is_retired {
            return Ok(FactEditOutcome {
                rendered_path: redraw(connection, scope_dir, old.topic_id, now)?,
                topic: old.slug,
                fact_id,
                superseded_id: None,
                statement_key: key_hash,
            });
        }
        if let Some(other) =
            live_fact_with_key(connection, old.topic_id, &statement_key(&old.statement))?
        {
            return Err(V2ConsolidationError::Conflict(format!(
                "fact {other} of topic `{}` states this text already",
                old.slug
            )));
        }
        let new_id = insert_fact(
            connection,
            old.section_id,
            &old.statement,
            old.style,
            old.position,
            now,
            None,
        )?;
        record_edit(
            connection,
            new_id,
            "restore",
            source,
            None,
            Some(fact_id),
            now,
        )?;
        Ok(FactEditOutcome {
            rendered_path: redraw(connection, scope_dir, old.topic_id, now)?,
            topic: old.slug,
            fact_id: new_id,
            superseded_id: Some(fact_id),
            statement_key: key_hash,
        })
    })
}

fn read_counts(connection: &rusqlite::Connection) -> Result<HashMap<String, u64>> {
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'memory_v2_topic_reads'
         )",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(HashMap::new());
    }
    let mut statement =
        connection.prepare("SELECT relative_path, read_count FROM memory_v2_topic_reads")?;
    let counts = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(counts
        .into_iter()
        .map(|(path, count)| (path, u64::try_from(count).unwrap_or(0)))
        .collect())
}

/// The topics of a scope with their sections and facts. `topic` names one topic.
pub fn list_facts(
    scope_dir: &Path,
    topic: Option<&str>,
    include_retired: bool,
    now: i64,
) -> Result<Vec<ListedTopic>> {
    with_schema(scope_dir, |connection| {
        bring_in_line(connection, scope_dir, now)?;
        let only = match topic {
            Some(slug) => Some(
                resolve_topic(connection, slug)?
                    .ok_or_else(|| invalid(format!("no topic has the name `{slug}`")))?,
            ),
            None => None,
        };
        let reads = read_counts(connection)?;
        let topics = connection
            .prepare(
                "SELECT topic_id, slug, title, summary, file_hash IS NOT NULL
                 FROM memory_topics ORDER BY slug",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut listed = Vec::new();
        for (topic_id, slug, title, summary, has_file) in topics {
            if only.is_some_and(|only| only != topic_id) {
                continue;
            }
            let rows = connection
                .prepare(
                    "SELECT s.section_id, s.heading, f.fact_id, f.statement, f.created_at,
                            f.retired_at, f.replaced_by
                     FROM memory_facts f JOIN memory_sections s ON s.section_id = f.section_id
                     WHERE s.topic_id = ?1 AND (?2 OR f.retired_at IS NULL)
                     ORDER BY s.position, s.section_id, f.position, f.fact_id",
                )?
                .query_map(params![topic_id, include_retired], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        ListedFact {
                            id: row.get(2)?,
                            statement_key: statement_key_hash(&row.get::<_, String>(3)?),
                            statement: row.get(3)?,
                            created_at: row.get(4)?,
                            retired_at: row.get(5)?,
                            replaced_by: row.get(6)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                continue;
            }
            let mut sections: Vec<(i64, ListedSection)> = Vec::new();
            for (section_id, heading, fact) in rows {
                match sections.last_mut() {
                    Some((last, section)) if *last == section_id => section.facts.push(fact),
                    _ => sections.push((
                        section_id,
                        ListedSection {
                            section: heading,
                            facts: vec![fact],
                        },
                    )),
                }
            }
            let relative = path_text(&topic_path(&slug))?;
            listed.push(ListedTopic {
                read_count: reads.get(&relative).copied().unwrap_or(0),
                path: has_file.then_some(relative),
                topic: slug,
                title,
                summary,
                sections: sections.into_iter().map(|(_, section)| section).collect(),
            });
        }
        Ok(listed)
    })?
    .ok_or_else(|| no_database(scope_dir))
}

struct StampedFact {
    fact_id: i64,
    topic_id: i64,
    slug: String,
    heading: String,
    statement: String,
    created_at: i64,
    retired_at: Option<i64>,
    replaced_by: Option<i64>,
}

fn stamped_facts(connection: &rusqlite::Connection) -> Result<Vec<StampedFact>> {
    Ok(connection
        .prepare(
            "SELECT f.fact_id, t.topic_id, t.slug, s.heading, f.statement, f.created_at,
                    f.retired_at, f.replaced_by
             FROM memory_facts f
             JOIN memory_sections s ON s.section_id = f.section_id
             JOIN memory_topics t ON t.topic_id = s.topic_id
             ORDER BY t.slug, f.fact_id",
        )?
        .query_map([], |row| {
            Ok(StampedFact {
                fact_id: row.get(0)?,
                topic_id: row.get(1)?,
                slug: row.get(2)?,
                heading: row.get(3)?,
                statement: row.get(4)?,
                created_at: row.get(5)?,
                retired_at: row.get(6)?,
                replaced_by: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The retired facts of a scope and the age of its live ones. A retired fact that its
/// topic states again is left out.
pub(crate) fn sidecar(connection: &rusqlite::Connection) -> Result<SyncSidecar> {
    let facts = stamped_facts(connection)?;
    let hashes: HashMap<i64, String> = facts
        .iter()
        .map(|fact| (fact.fact_id, statement_key_hash(&fact.statement)))
        .collect();
    let hash_of = |fact_id: i64| hashes.get(&fact_id).cloned().unwrap_or_default();
    let mut live: BTreeMap<(String, String), i64> = BTreeMap::new();
    for fact in facts.iter().filter(|fact| fact.retired_at.is_none()) {
        let created = live
            .entry((fact.slug.clone(), hash_of(fact.fact_id)))
            .or_insert(fact.created_at);
        *created = (*created).max(fact.created_at);
    }
    let mut retired: BTreeMap<(String, String), Tombstone> = BTreeMap::new();
    for fact in &facts {
        let Some(retired_at) = fact.retired_at else {
            continue;
        };
        let key = (fact.slug.clone(), hash_of(fact.fact_id));
        if live.contains_key(&key)
            || retired
                .get(&key)
                .is_some_and(|known| known.retired_at >= retired_at)
        {
            continue;
        }
        retired.insert(
            key,
            Tombstone {
                topic: fact.slug.clone(),
                section: fact.heading.clone(),
                statement_key: hash_of(fact.fact_id),
                retired_at,
                replaced_by: fact.replaced_by.map(hash_of),
            },
        );
    }
    Ok(SyncSidecar {
        version: 1,
        tombstones: retired.into_values().collect(),
        facts: live
            .into_iter()
            .map(|((topic, statement_key), created_at)| FactStamp {
                topic,
                statement_key,
                created_at,
            })
            .collect(),
    })
}

/// Merges the topics of an exported scope into the rows. A fact that only the tree states
/// is added. A fact that only the rows state stays. A fact that the rows retired stays
/// retired, unless the tree wrote it after that. A tombstone retires a live fact that is
/// older than it.
pub(crate) fn merge_topics(
    connection: &rusqlite::Connection,
    scope_dir: &Path,
    files: &[TopicFile],
    sidecar: &SyncSidecar,
    now: i64,
) -> Result<()> {
    let stamps: HashMap<(&str, &str), i64> = sidecar
        .facts
        .iter()
        .map(|stamp| {
            (
                (stamp.topic.as_str(), stamp.statement_key.as_str()),
                stamp.created_at,
            )
        })
        .collect();
    let mut touched = BTreeSet::new();
    for file in files {
        if is_placeholder_only(&file.text) {
            continue;
        }
        let parsed = parse_topic(&file.text);
        let topic_id = match resolve_topic(connection, &file.slug)? {
            Some(topic_id) => topic_id,
            None => {
                connection.execute(
                    "INSERT INTO memory_topics(slug, title, summary, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                    params![
                        file.slug,
                        parsed
                            .title
                            .clone()
                            .unwrap_or_else(|| title_of_slug(&file.slug)),
                        parsed.summary,
                        now
                    ],
                )?;
                connection.last_insert_rowid()
            }
        };
        let mut live = BTreeSet::new();
        let mut retired: HashMap<String, i64> = HashMap::new();
        for fact in stamped_facts(connection)?
            .into_iter()
            .filter(|fact| fact.topic_id == topic_id)
        {
            let hash = statement_key_hash(&fact.statement);
            match fact.retired_at {
                None => {
                    live.insert(hash);
                }
                Some(retired_at) => {
                    let known = retired.entry(hash).or_insert(retired_at);
                    *known = (*known).max(retired_at);
                }
            }
        }
        for section in &parsed.sections {
            for (statement, style) in &section.facts {
                let hash = statement_key_hash(statement);
                if live.contains(&hash) {
                    continue;
                }
                let created = stamps.get(&(file.slug.as_str(), hash.as_str())).copied();
                if let Some(retired_at) = retired.get(&hash)
                    && created.is_none_or(|created| created <= *retired_at)
                {
                    continue;
                }
                let section_id =
                    section_for(connection, topic_id, &section.heading, section.level)?;
                insert_fact(
                    connection,
                    section_id,
                    statement,
                    *style,
                    next_fact_position(connection, section_id)?,
                    created.unwrap_or(now),
                    None,
                )?;
                live.insert(hash);
                touched.insert(topic_id);
            }
        }
    }
    for tombstone in &sidecar.tombstones {
        let Some(topic_id) = resolve_topic(connection, &tombstone.topic)? else {
            continue;
        };
        let facts: Vec<StampedFact> = stamped_facts(connection)?
            .into_iter()
            .filter(|fact| fact.topic_id == topic_id && fact.retired_at.is_none())
            .collect();
        let replacement = tombstone.replaced_by.as_deref().and_then(|hash| {
            facts
                .iter()
                .find(|fact| statement_key_hash(&fact.statement) == hash)
                .map(|fact| fact.fact_id)
        });
        for fact in &facts {
            if statement_key_hash(&fact.statement) != tombstone.statement_key
                || fact.created_at >= tombstone.retired_at
            {
                continue;
            }
            retire_fact(
                connection,
                fact.fact_id,
                tombstone.retired_at,
                None,
                replacement,
            )?;
            touched.insert(topic_id);
        }
    }
    for topic_id in touched {
        redraw(connection, scope_dir, topic_id, now)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "v2_fact_edits_tests.rs"]
mod tests;
