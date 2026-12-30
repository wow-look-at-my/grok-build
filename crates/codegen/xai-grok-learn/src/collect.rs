//! `grok learn collect`: writes a run directory from the stored sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use clap::Args;
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::estimate::{Estimate, estimate};
use crate::session::{SessionRecord, scan, updated_at};
use crate::usage::normalize;
use crate::{state, surfaces, usage};

const RUN_STAMP: &str = "%Y%m%d-%H%M%S";
const KEEP_RUN_DAYS: i64 = 30;
/// A prompt the TUI writes for the user.
const FEEDBACK_TEMPLATE: &str = r"^the user invoked `/feedback`";
const QUICK_SESSIONS: usize = 25;
/// A smaller run pays for the fixed agents and finds almost no repeats.
const ENOUGH_SESSIONS: usize = 5;
/// The user agrees to a price above this, in every mode.
const ASK_ABOVE_TOKENS: u64 = 10_000_000;

#[derive(Debug, Clone, Default, Args)]
pub struct CollectArgs {
    /// Price each scope and write no session
    #[arg(long)]
    pub estimate: bool,
    /// Only sessions updated in the last N days
    #[arg(long, conflicts_with = "since_last")]
    pub days: Option<u32>,
    /// Only sessions updated after the last completed run
    #[arg(long)]
    pub since_last: bool,
    /// Only the N most recent sessions
    #[arg(long)]
    pub limit: Option<usize>,
    /// Sessions for each mapper
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    pub batch: u64,
    /// Drop headless sessions
    #[arg(long)]
    pub exclude_headless: bool,
    /// Drop subagent sessions
    #[arg(long)]
    pub exclude_subagents: bool,
    /// Headless sessions are kept by default
    #[arg(long, hide = true)]
    pub include_headless: bool,
    /// Subagent sessions are kept by default
    #[arg(long, hide = true)]
    pub include_subagents: bool,
    /// Only sessions under this directory (repeatable)
    #[arg(long)]
    pub cwd: Vec<PathBuf>,
    /// Drop sessions under this directory (repeatable). Default: the temporary directories
    #[arg(long)]
    pub exclude_cwd: Vec<PathBuf>,
    /// Drop prompts that match this regular expression (repeatable)
    #[arg(long)]
    pub drop_pattern: Vec<String>,
    /// The run directory. Default: <grok home>/learn/runs/<UTC time>
    #[arg(long)]
    pub out: Option<PathBuf>,
}

#[derive(Default)]
struct Scan {
    seen: usize,
    dropped: BTreeMap<&'static str, usize>,
    /// Newest first.
    kept: Vec<SessionRecord>,
}

