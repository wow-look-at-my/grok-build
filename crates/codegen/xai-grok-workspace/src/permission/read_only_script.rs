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
        "gh" => gh_subcommand_is_read_only(words.get(1..).unwrap_or_default()),
        head => READ_ONLY_PROGRAMS.contains(&head),
    }
}

#[cfg(test)]
mod tests {
    use super::bash_script_is_read_only;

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
