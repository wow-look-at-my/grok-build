//! `<grok home>/learn`: the state of a run, the decision ledger and the trash.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PENDING_EXIT: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum Status {
    Collected,
    Running,
    ReportReady,
    Curating,
    Done,
    /// The workflow waits for the user.
    Held,
    /// The workflow ended without a report.
    WorkflowEnded,
    /// No file changed for the stall time.
    Stalled,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Args)]
pub struct Notes {
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pending {
    run_dir: PathBuf,
    status: Status,
    started_at: String,
    updated_at: String,
    #[serde(flatten)]
    notes: Notes,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_completed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_completed_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct MarkArgs {
    #[arg(long)]
    pub run_dir: PathBuf,
    #[arg(long, value_enum)]
    pub status: Status,
    #[command(flatten)]
    pub notes: Notes,
}

#[derive(Debug, Clone, Args)]
pub struct WaitArgs {
    #[arg(long)]
    pub run_dir: PathBuf,
    /// The `state.json` of the workflow run
    #[arg(long)]
    pub workflow_state: Option<PathBuf>,
    #[arg(long, default_value_t = 90)]
    pub timeout_min: u64,
    /// Minutes with no changed file before the run counts as stalled
    #[arg(long, default_value_t = 45)]
    pub stall_min: u64,
}

#[derive(Debug, Clone, Args)]
pub struct TrashArgs {
    #[arg(long)]
    pub run_dir: PathBuf,
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Applied,
    Rejected,
    Deferred,
}

#[derive(Debug, Clone, Args, Serialize)]
pub struct DecideArgs {
    #[arg(long)]
    pub run_dir: PathBuf,
    #[arg(long)]
    pub id: String,
    #[arg(long)]
    pub kind: String,
    #[arg(long)]
    pub action: String,
    #[arg(long)]
    pub target: String,
    #[arg(long)]
    pub path: String,
    #[arg(long, value_enum)]
    pub decision: Decision,
    /// Where the original is, for an undo
    #[arg(long)]
    pub undo: Option<PathBuf>,
}

fn state_path(home: &Path) -> PathBuf {
    home.join("learn").join("state.json")
}

pub fn ledger(home: &Path) -> PathBuf {
    home.join("learn").join("decisions.jsonl")
}

fn load(home: &Path) -> Result<State> {
    let path = state_path(home);
    let Some(value) = crate::read_json(&path)? else {
        return Ok(State::default());
    };
    serde_json::from_value(value).with_context(|| format!("parse {}", path.display()))
}

fn save(home: &Path, state: &State) -> Result<()> {
    let path = state_path(home);
    std::fs::create_dir_all(home.join("learn"))?;
    let partial = path.with_extension(format!("json.{}", std::process::id()));
    crate::write_json(&partial, state)?;
    std::fs::rename(&partial, &path).with_context(|| format!("replace {}", path.display()))
}

pub fn last_completed(home: &Path) -> Result<Option<DateTime<Utc>>> {
    Ok(load(home)?.last_completed_at)
}

fn has_report(run_dir: &Path) -> bool {
    run_dir.join("report.md").is_file() && run_dir.join("actions.json").is_file()
}

/// Records the status of a run. `Done` also sets the time that `--since-last` counts from.
pub fn mark(home: &Path, run_dir: &Path, status: Status, notes: Notes) -> Result<()> {
    let mut state = load(home)?;
    let now = crate::now_stamp();
    let same_run = state.pending.take().filter(|run| run.run_dir == run_dir);
    let (started_at, old) = match same_run {
        Some(run) => (run.started_at, run.notes),
        None => (now.clone(), Notes::default()),
    };
    state.pending = Some(Pending {
        run_dir: run_dir.to_path_buf(),
        status,
        started_at,
        updated_at: now,
        notes: Notes {
            mode: notes.mode.or(old.mode),
            scope: notes.scope.or(old.scope),
            note: notes.note,
        },
    });
    if status == Status::Done {
        state.last_completed_at = Some(Utc::now());
        state.last_completed_dir = Some(run_dir.to_path_buf());
    }
    save(home, &state)
}

pub fn status(home: &Path) -> Result<i32> {
    let mut state = load(home)?;
    // The parent can end before `wait` returns, so the files decide.
    let finished = state.pending.as_ref().filter(|run| {
        !matches!(
            run.status,
            Status::ReportReady | Status::Curating | Status::Done
        ) && has_report(&run.run_dir)
    });
    if let Some(run) = finished {
        let run_dir = run.run_dir.clone();
        mark(home, &run_dir, Status::ReportReady, Notes::default())?;
        state = load(home)?;
    }
    let pending = state
        .pending
        .as_ref()
        .is_some_and(|run| run.status != Status::Done);
    let mut view = serde_json::to_value(&state)?;
    if let Some(view) = view.as_object_mut() {
        view.insert("grok_home".into(), json!(home));
    }
    crate::print_json(&view)?;
    Ok(if pending { PENDING_EXIT } else { 0 })
}

pub fn mark_command(home: &Path, args: &MarkArgs) -> Result<i32> {
    mark(home, &args.run_dir, args.status, args.notes.clone())?;
    crate::print_json(&json!({ "run_dir": args.run_dir, "status": args.status }))?;
    Ok(0)
}

fn files_under(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => dirs.push(entry.path()),
                Ok(meta) => {
                    if let Ok(time) = meta.modified() {
                        found.push((entry.path(), time));
                    }
                }
                Err(_) => {}
            }
        }
    }
    found
}

