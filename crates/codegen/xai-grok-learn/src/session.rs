//! One stored session, reduced to what the mappers read.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

const TURN_CAP_CHARS: usize = 2000;
const TOP_TOOLS: usize = 25;
const TOP_DIRS: usize = 10;

pub type Counts = BTreeMap<String, u64>;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionRecord {
    pub index: usize,
    pub id: String,
    pub cwd: String,
    pub git_root: String,
    pub branch: String,
    pub title: String,
    pub session_kind: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub model: Option<String>,
    /// The human prompts in order, with secrets removed.
    pub turns: Vec<String>,
    pub dropped_turns: u64,
    pub parse_errors: u64,
    /// One prompt that other sessions repeat, which looks like automation.
    pub repeated_single_turn: bool,
    pub slash_commands: Counts,
    pub skills_loaded: Counts,
    pub mcp_servers_used: Counts,
    pub tools: Counts,
    pub workflow_launches: u64,
    pub top_dirs_touched: Counts,
    pub trace_path: PathBuf,
    #[serde(skip)]
    pub smoke_test: bool,
}

/// Compiles a pattern that a test covers.
#[allow(clippy::expect_used)] // Every caller passes a literal.
fn literal(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a literal pattern compiles")
}

static USER_QUERY: LazyLock<Regex> =
    LazyLock::new(|| literal(r"(?s)<user_query>(.*?)</user_query>"));
/// A slash that does not continue a path. The caller checks the character after the name.
static SLASH: LazyLock<Regex> = LazyLock::new(|| literal(r"(?:^|[^\w/~.])/([a-z][a-z0-9-]{1,63})"));
static SKILL_FILE: LazyLock<Regex> =
    LazyLock::new(|| literal(r"[/\\]skills[/\\]([^/\\]+)[/\\]SKILL\.md$"));