fn temporary_dirs() -> Vec<PathBuf> {
    let temp = std::env::temp_dir();
    let real = dunce::canonicalize(&temp).unwrap_or_else(|_| temp.clone());
    let mut dirs = vec![temp, real];
    if cfg!(unix) {
        dirs.extend(["/tmp", "/private/tmp", "/var/folders"].map(PathBuf::from));
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

fn subdirectories(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("list {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Keeps the session, or gives the reason to drop it.
fn read_session(
    dir: &Path,
    args: &CollectArgs,
    exclude: &[PathBuf],
    cutoff: Option<DateTime<Utc>>,
    patterns: &[Regex],
) -> std::result::Result<SessionRecord, &'static str> {
    let summary = match crate::read_json(&dir.join("summary.json")) {
        Ok(Some(summary)) => summary,
        Ok(None) => return Err("no_summary"),
        Err(error) => {
            eprintln!("skipped: {error:#}");
            return Err("summary_unreadable");
        }
    };
    let kind = summary.get("session_kind").and_then(Value::as_str);
    let is_subagent = kind.is_some_and(|kind| kind.starts_with("subagent"));
    let is_headless = kind == Some("headless");
    if is_subagent && args.exclude_subagents {
        return Err("subagent");
    }
    if is_headless && args.exclude_headless {
        return Err("headless");
    }
    let cwd = summary
        .pointer("/info/cwd")
        .and_then(Value::as_str)
        .map(Path::new)
        .ok_or("summary_unreadable")?;
    if exclude.iter().any(|dir| cwd.starts_with(dir)) {
        return Err("excluded_cwd");
    }
    if !args.cwd.is_empty() && !args.cwd.iter().any(|dir| cwd.starts_with(dir)) {
        return Err("outside_cwd");
    }
    if let Some(cutoff) = cutoff
        && updated_at(&summary).is_none_or(|time| time < cutoff)
    {
        return Err("older_than_window");
    }
    let record = scan(dir, &summary, patterns).map_err(|error| {
        eprintln!("skipped: {error:#}");
        "trace_unreadable"
    })?;
    // An agent or a script wrote the prompt of these sessions. Their calls are the evidence.
    if is_subagent || is_headless {
        if record.turns.is_empty() && record.tools.is_empty() {
            return Err("empty_trace");
        }
        return Ok(record);
    }
    if record.turns.is_empty() {
        return Err("no_human_turns");
    }
    if record.smoke_test {
        return Err("smoke_test");
    }
    Ok(record)
}

fn scan_all(root: &Path, args: &CollectArgs, cutoff: Option<DateTime<Utc>>) -> Result<Scan> {
    let exclude = if args.exclude_cwd.is_empty() {
        temporary_dirs()
    } else {
        args.exclude_cwd.clone()
    };
    let patterns = std::iter::once(FEEDBACK_TEMPLATE)
        .chain(args.drop_pattern.iter().map(String::as_str))
        .map(|pattern| {
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("--drop-pattern {pattern}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut scan = Scan::default();
    for project in subdirectories(root)? {
        for dir in subdirectories(&project)? {
            scan.seen += 1;
            match read_session(&dir, args, &exclude, cutoff, &patterns) {
                Ok(record) => scan.kept.push(record),
                Err(reason) => *scan.dropped.entry(reason).or_default() += 1,
            }
        }
    }
    scan.kept.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    Ok(scan)
}

/// Creates a directory that only the owner can read, because it holds prompts.
/// The live memory facts of every scope under the grok home, with their ids. A scope that
/// cannot be read has an `error` and no topic.
fn memory_facts(home: &Path, now: i64) -> Value {
    let root = home.join("memory-v2");
    let scopes: Vec<Value> = xai_grok_memory::stored_scopes(&root)
        .into_iter()
        .map(|name| {
            let scope = name.strip_prefix("workspaces/").map_or_else(
                || name.clone(),
                |workspace| format!("workspace:{workspace}"),
            );
            match xai_grok_memory::list_facts(&root.join(&name), None, false, now) {
                Ok(topics) => json!({ "scope": scope, "topics": topics }),
                Err(error) => {
                    json!({ "scope": scope, "error": format!("{:#}", anyhow::Error::from(error)) })
                }
            }
        })
        .collect();
    json!({ "scopes": scopes })
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {}", dir.display()))?;
    }
    Ok(())
}

/// Deletes the runs that are older than [`KEEP_RUN_DAYS`]. The name gives the age.
fn prune_old_runs(runs: &Path, now: DateTime<Utc>) -> Result<()> {
    if !runs.is_dir() {
        return Ok(());
    }
    let cutoff = now.naive_utc() - Duration::days(KEEP_RUN_DAYS);
    for dir in subdirectories(runs)? {
        let stamp = dir.file_name().map(|name| name.to_string_lossy());
        let when = stamp.and_then(|name| NaiveDateTime::parse_from_str(&name, RUN_STAMP).ok());
        if when.is_some_and(|when| when < cutoff) {
            std::fs::remove_dir_all(&dir).with_context(|| format!("delete {}", dir.display()))?;
        }
    }
    Ok(())
}

fn since(sessions: &[SessionRecord], cutoff: DateTime<Utc>) -> usize {
    sessions
        .iter()
        .filter(|session| session.updated_at.is_some_and(|time| time >= cutoff))
        .count()
}

fn run_estimate(home: &Path, args: &CollectArgs, root: &Path) -> Result<i32> {
    let now = Utc::now();
    let scan = scan_all(root, args, None)?;
    let kept = &scan.kept;
    let last = state::last_completed(home)?;
    let mut scopes: Vec<(&str, usize, Vec<&str>)> = vec![
        ("all", kept.len(), vec![]),
        (
            "30d",
            since(kept, now - Duration::days(30)),
            vec!["--days", "30"],
        ),
        (
            "14d",
            since(kept, now - Duration::days(14)),
            vec!["--days", "14"],
        ),
        (
            "quick",
            kept.len().min(QUICK_SESSIONS),
            vec!["--limit", "25"],
        ),
    ];
    let new_sessions = last.map(|time| since(kept, time));
    if let Some(count) = new_sessions {
        scopes.push(("since_last", count, vec!["--since-last"]));
    }
    let recommended = match new_sessions {
        Some(count) if count > 0 => "since_last",
        _ if kept.len() > 100 => "14d",
        _ => "all",
    };
    let scopes: serde_json::Map<String, Value> = scopes
        .into_iter()
        .map(|(name, count, flags)| {
            let price = estimate(count, args.batch);
            (name.to_owned(), json!({ "flags": flags, "price": price, "ask_first": price.tokens > ASK_ABOVE_TOKENS }))
        })
        .collect();
    crate::print_json(&json!({
        "grok_home": home,
        "sessions_seen": scan.seen,
        "dropped": scan.dropped,
        "last_completed_at": last,
        "scopes": scopes,
        "recommended": recommended,
    }))?;
    Ok(0)
}

/// Whether zero uses can mean that nobody needs a surface.
fn disuse_evidence(args: &CollectArgs, kept: &[SessionRecord]) -> Value {
    let times = || kept.iter().filter_map(|session| session.updated_at);
    let span_days = match (times().min(), times().max()) {
        (Some(first), Some(last)) => (last - first).num_days(),
        _ => 0,
    };
    let mut narrow = Vec::new();
    if !args.cwd.is_empty() {
        narrow.push("scoped to one working directory".to_owned());
    }
    if kept.len() < 20 {
        narrow.push(format!("only {} sessions kept", kept.len()));
    }
    if span_days < 7 {
        narrow.push(format!("the sessions span {span_days} days"));
    }
    json!({ "sufficient": narrow.is_empty(), "span_days": span_days, "reasons": narrow })
}

pub fn run(home: &Path, args: &CollectArgs) -> Result<i32> {
    let root = home.join("sessions");
    anyhow::ensure!(root.is_dir(), "no sessions directory at {}", root.display());
    if args.estimate {
        return run_estimate(home, args, &root);
    }
    let now = Utc::now();
    let cutoff = if args.since_last {
        let last = state::last_completed(home)?;
        if last.is_none() {
            eprintln!("--since-last: no completed run is recorded, so every session counts");
        }
        last
    } else {
        args.days.map(|days| now - Duration::days(i64::from(days)))
    };
    let mut scan = scan_all(&root, args, cutoff)?;
    if let Some(limit) = args.limit
        && scan.kept.len() > limit
    {
        scan.dropped.insert("beyond_limit", scan.kept.len() - limit);
        scan.kept.truncate(limit);
    }

    let mut single: BTreeMap<String, usize> = BTreeMap::new();
    let only_turn = |session: &SessionRecord| match session.turns.as_slice() {
        [turn] => Some(normalize(turn)),
        _ => None,
    };
    for turn in scan.kept.iter().filter_map(only_turn) {
        *single.entry(turn).or_default() += 1;
    }
    for (index, session) in scan.kept.iter_mut().enumerate() {
        session.index = index;
        session.repeated_single_turn = only_turn(session)
            .and_then(|turn| single.get(&turn))
            .is_some_and(|count| *count >= 3);
    }

    let found = surfaces::collect(home, &scan.kept)?;
    let counts = usage::usage(&scan.kept, &found);

    let runs = home.join("learn").join("runs");
    let out = match &args.out {
        Some(out) => std::path::absolute(out)?,
        None => {
            prune_old_runs(&runs, now)?;
            runs.join(now.format(RUN_STAMP).to_string())
        }
    };
    create_private_dir(&out)?;
    for sub in ["sessions", "map", "reduce", "verify"] {
        create_private_dir(&out.join(sub))?;
    }
    for session in &scan.kept {
        let name = format!("{:04}-{}.json", session.index, session.id);
        crate::write_json(&out.join("sessions").join(name), session)?;
    }
    crate::write_json(&out.join("surfaces.json"), &found)?;
    crate::write_json(&out.join("usage.json"), &counts)?;
    crate::write_json(&out.join("phrases.json"), &usage::phrases(&scan.kept))?;
    crate::write_json(
        &out.join("memory.json"),
        &memory_facts(home, now.timestamp()),
    )?;
    let ledger = state::ledger(home);
    let prior_decisions = ledger.is_file();
    if prior_decisions {
        std::fs::copy(&ledger, out.join("decisions.jsonl"))?;
    }
    let price: Estimate = estimate(scan.kept.len(), args.batch);
    let evidence = disuse_evidence(args, &scan.kept);
    let kept: Vec<Value> = scan
        .kept
        .iter()
        .map(|s| {
            json!({
                "index": s.index, "id": s.id, "cwd": s.cwd, "title": s.title,
                "turns": s.turns.len(), "updated_at": s.updated_at,
            })
        })
        .collect();
    crate::write_json(
        &out.join("manifest.json"),
        &json!({
            "grok_home": home,
            "run_dir": out,
            "generated_at": crate::now_stamp(),
            "params": {
                "days": args.days, "since_last": args.since_last, "cutoff": cutoff,
                "limit": args.limit, "exclude_headless": args.exclude_headless,
                "exclude_subagents": args.exclude_subagents,
                "cwd": args.cwd, "drop_patterns": args.drop_pattern,
            },
            "estimate": price,
            "disuse_evidence": evidence,
            "sessions_seen": scan.seen,
            "sessions_kept": scan.kept.len(),
            "dropped": scan.dropped,
            "human_turns": scan.kept.iter().map(|s| s.turns.len()).sum::<usize>(),
            "kept": kept,
            "prior_decisions": prior_decisions,
        }),
    )?;
    if !scan.kept.is_empty() {
        state::mark(
            home,
            &out,
            state::Status::Collected,
            state::Notes::default(),
        )?;
    }
    crate::print_json(&json!({
        "run_dir": out,
        "grok_home": home,
        "sessions_seen": scan.seen,
        "sessions_kept": scan.kept.len(),
        "enough_sessions": scan.kept.len() >= ENOUGH_SESSIONS,
        "dropped": scan.dropped,
        "estimate": price,
        "disuse_evidence": evidence,
        "unused_loaded_skills": counts.unused_loaded_skills.len(),
    }))?;
    Ok(0)
}

#[cfg(test)]
#[path = "collect_tests.rs"]
mod tests;
