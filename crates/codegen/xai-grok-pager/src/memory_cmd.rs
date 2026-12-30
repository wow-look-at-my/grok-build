use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Subcommand;
use serde_json::json;
use xai_grok_shell::session::memory::storage::MemoryStorage;
use xai_grok_shell::session::memory::{
    ExportOptions, ImportOptions, NewFact, add_fact, export_scopes, import_scopes, list_facts,
    replace_fact, restore_fact, retire_fact_by_id, scope_names, stored_scopes,
};

#[derive(Debug, clap::Args, Clone)]
pub struct MemoryArgs {
    /// Use this grok home instead of the active one
    #[arg(long, global = true, value_name = "PATH")]
    pub grok_home: Option<PathBuf>,
    /// Print the result as JSON
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: MemoryCommand,
}

#[derive(Debug, Subcommand, Clone)]
pub enum FactCommand {
    /// Add one fact to a topic. A topic that does not exist is made.
    Add {
        /// `global` or `workspace:<name>`. Default: the workspace of this directory.
        #[arg(long)]
        scope: Option<String>,
        /// The topic name
        #[arg(long)]
        topic: String,
        /// The title of a new topic
        #[arg(long)]
        title: Option<String>,
        /// The heading of the section
        #[arg(long)]
        section: String,
        /// The text of the fact
        #[arg(long)]
        text: String,
        /// What made this edit
        #[arg(long)]
        source: Option<String>,
    },
    /// Give one fact new text. The text stays as a retired fact.
    Replace {
        #[arg(long)]
        scope: Option<String>,
        /// The id of the fact
        #[arg(long)]
        id: i64,
        /// The new text of the fact
        #[arg(long)]
        text: String,
        #[arg(long)]
        source: Option<String>,
    },
    /// Retire one fact
    Retire {
        #[arg(long)]
        scope: Option<String>,
        /// The id of the fact
        #[arg(long)]
        id: i64,
        /// Why the fact no longer holds
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        source: Option<String>,
    },
    /// Put a retired fact back
    Restore {
        #[arg(long)]
        scope: Option<String>,
        /// The id of the retired fact
        #[arg(long)]
        id: i64,
        #[arg(long)]
        source: Option<String>,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum MemoryCommand {
    /// Clear memory files (workspace by default)
    Clear {
        /// Clear workspace-scoped memory (MEMORY.md, sessions/, index.sqlite)
        #[arg(long, group = "scope")]
        workspace: bool,
        /// Clear global MEMORY.md
        #[arg(long, group = "scope")]
        global: bool,
        /// Clear both workspace and global memory
        #[arg(long, group = "scope")]
        all: bool,
        /// Skip confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Write every stored memory as Markdown files under a directory
    Export {
        /// The directory to write to. It gets one directory for each scope.
        dir: PathBuf,
        /// Write the topics and `tombstones.json` only, and no note
        #[arg(long)]
        topics_only: bool,
        /// A scope to write: `global` or `workspace:<name>`. Default: every scope.
        #[arg(long, value_name = "NAME")]
        scope: Vec<String>,
    },
    /// Read an exported directory back into the memory database
    Import {
        /// A directory that `export` wrote, with or without edits.
        dir: PathBuf,
        /// Read the topics and `tombstones.json` only, and no note
        #[arg(long)]
        topics_only: bool,
        /// A scope to read: `global` or `workspace:<name>`. Default: every scope.
        #[arg(long, value_name = "NAME")]
        scope: Vec<String>,
        /// Make the database of a scope that the directory holds and this machine lacks
        #[arg(long)]
        create_missing_scopes: bool,
        /// Keep each fact that the directory lacks. Retire only what `tombstones.json` lists.
        #[arg(long)]
        merge: bool,
    },
    /// List topics, sections and facts with their ids
    List {
        /// `global` or `workspace:<name>`. Default: every scope.
        #[arg(long)]
        scope: Option<String>,
        /// One topic name
        #[arg(long)]
        topic: Option<String>,
        /// List retired facts too
        #[arg(long)]
        include_retired: bool,
    },
    /// Change one fact
    Fact {
        #[command(subcommand)]
        command: FactCommand,
    },
}

struct ClearTarget {
    label: &'static str,
    path: PathBuf,
    clear: fn(&MemoryStorage) -> std::io::Result<bool>,
}

fn workspace_target(storage: &MemoryStorage) -> ClearTarget {
    ClearTarget {
        label: "workspace memory",
        path: storage.workspace_dir().to_path_buf(),
        clear: |s| s.clear_workspace(),
    }
}

fn global_target(storage: &MemoryStorage) -> ClearTarget {
    ClearTarget {
        label: if storage.mode().is_v2() {
            "global memory"
        } else {
            "global MEMORY.md"
        },
        path: if storage.mode().is_v2() {
            storage.global_dir().to_path_buf()
        } else {
            storage.global_memory_file()
        },
        clear: |s| s.clear_global(),
    }
}

// frag.rs holds scope_dir.

pub fn run(args: MemoryArgs, mode: xai_grok_shell::config::MemoryMode) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let root_override = args.grok_home.as_ref().map(|home| home.join("memory-v2"));
    let storage = MemoryStorage::new_for_mode(&cwd, root_override.as_deref(), mode);
    let json = args.json;
    let result = match args.command {
        MemoryCommand::Clear {
            global, all, yes, ..
        } => {
            let targets = if all {
                vec![workspace_target(&storage), global_target(&storage)]
            } else if global {
                vec![global_target(&storage)]
            } else {
                vec![workspace_target(&storage)]
            };
            return run_clear(&storage, &targets, yes);
        }
        MemoryCommand::Export {
            dir,
            topics_only,
            scope,
        } => run_export(
            &storage,
            &dir,
            &ExportOptions {
                topics_only,
                scopes: scope,
            },
            json,
        ),
        MemoryCommand::Import {
            dir,
            topics_only,
            scope,
            create_missing_scopes,
            merge,
        } => run_import(
            &storage,
            &dir,
            &ImportOptions {
                topics_only,
                merge,
                create_missing_scopes,
                scopes: scope,
            },
            json,
        ),
        MemoryCommand::List {
            scope,
            topic,
            include_retired,
        } => run_list(
            &storage,
            scope.as_deref(),
            topic.as_deref(),
            include_retired,
            json,
        ),
        MemoryCommand::Fact { command } => run_fact(&storage, command, json),
    };
    if let Err(error) = &result
        && json
    {
        println!("{}", json!({ "ok": false, "error": format!("{error:#}") }));
    }
    result
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn memory_root(storage: &MemoryStorage) -> Result<PathBuf> {
    storage
        .global_dir()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow::anyhow!("the memory directory has no parent"))
}

fn describe(error: impl std::error::Error + Send + Sync + 'static) -> anyhow::Error {
    anyhow::anyhow!("{:#}", anyhow::Error::from(error))
}

/// The name and the directory of a scope. With no scope, the workspace of this directory.
fn scope_dir(
    storage: &MemoryStorage,
    root: &Path,
    scope: Option<&str>,
) -> Result<(String, PathBuf)> {
    let Some(scope) = scope.map(str::trim).filter(|scope| *scope != "workspace") else {
        let dir = storage.workspace_dir().to_path_buf();
        let name = dir.strip_prefix(root).map_or_else(
            |_| dir.display().to_string(),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        );
        return Ok((name, dir));
    };
    let name = scope_names(&[scope.to_owned()])
        .map_err(describe)?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("`{scope}` is not a scope"))?;
    Ok((name.clone(), root.join(name)))
}

fn run_fact(storage: &MemoryStorage, command: FactCommand, json: bool) -> Result<()> {
    let root = memory_root(storage)?;
    let now = unix_now();
    let (scope, outcome) = match command {
        FactCommand::Add {
            scope,
            topic,
            title,
            section,
            text,
            source,
        } => {
            let (scope, dir) = scope_dir(storage, &root, scope.as_deref())?;
            let new = NewFact {
                topic: &topic,
                title: title.as_deref(),
                section: &section,
                text: &text,
                source: source.as_deref(),
            };
            (scope, add_fact(&dir, &new, now))
        }
        FactCommand::Replace {
            scope,
            id,
            text,
            source,
        } => {
            let (scope, dir) = scope_dir(storage, &root, scope.as_deref())?;
            (scope, replace_fact(&dir, id, &text, source.as_deref(), now))
        }
        FactCommand::Retire {
            scope,
            id,
            reason,
            source,
        } => {
            let (scope, dir) = scope_dir(storage, &root, scope.as_deref())?;
            let outcome = retire_fact_by_id(&dir, id, reason.as_deref(), source.as_deref(), now);
            (scope, outcome)
        }
        FactCommand::Restore { scope, id, source } => {
            let (scope, dir) = scope_dir(storage, &root, scope.as_deref())?;
            (scope, restore_fact(&dir, id, source.as_deref(), now))
        }
    };
    let outcome = outcome.map_err(describe)?;
    if json {
        println!(
            "{}",
            json!({
                "ok": true,
                "scope": scope,
                "topic": outcome.topic,
                "fact_id": outcome.fact_id,
                "superseded_id": outcome.superseded_id,
                "statement_key": outcome.statement_key,
                "rendered_path": outcome.rendered_path,
            })
        );
        return Ok(());
    }
    match outcome.superseded_id {
        Some(old) => println!(
            "{scope}: fact {} of topic `{}` takes the place of fact {old}",
            outcome.fact_id, outcome.topic
        ),
        None => println!(
            "{scope}: fact {} of topic `{}`",
            outcome.fact_id, outcome.topic
        ),
    }
    Ok(())
}

fn run_list(
    storage: &MemoryStorage,
    scope: Option<&str>,
    topic: Option<&str>,
    include_retired: bool,
    json: bool,
) -> Result<()> {
    let root = memory_root(storage)?;
    let scopes = match scope {
        Some(scope) => vec![scope_dir(storage, &root, Some(scope))?],
        None => stored_scopes(&root)
            .into_iter()
            .map(|name| (name.clone(), root.join(name)))
            .collect(),
    };
    let mut listed = Vec::new();
    for (name, dir) in scopes {
        let topics = list_facts(&dir, topic, include_retired, unix_now()).map_err(describe)?;
        listed.push((name, topics));
    }
    if json {
        let scopes: Vec<_> = listed
            .iter()
            .map(|(name, topics)| json!({ "scope": name, "topics": topics }))
            .collect();
        println!("{}", json!({ "ok": true, "scopes": scopes }));
        return Ok(());
    }
    for (name, topics) in &listed {
        println!("{name}");
        for topic in topics {
            println!(
                "  {} - {} ({} reads)",
                topic.topic, topic.title, topic.read_count
            );
            for section in &topic.sections {
                if !section.section.is_empty() {
                    println!("    ## {}", section.section);
                }
                for fact in &section.facts {
                    let mark = if fact.retired_at.is_some() {
                        " (retired)"
                    } else {
                        ""
                    };
                    let first = fact.statement.lines().next().unwrap_or_default();
                    println!("      [{}]{mark} {first}", fact.id);
                }
            }
        }
    }
    Ok(())
}

/// Reads an exported tree back into the memory database.
fn run_import(
    storage: &MemoryStorage,
    dir: &Path,
    options: &ImportOptions,
    json: bool,
) -> Result<()> {
    let root = memory_root(storage)?;
    if !dir.is_dir() {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let imported = import_scopes(&root, dir, options, unix_now())
        .map_err(|error| anyhow::anyhow!("import failed: {:#}", anyhow::Error::from(error)))?;
    if json {
        println!("{}", json!({ "ok": true, "scopes": imported }));
        return Ok(());
    }
    if imported.is_empty() {
        println!("Nothing to import: no scope in the directory matches a memory database.");
        return Ok(());
    }
    for scope in &imported {
        println!(
            "  {}: {} facts added, {} facts retired",
            scope.scope, scope.facts_added, scope.facts_retired
        );
    }
    println!("Memory imported from {}", dir.display());
    Ok(())
}

/// Writes the memory database of the chosen scopes as a Markdown tree.
fn run_export(
    storage: &MemoryStorage,
    dir: &Path,
    options: &ExportOptions,
    json: bool,
) -> Result<()> {
    let root = memory_root(storage)?;
    let exported = export_scopes(&root, dir, options, unix_now())
        .map_err(|error| anyhow::anyhow!("export failed: {:#}", anyhow::Error::from(error)))?;
    if json {
        let scopes: Vec<_> = exported
            .iter()
            .map(|(scope, counts)| {
                json!({
                    "scope": scope,
                    "topics": counts.topics,
                    "facts": counts.facts,
                    "retired_facts": counts.retired_facts,
                    "pending_observations": counts.pending_observations,
                    "archived_observations": counts.archived_observations,
                })
            })
            .collect();
        println!("{}", json!({ "ok": true, "dir": dir, "scopes": scopes }));
        return Ok(());
    }
    if exported.is_empty() {
        println!("Nothing to export: no memory database found.");
        return Ok(());
    }
    for (scope, counts) in &exported {
        println!(
            "  {scope}: {} topics, {} facts, {} pending notes, {} archived notes",
            counts.topics, counts.facts, counts.pending_observations, counts.archived_observations
        );
    }
    println!("Memory exported to {}", dir.display());
    Ok(())
}

fn run_clear(storage: &MemoryStorage, targets: &[ClearTarget], skip_confirm: bool) -> Result<()> {
    let existing: Vec<_> = targets.iter().filter(|t| t.path.exists()).collect();

    if existing.is_empty() {
        println!("Nothing to clear: no memory files found.");
        return Ok(());
    }

    println!("The following will be deleted:");
    for t in &existing {
        println!("  {}: {}", t.label, t.path.display());
    }

    if !skip_confirm {
        print!("\nAre you sure? [y/N] ");
        std::io::stdout().flush()?;

        let mut input = String::new();
        std::io::stdin().read_line(&mut input)?;
        if !matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    let mut cleared = false;
    let mut errors: Vec<String> = Vec::new();
    for t in targets {
        match (t.clear)(storage) {
            Ok(true) => {
                cleared = true;
                println!("  Cleared: {}", t.label);
            }
            Ok(false) => {} // nothing to clear for this scope
            Err(e) => {
                errors.push(format!("{}: {e}", t.label));
            }
        }
    }

    if cleared && errors.is_empty() {
        println!("Memory cleared.");
    } else if cleared {
        println!("Memory partially cleared. Errors:");
        for e in &errors {
            eprintln!("  {e}");
        }
    } else if !errors.is_empty() {
        eprintln!("Failed to clear memory:");
        for e in &errors {
            eprintln!("  {e}");
        }
        return Err(anyhow::anyhow!("clear failed"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: MemoryArgs,
    }

    fn parse(words: &[&str]) -> Result<MemoryArgs, clap::Error> {
        <Cli as clap::Parser>::try_parse_from(
            std::iter::once("memory").chain(words.iter().copied()),
        )
        .map(|cli| cli.args)
    }

    #[test]
    fn every_memory_command_in_the_learn_skill_parses() {
        let mut parsed = 0;
        for line in xai_grok_learn::SKILL.lines() {
            let Some(rest) = line.strip_prefix(concat!("\"$", "{GROK_BIN}\" memory ")) else {
                continue;
            };
            let words: Vec<&str> = rest
                .split_whitespace()
                .map(|word| match word {
                    "<fact_id>" => "1",
                    word => word.trim_matches('"'),
                })
                .collect();
            if let Err(error) = parse(&words) {
                panic!("{line}\n{error}");
            }
            parsed += 1;
        }
        assert!(parsed >= 4, "only {parsed} commands were found");
    }

    #[test]
    fn the_common_flags_are_taken_after_a_subcommand() {
        let args = parse(&[
            "import",
            "tree",
            "--topics-only",
            "--merge",
            "--create-missing-scopes",
            "--scope",
            "global",
            "--scope",
            "workspace:ws",
            "--grok-home",
            "home",
            "--json",
        ])
        .unwrap();
        assert!(args.json);
        assert_eq!(args.grok_home.as_deref(), Some(Path::new("home")));
        let MemoryCommand::Import { scope, merge, .. } = args.command else {
            panic!("not an import");
        };
        assert!(merge);
        assert_eq!(scope, ["global", "workspace:ws"]);
    }
}
