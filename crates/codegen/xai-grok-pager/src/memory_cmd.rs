use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use xai_grok_shell::session::memory::storage::MemoryStorage;

#[derive(Debug, clap::Args, Clone)]
pub struct MemoryArgs {
    #[command(subcommand)]
    pub command: MemoryCommand,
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
    },
    /// Read an exported directory back into the memory database
    Import {
        /// A directory that `export` wrote, with or without edits.
        dir: PathBuf,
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

pub fn run(args: MemoryArgs, mode: xai_grok_shell::config::MemoryMode) -> Result<()> {
    match args.command {
        MemoryCommand::Clear {
            global, all, yes, ..
        } => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
            let storage = MemoryStorage::new_for_mode(&cwd, None, mode);

            let targets = if all {
                vec![workspace_target(&storage), global_target(&storage)]
            } else if global {
                vec![global_target(&storage)]
            } else {
                vec![workspace_target(&storage)]
            };

            run_clear(&storage, &targets, yes)
        }
        MemoryCommand::Export { dir } => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
            let storage = MemoryStorage::new_for_mode(&cwd, None, mode);
            run_export(&storage, &dir)
        }
        MemoryCommand::Import { dir } => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
            let storage = MemoryStorage::new_for_mode(&cwd, None, mode);
            run_import(&storage, &dir)
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Reads an exported tree back into the memory database. Only the person at
/// the terminal starts this. It is the way that text from a file becomes
/// memory.
fn run_import(storage: &MemoryStorage, dir: &std::path::Path) -> Result<()> {
    let root = storage
        .global_dir()
        .parent()
        .ok_or_else(|| anyhow::anyhow!("the memory directory has no parent"))?;
    if !dir.is_dir() {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let imported = xai_grok_shell::session::memory::import_all_scope_rows(root, dir, unix_now())
        .map_err(|error| anyhow::anyhow!("import failed: {error}"))?;
    if imported.is_empty() {
        println!("Nothing to import: no scope in the directory matches a memory database.");
        return Ok(());
    }
    for scope in &imported {
        println!("  {scope}");
    }
    println!("Memory imported from {}", dir.display());
    Ok(())
}

/// Writes the memory database of every scope as a Markdown tree. The tree has the layout
/// of the memory directory, so it can stand in for one.
fn run_export(storage: &MemoryStorage, dir: &std::path::Path) -> Result<()> {
    let root = storage
        .global_dir()
        .parent()
        .ok_or_else(|| anyhow::anyhow!("the memory directory has no parent"))?;
    let exported = xai_grok_shell::session::memory::export_all_scope_rows(root, dir, unix_now())
        .map_err(|error| anyhow::anyhow!("export failed: {error}"))?;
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
