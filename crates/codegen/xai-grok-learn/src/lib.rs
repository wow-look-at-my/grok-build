//! The `/learn` skill: its files, and the native `grok learn` commands it runs.
//! No part of it starts an interpreter.

#![deny(clippy::indexing_slicing)]

mod collect;
mod estimate;
mod session;
mod skill;
mod state;
mod surfaces;
mod usage;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};

pub use collect::CollectArgs;
pub use skill::{SKILL, WORKFLOW, WORKFLOW_PATH, install_skill};
pub use state::{DecideArgs, MarkArgs, TrashArgs, WaitArgs};

#[derive(Debug, Clone, Args)]
pub struct LearnArgs {
    /// Read this grok home instead of the active one.
    #[arg(long, global = true)]
    pub grok_home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: LearnCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum LearnCommand {
    /// Collect the sessions a person sat at into a run directory
    Collect(CollectArgs),
    /// Print the recorded state. Exits 3 when a run is pending
    Status,
    /// Record the status of a run
    Mark(MarkArgs),
    /// Block until the report of a run exists
    Wait(WaitArgs),
    /// Move a retired skill, workflow or hook to the trash of a run
    Trash(TrashArgs),
    /// Give files owner-only permissions
    Restrict {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Append one curation decision to the ledger
    Decide(DecideArgs),
}

/// Runs one command and returns its exit code.
pub fn run(args: LearnArgs) -> Result<i32> {
    let home = match args.grok_home {
        Some(home) => std::path::absolute(home)?,
        None => xai_grok_config::grok_home(),
    };
    match args.command {
        LearnCommand::Collect(args) => collect::run(&home, &args),
        LearnCommand::Status => state::status(&home),
        LearnCommand::Mark(args) => state::mark_command(&home, &args),
        LearnCommand::Wait(args) => state::wait_command(&home, &args),
        LearnCommand::Trash(args) => state::trash(&home, &args),
        LearnCommand::Restrict { paths } => state::restrict(&paths),
        LearnCommand::Decide(args) => state::decide(&home, &args),
    }
}

/// Prints one JSON value on stdout, as one line.
fn print_json(value: &serde_json::Value) -> Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}")?;
    out.flush()?;
    Ok(())
}

/// Reads a JSON file. An absent file is `None`, and a malformed file is an error.
fn read_json(path: &std::path::Path) -> Result<Option<serde_json::Value>> {
    use anyhow::Context;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parse {}", path.display()))
        .map(Some)
}

fn write_json(path: &std::path::Path, value: &impl serde::Serialize) -> Result<()> {
    use anyhow::Context;
    let bytes = serde_json::to_vec_pretty(value)?;
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
