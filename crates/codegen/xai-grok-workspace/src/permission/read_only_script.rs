//! Whether a shell script only reads. The answer is not a permission decision: it says what a script does, not whether it may run.

use crate::permission::auto_mode::{find_is_read_only, gh_subcommand_is_read_only};
use crate::permission::bash_command_splitting::{
    is_setup_command, try_parse_shell, try_parse_word_only_commands_sequence, unwrap_wrappers,
};
use crate::permission::grants::{is_dangerous_command_words, is_safe_command_words};
use crate::permission::policy::normalized_command_head;
use crate::permission::shell_access::{command_write_paths_split, is_safe_write_sink};

/// Programs that only read, on top of the permission safe list.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "[",
    "basename",
    "cmp",
    "column",
    "comm",
    "df",
    "diff",
    "dirname",
    "du",
    "false",
    "file",
    "fold",
    "free",
    "hexdump",
    "id",
    "jq",
    "md5sum",
    "nl",
    "nproc",
    "od",
    "printenv",
    "readlink",
    "realpath",
    "rev",
    "seq",
    "sha1sum",
    "sha256sum",
    "stat",
    "strings",
    "test",
    "true",
    "type",
    "uname",
    "which",
    "xxd",
];

/// True when every command of `script` only reads and no redirect writes a file.
/// A script that does not parse into plain commands is not read-only: nothing can vouch for it.
pub fn bash_script_is_read_only(script: &str) -> bool {
    let Some(tree) = try_parse_shell(script) else {
        return false;
    };
    let writes = command_write_paths_split(tree.root_node(), script);
    let writes_a_file = writes.unextracted_write_redirect
        || !writes.creation_paths.is_empty()
        || writes
            .redirect_paths
            .iter()
            .chain(&writes.word_paths)
            .any(|path| !is_safe_write_sink(path));
    if writes_a_file {
        return false;
    }
    let Some(commands) = try_parse_word_only_commands_sequence(&tree, script) else {
        return false;
    };
    commands.iter().all(|command| {
        let words = unwrap_wrappers(command.words());
        is_setup_command(words) || words_only_read(words)
    })
}

/// How a shell script uses a program that sleeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptSleep {
    /// No command of the script sleeps.
    None,
    /// A command sleeps, and the script also does work or tests a condition.
    BesideWork,
    /// The script only sleeps. It is a timer.
    Only,
}

/// Programs that wait for time to pass.
const SLEEP_PROGRAMS: &[&str] = &["sleep", "usleep", "watch"];
/// Programs that do no work beside a sleep.
const NO_WORK_PROGRAMS: &[&str] = &[":", "date", "echo", "printf", "true"];
/// Shells that run the script their `-c` argument holds.
const SHELL_PROGRAMS: &[&str] = &["bash", "dash", "ksh", "sh", "zsh"];
/// A shell in a shell in a shell is as deep as the walk follows.
const MAX_NESTED_SCRIPTS: u8 = 3;

/// Whether a command of `script` sleeps, and whether the script does more than that.
/// A script the parser cannot read in full counts as one that sleeps when the word is in it.
pub fn bash_script_sleep(script: &str) -> ScriptSleep {
    let mut found = SleepWalk::default();
    walk_for_sleep(script, MAX_NESTED_SCRIPTS, &mut found);
    match (found.sleeps, found.works) {
        (false, _) => ScriptSleep::None,
        (true, true) => ScriptSleep::BesideWork,
        (true, false) => ScriptSleep::Only,
    }
}

#[derive(Default)]
struct SleepWalk {
    sleeps: bool,
    /// A command does work, or a loop or a test decides when the script ends.
    works: bool,
}

fn walk_for_sleep(script: &str, nested_left: u8, found: &mut SleepWalk) {
    let Some(tree) = try_parse_shell(script) else {
        found.sleeps |= has_sleep_word(script);
        return;
    };
    if tree.root_node().has_error() {
        found.sleeps |= has_sleep_word(script);
    }
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command" => note_command(node, script, nested_left, found),
            "while_statement"
            | "for_statement"
            | "c_style_for_statement"
            | "if_statement"
            | "test_command"
            | "case_statement" => found.works = true,
            _ => {}
        }
        for index in 0..node.child_count() {
            if let Some(child) = u32::try_from(index).ok().and_then(|i| node.child(i)) {
                stack.push(child);
            }
        }
    }
}

