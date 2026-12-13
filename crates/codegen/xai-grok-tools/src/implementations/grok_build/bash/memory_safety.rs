//! Shell guard for memory: a command that names the memory directory does not run.
use std::path::{Path, PathBuf};

/// The directory that holds every scope: the parent of the global scope root.
fn memory_root(scope_roots: &[PathBuf]) -> Option<&Path> {
    scope_roots.first().and_then(|global| global.parent())
}

/// Each way a shell line spells `path`: as it is, and from the home directory.
fn spellings(path: &Path, home: Option<&Path>) -> Vec<String> {
    let mut spellings = vec![path.to_string_lossy().into_owned()];
    if let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) {
        let relative = relative.to_string_lossy();
        for prefix in ["~", "$HOME", "${HOME}"] {
            spellings.push(format!("{prefix}/{relative}"));
        }
    }
    spellings
}

/// If `command` names the memory directory, return the refusal for the model. `None` means
/// the command may run.
pub(super) fn memory_command_violation(
    command: &str,
    scope_roots: &[PathBuf],
    home: Option<&Path>,
) -> Option<String> {
    let root = memory_root(scope_roots)?;
    let mut needles = spellings(root, home);
    // A workspace scope can live outside the directory of the global scope.
    for scope in scope_roots.iter().skip(1) {
        if !scope.starts_with(root) {
            needles.extend(spellings(scope, home));
        }
    }
    let root_name = root.file_name()?.to_string_lossy();
    for prefix in ["$GROK_HOME", "${GROK_HOME}"] {
        needles.push(format!("{prefix}/{root_name}"));
    }
    needles
        .iter()
        .any(|needle| !needle.is_empty() && command.contains(needle.as_str()))
        .then(|| {
            format!(
                "Refusing a shell command that names the memory directory {}. Memory is a \
				 database, and its files are a read-only mirror. No command writes, moves or \
				 deletes them, and none opens the database. Read memory with the file tools.",
                root.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/home/u/.grok/memory-v2/global"),
            PathBuf::from("/home/u/.grok/memory-v2/workspaces/repo"),
        ]
    }

    fn refused(command: &str) -> bool {
        memory_command_violation(command, &roots(), Some(Path::new("/home/u"))).is_some()
    }

    #[test]
    fn a_command_that_names_the_memory_directory_is_refused() {
        for command in [
            "echo x >> /home/u/.grok/memory-v2/global/topics/build.md",
            "rm -rf ~/.grok/memory-v2",
            "sqlite3 $HOME/.grok/memory-v2/global/memory_state.sqlite 'DELETE FROM memory_facts'",
            "cp notes.md \"${HOME}/.grok/memory-v2/workspaces/repo/observations/_inbox/\"",
            "cd $GROK_HOME/memory-v2 && rm -r global",
            "cat /home/u/.grok/memory-v2/global/MEMORY.md",
        ] {
            assert!(refused(command), "{command}");
        }
    }

    #[test]
    fn a_command_that_only_shares_a_word_with_the_directory_runs() {
        for command in [
            "grep -rn memory-v2 crates/",
            "ls ~/.grok",
            "cargo test -p xai-grok-memory",
            "cat docs/memory-notes.md",
        ] {
            assert!(!refused(command), "{command}");
        }
    }

    #[test]
    fn a_session_with_no_memory_refuses_nothing() {
        assert!(memory_command_violation("rm -rf ~/.grok/memory-v2", &[], None).is_none());
    }

    #[test]
    fn a_workspace_scope_outside_the_global_directory_is_covered() {
        let roots = vec![
            PathBuf::from("/home/u/.grok/memory-v2/global"),
            PathBuf::from("/srv/scopes/repo"),
        ];
        assert!(
            memory_command_violation("rm /srv/scopes/repo/topics/a.md", &roots, None).is_some()
        );
    }
}