/// The names of the slash commands in a prompt. A path segment is not one.
pub fn slash_commands(text: &str) -> Vec<String> {
    SLASH
        .captures_iter(text)
        .filter_map(|captures| captures.get(1))
        .filter(|name| {
            !text
                .get(name.end()..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|next| next.is_alphanumeric() || matches!(next, '/' | '_'))
        })
        .map(|name| name.as_str().trim_end_matches('-').to_owned())
        .collect()
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.as_str()
                    .or_else(|| part.get("text").and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn human_turns(content: &Value) -> Vec<String> {
    let text = text_of(content);
    USER_QUERY
        .captures_iter(&text)
        .filter_map(|captures| captures.get(1))
        .map(|query| query.as_str().trim().to_owned())
        .filter(|query| !query.is_empty())
        .collect()
}

/// True when a person wrote the item. An interjection is a person's text in a running turn.
fn is_human(item: &Value) -> bool {
    matches!(
        item.get("synthetic_reason").and_then(Value::as_str),
        None | Some("human" | "interjection")
    )
}

fn shorten(text: &str) -> String {
    let clean = xai_grok_secrets::redact_secrets(text);
    match clean.char_indices().nth(TURN_CAP_CHARS) {
        Some((end, _)) => format!("{}…", clean.get(..end).unwrap_or_default()),
        None => clean.into_owned(),
    }
}

fn add(counts: &mut Counts, key: impl Into<String>, n: u64) {
    *counts.entry(key.into()).or_default() += n;
}

fn top(counts: Counts, limit: usize) -> Counts {
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(limit);
    rows.into_iter().collect()
}

/// The first directories of a path, from the project root when the path is in it.
fn area_of(path: &str, base: &str) -> String {
    let relative = Path::new(path)
        .strip_prefix(base)
        .ok()
        .filter(|_| !base.is_empty())
        .map_or_else(|| path.to_owned(), |rest| rest.display().to_string());
    let parts: Vec<&str> = relative
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    match parts.as_slice() {
        [first, second, _, ..] => format!("{first}/{second}"),
        [first, ..] => (*first).to_owned(),
        [] => relative,
    }
}

fn text_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

impl SessionRecord {
    fn read_call(&mut self, call: &Value, touched: &mut Counts) {
        let name = text_field(call, "name");
        let arguments: Value = call
            .get("arguments")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or(Value::Null);
        match name.as_str() {
            "use_tool" => {
                let tool = text_field(&arguments, "tool_name");
                let server = tool.split_once("__").map_or(tool.as_str(), |(s, _)| s);
                add(&mut self.mcp_servers_used, server, 1);
            }
            "workflow" => self.workflow_launches += 1,
            "skill" => {
                let skill = text_field(&arguments, "skill");
                let skill = skill.rsplit(':').next().unwrap_or_default();
                if !skill.is_empty() {
                    add(&mut self.skills_loaded, skill, 1);
                }
            }
            _ => {}
        }
        let target = ["target_file", "file_path", "path"]
            .iter()
            .find_map(|key| arguments.get(*key).and_then(Value::as_str))
            .filter(|target| !target.is_empty());
        if let Some(target) = target {
            if let Some(skill) = SKILL_FILE.captures(target).and_then(|c| c.get(1)) {
                add(&mut self.skills_loaded, skill.as_str(), 1);
            } else if matches!(name.as_str(), "read_file" | "write" | "search_replace") {
                add(touched, target, 1);
            }
        }
        add(&mut self.tools, name, 1);
    }
}

/// Reads one session directory. A session with no human prompt has no turns.
pub fn scan(dir: &Path, summary: &Value, drop_patterns: &[Regex]) -> Result<SessionRecord> {
    let info = summary.get("info").unwrap_or(&Value::Null);
    let trace_path = dir.join("chat_history.jsonl");
    let mut record = SessionRecord {
        id: dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cwd: text_field(info, "cwd"),
        git_root: text_field(summary, "git_root_dir"),
        branch: text_field(summary, "head_branch"),
        title: shorten(&text_field(summary, "generated_title")),
        session_kind: summary
            .get("session_kind")
            .and_then(Value::as_str)
            .map(str::to_owned),
        updated_at: updated_at(summary),
        model: summary
            .get("current_model_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        trace_path: trace_path.clone(),
        ..SessionRecord::default()
    };
    let file = match std::fs::File::open(&trace_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(record),
        Err(error) => {
            return Err(error).with_context(|| format!("open {}", trace_path.display()));
        }
    };
    let mut touched = Counts::new();
    for line in BufReader::new(file).split(b'\n') {
        let line = line.with_context(|| format!("read {}", trace_path.display()))?;
        if line.is_empty() {
            continue;
        }
        let Ok(item) = serde_json::from_slice::<Value>(&line) else {
            record.parse_errors += 1;
            continue;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("user") if is_human(&item) => {
                for query in human_turns(item.get("content").unwrap_or(&Value::Null)) {
                    if drop_patterns.iter().any(|pattern| pattern.is_match(&query)) {
                        record.dropped_turns += 1;
                        continue;
                    }
                    for command in slash_commands(&query) {
                        add(&mut record.slash_commands, command, 1);
                    }
                    record.turns.push(shorten(&query));
                }
            }
            Some("assistant") => {
                let calls = item.get("tool_calls").and_then(Value::as_array);
                for call in calls.into_iter().flatten() {
                    record.read_call(call, &mut touched);
                }
            }
            _ => {}
        }
    }
    let base = if record.git_root.is_empty() {
        record.cwd.clone()
    } else {
        record.git_root.clone()
    };
    let mut areas = Counts::new();
    for (path, n) in touched {
        add(&mut areas, area_of(&path, &base), n);
    }
    record.top_dirs_touched = top(areas, TOP_DIRS);
    record.smoke_test = record.tools.keys().all(|tool| tool == "send_feedback")
        && record
            .turns
            .iter()
            .all(|turn| turn.split_whitespace().count() < 3);
    record.tools = top(std::mem::take(&mut record.tools), TOP_TOOLS);
    Ok(record)
}

pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

pub fn updated_at(summary: &Value) -> Option<DateTime<Utc>> {
    summary
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(parse_time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_are_not_path_segments() {
        let names = |text| slash_commands(text);
        assert_eq!(
            names("/learn then (/code-review), /fix."),
            ["learn", "code-review", "fix"]
        );
        assert!(names("see ~/work ./here a/b /usr/bin https://x.dev /Foo /a_b").is_empty());
    }

    #[test]
    fn an_area_is_two_directories_from_the_project_root() {
        assert_eq!(area_of("/w/repo/src/app/main.rs", "/w/repo"), "src/app");
        assert_eq!(area_of("/w/repo/README.md", "/w/repo"), "README.md");
        assert_eq!(area_of("src/app/main.rs", ""), "src/app");
    }

    #[test]
    fn a_long_turn_is_cut_on_a_character_and_loses_its_secrets() {
        let cut = shorten(&"é".repeat(TURN_CAP_CHARS + 5));
        assert_eq!(cut.chars().count(), TURN_CAP_CHARS + 1);
        let secret = format!("use sk-{}", "a1b2c3d4e5".repeat(3));
        assert!(!shorten(&secret).contains("a1b2c3"), "{secret}");
    }
}