fn note_command(node: tree_sitter::Node<'_>, script: &str, nested_left: u8, found: &mut SleepWalk) {
    let mut words: Vec<String> = Vec::new();
    for index in 0..node.child_count() {
        let Some(child) = u32::try_from(index).ok().and_then(|i| node.child(i)) else {
            continue;
        };
        if matches!(
            child.kind(),
            "variable_assignment" | "file_redirect" | "heredoc_redirect" | "herestring_redirect"
        ) {
            continue;
        }
        if let Ok(text) = child.utf8_text(script.as_bytes()) {
            words.push(text.to_owned());
        }
    }
    let words = unwrap_wrappers(&words);
    let Some(head) = normalized_command_head(words) else {
        return;
    };
    if SLEEP_PROGRAMS.contains(&head.as_str()) {
        found.sleeps = true;
        return;
    }
    if NO_WORK_PROGRAMS.contains(&head.as_str()) {
        return;
    }
    if SHELL_PROGRAMS.contains(&head.as_str()) && nested_left > 0 {
        let inner = words
            .iter()
            .skip_while(|word| word.as_str() != "-c")
            .nth(1)
            .map(|word| word.trim_matches(['"', '\'']));
        if let Some(inner) = inner {
            walk_for_sleep(inner, nested_left - 1, found);
            return;
        }
    }
    found.works = true;
}

/// Whether `sleep` stands in `script` as a word of its own. For a script the parser cannot vouch for.
fn has_sleep_word(script: &str) -> bool {
    script
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}'))
        .any(|word| {
            let name = word.rsplit('/').next().unwrap_or(word);
            SLEEP_PROGRAMS.contains(&name)
        })
}

fn words_only_read(words: &[String]) -> bool {
    if is_dangerous_command_words(words) {
        return false;
    }
    if is_safe_command_words(words) {
        return true;
    }
    let Some(head) = normalized_command_head(words) else {
        return false;
    };
    match head.as_str() {
        "find" => find_is_read_only(words),
        "gh" => gh_subcommand_is_read_only(words),
        head => READ_ONLY_PROGRAMS.contains(&head),
    }
}

#[cfg(test)]
mod tests {
    use super::{ScriptSleep, bash_script_is_read_only, bash_script_sleep};

    #[test]
    fn a_script_that_runs_sleep_is_found_through_wrappers_loops_and_shells() {
        for script in [
            "sleep 5 && cargo check",
            "cargo build; /bin/sleep 0.5; ls",
            "while [ ! -e done.flag ]; do sleep 1; done",
            "for i in 1 2 3; do sleep 5; curl -s localhost:8080 && break; done",
            "until curl -sf localhost:8080; do sleep 2; done",
            "timeout 60 sleep 30; ls",
            "bash -c 'sleep 5; ls'",
        ] {
            assert_eq!(
                bash_script_sleep(script),
                ScriptSleep::BesideWork,
                "{script}"
            );
        }
    }

    #[test]
    fn a_script_that_only_sleeps_is_a_timer() {
        for script in [
            "sleep 60",
            "sleep 30; echo done",
            "env TZ=UTC sleep 10",
            "sleep 5 && sleep 5",
            "watch -n 5 git status",
        ] {
            assert_eq!(bash_script_sleep(script), ScriptSleep::Only, "{script}");
        }
    }

    #[test]
    fn a_script_that_names_sleep_without_running_it_does_not_sleep() {
        for script in [
            "cargo test",
            "echo 'sleep 5'",
            "grep -rn sleep src",
            "man sleep",
            "cat sleep.log",
        ] {
            assert_eq!(bash_script_sleep(script), ScriptSleep::None, "{script}");
        }
    }

    #[test]
    fn a_script_of_reads_is_read_only() {
        for script in [
            "ls -la",
            "git status",
            "git log --oneline -5 && git diff --stat",
            "cd src && rg -n TODO .",
            "cat Cargo.toml | head -20",
            "find . -name '*.rs' | wc -l",
            "stat README.md; file README.md",
            "gh pr view 12",
            "timeout 5 ls",
            "ls 2>/dev/null",
        ] {
            assert!(bash_script_is_read_only(script), "{script}");
        }
    }

    #[test]
    fn a_script_that_changes_something_is_not_read_only() {
        for script in [
            "rm -rf target",
            "cargo build",
            "git commit -m x",
            "git push",
            "ls && touch marker",
            "echo hi > out.txt",
            "cat a | tee b",
            "mkdir build",
            "find . -name '*.o' -delete",
            "gh pr merge 12",
            "sed -i s/a/b/ file",
            "ls; $(rm x)",
            "kill 123",
        ] {
            assert!(!bash_script_is_read_only(script), "{script}");
        }
    }
}