/// The newest reducer note, which is the best result of a run with no report.
fn latest_synthesis(run_dir: &Path) -> Option<PathBuf> {
    files_under(&run_dir.join("reduce"))
        .into_iter()
        .filter(|(path, _)| path.extension().is_some_and(|ext| ext == "md"))
        .max_by_key(|(_, time)| *time)
        .map(|(path, _)| path)
}

/// The furthest phase that wrote a note.
fn phase(run_dir: &Path) -> &'static str {
    ["verify", "reduce", "map"]
        .into_iter()
        .find(|phase| !files_under(&run_dir.join(phase)).is_empty())
        .unwrap_or("collected")
}

/// The status of the workflow run and the reason it gives. A file that is absent
/// or half written has none, and the next poll reads it again.
fn workflow_status(path: Option<&Path>) -> Option<(String, Option<String>)> {
    let value = crate::read_json(path?).ok()??;
    let run = value.get("state")?;
    let detail = run
        .get("pause_message")
        .or_else(|| run.get("result_summary"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((run.get("status")?.as_str()?.to_owned(), detail))
}

pub struct Limits {
    pub timeout: Duration,
    pub stall: Duration,
    pub poll: Duration,
}

pub fn wait_command(home: &Path, args: &WaitArgs) -> Result<i32> {
    let limits = Limits {
        timeout: Duration::from_secs(args.timeout_min.saturating_mul(60)),
        stall: Duration::from_secs(args.stall_min.saturating_mul(60)),
        poll: Duration::from_secs(5),
    };
    let (code, last) = wait(home, &args.run_dir, args.workflow_state.as_deref(), &limits)?;
    crate::print_json(&last)?;
    Ok(code)
}

/// Blocks until the run has a report or cannot get one. Returns the exit code and its JSON.
pub fn wait(
    home: &Path,
    run_dir: &Path,
    workflow_state: Option<&Path>,
    limits: &Limits,
) -> Result<(i32, Value)> {
    anyhow::ensure!(run_dir.is_dir(), "no run at {}", run_dir.display());
    let started = Instant::now();
    let mut newest = None;
    let mut changed = started;
    let mut last_phase = "";
    let ended = |code: i32, status: Status, detail: Option<String>| -> Result<(i32, Value)> {
        let notes = Notes {
            note: detail.clone(),
            ..Notes::default()
        };
        mark(home, run_dir, status, notes)?;
        let last = json!({
            "status": status, "run_dir": run_dir, "phase": phase(run_dir),
            "detail": detail, "synthesis": latest_synthesis(run_dir),
        });
        Ok((code, last))
    };
    loop {
        if has_report(run_dir) {
            return ended(0, Status::ReportReady, None);
        }
        if let Some((status, detail)) = workflow_status(workflow_state) {
            let detail = Some(format!("{status}: {}", detail.unwrap_or_default()));
            match status.as_str() {
                "active" => {}
                "failed" | "cancelled" | "interrupted" | "complete" => {
                    // The report can land between both reads.
                    if has_report(run_dir) {
                        continue;
                    }
                    return ended(7, Status::WorkflowEnded, detail);
                }
                // Every other status is a pause.
                _ => return ended(6, Status::Held, detail),
            }
        }
        let now_phase = phase(run_dir);
        if now_phase != last_phase {
            crate::print_json(&json!({ "status": "running", "phase": now_phase }))?;
            last_phase = now_phase;
        }
        let latest = files_under(run_dir).into_iter().map(|(_, time)| time).max();
        if latest > newest {
            newest = latest;
            changed = Instant::now();
        } else if changed.elapsed() >= limits.stall {
            let detail = format!(
                "no file changed for {} minutes",
                limits.stall.as_secs() / 60
            );
            return ended(4, Status::Stalled, Some(detail));
        }
        if started.elapsed() >= limits.timeout {
            let last = json!({ "status": "timeout", "phase": now_phase, "run_dir": run_dir });
            return Ok((2, last));
        }
        std::thread::sleep(limits.poll);
    }
}

/// A skill directory, a workflow file or a hook file of the user or of a project.
fn is_retirable(home: &Path, real: &Path) -> bool {
    let Some(parent) = real.parent() else {
        return false;
    };
    let Some(owner) = parent.parent() else {
        return false;
    };
    let kind = parent.file_name().and_then(|name| name.to_str());
    let is_home = dunce::canonicalize(home).is_ok_and(|home| home == owner);
    let named = |name: &str| owner.file_name().is_some_and(|dir| dir == name);
    let is_grok_dir = is_home || named(".grok");
    match kind {
        Some("skills") => real.is_dir() && (is_grok_dir || named(".agents")),
        Some("workflows") => {
            is_grok_dir && real.is_file() && real.extension().is_some_and(|ext| ext == "rhai")
        }
        Some("hooks") => is_grok_dir && real.is_file(),
        _ => false,
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.is_symlink() {
        bail!("{} is a symlink on another file system", from.display());
    }
    if !meta.is_dir() {
        std::fs::copy(from, to)?;
        return Ok(());
    }
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy_tree(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Moves a path. Between file systems the source goes only after a full copy.
fn move_path(from: &Path, to: &Path) -> Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(error) => return Err(error).with_context(|| format!("move {}", from.display())),
    }
    copy_tree(from, to).with_context(|| format!("copy {}", from.display()))?;
    if from.is_dir() {
        std::fs::remove_dir_all(from)?;
    } else {
        std::fs::remove_file(from)?;
    }
    Ok(())
}

/// The first name in `dir` that nothing uses.
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    std::iter::once(dir.join(name))
        .chain((2_u32..).map(|n| dir.join(format!("{name}-{n}"))))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .unwrap_or_else(|| dir.join(name))
}

pub fn trash(home: &Path, args: &TrashArgs) -> Result<i32> {
    if !has_report(&args.run_dir) {
        bail!(
            "{} has no report. Nothing is retired before the user reads one.",
            args.run_dir.display()
        );
    }
    let Some(Component::Normal(run_name)) = args.run_dir.components().next_back() else {
        bail!("{} does not name a run", args.run_dir.display());
    };
    let mut sources = Vec::new();
    for path in &args.paths {
        let path = std::path::absolute(path)?;
        let real =
            dunce::canonicalize(&path).with_context(|| format!("find {}", path.display()))?;
        if !is_retirable(home, &real) {
            bail!(
                "{} stays: only skills/<name>, workflows/<name>.rhai and hooks/<file> of the user or of a project can go",
                path.display()
            );
        }
        sources.push(path);
    }
    let dir = home.join("learn").join("trash").join(run_name);
    std::fs::create_dir_all(&dir)?;
    let mut moved = Vec::new();
    for from in sources {
        let name = from.file_name().unwrap_or_default().to_string_lossy();
        let to = free_name(&dir, &name);
        move_path(&from, &to)?;
        moved.push(json!({ "from": from, "to": to }));
    }
    crate::print_json(&json!({ "moved": moved }))?;
    Ok(0)
}

pub fn restrict(paths: &[PathBuf]) -> Result<i32> {
    for path in paths {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("restrict {}", path.display()))?;
        }
        #[cfg(not(unix))]
        eprintln!(
            "{}: this platform has no owner-only mode; the file keeps its permissions",
            path.display()
        );
    }
    crate::print_json(&json!({ "restricted": cfg!(unix), "paths": paths }))?;
    Ok(0)
}

pub fn decide(home: &Path, args: &DecideArgs) -> Result<i32> {
    use std::io::Write;
    let mut line = serde_json::to_value(args)?;
    if let Some(line) = line.as_object_mut() {
        line.insert("date".into(), json!(Utc::now().date_naive()));
    }
    let path = ledger(home);
    std::fs::create_dir_all(home.join("learn"))?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    file.write_all(format!("{line}\n").as_bytes())?;
    crate::print_json(&line)?;
    Ok(0)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
