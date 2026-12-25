//! Bash guard: a heredoc does not write a file that a file tool can write.

use super::git_safety::{is_repo_content, resolve_operand, split_statements, tokenize};
use crate::types::template_renderer::TemplateRenderer;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Words that come before the command name and are not the command.
const PREFIX_WORDS: [&str; 3] = ["sudo", "command", "exec"];

/// The names of the tools that write file content, joined for a sentence. `None` when the
/// toolset has no such tool: the shell is then the only way to write a file.
pub fn file_tool_names(renderer: &TemplateRenderer) -> Option<String> {
    let names: Vec<String> = ["${{ tools.by_kind.edit }}", "${{ tools.by_kind.write }}"]
        .into_iter()
        .filter_map(|template| renderer.render(template).ok())
        .filter(|name| !name.is_empty())
        .collect();
    (!names.is_empty()).then(|| names.join(" or "))
}

/// The model-facing refusal. `file_tools` names the tools that write file content.
pub fn refusal(path: &Path, file_tools: &str) -> String {
    format!(
        "Refusing to write {} with a heredoc. File content does not go through the shell: \
         create or change the file with {file_tools}. A gitignored file and a file outside a git \
         repository can still be written this way.",
        path.display()
    )
}

/// The file that `command` fills from a heredoc through `cat` or `tee`. This is when the file
/// is inside a git repository and git does not ignore it. `None` means the command can run.
pub fn heredoc_write_target(command: &str, cwd: &Path) -> Option<PathBuf> {
    for line in command_lines(command) {
        let segments = split_statements(line);
        for (at, segment) in segments.iter().enumerate() {
            let words = tokenize(segment);
            if !words
                .iter()
                .any(|word| after_heredoc_operator(word).is_some())
            {
                continue;
            }
            let targets = match command_name(&words) {
                Some("tee") => operands(&words),
                Some("cat") => {
                    let redirected = redirect_targets(&words);
                    if redirected.is_empty() {
                        piped_tee_operands(segments.get(at + 1).copied())
                    } else {
                        redirected
                    }
                }
                _ => continue,
            };
            if let Some(path) = targets.iter().find_map(|target| repo_file(target, cwd)) {
                return Some(path);
            }
        }
    }
    None
}

/// The lines of `command` that are not the body of a heredoc.
fn command_lines(command: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut open: VecDeque<String> = VecDeque::new();
    for line in command.lines() {
        if let Some(delimiter) = open.front() {
            if line.trim_start_matches('\t') == delimiter {
                open.pop_front();
            }
            continue;
        }
        lines.push(line);
        open.extend(heredoc_delimiters(&tokenize(line)));
    }
    lines
}

/// The text after the `<<` or `<<-` at the start of `word`. `None` for a here-string (`<<<`)
/// and for any other word.
fn after_heredoc_operator(word: &str) -> Option<&str> {
    let rest = word.strip_prefix("<<")?;
    if rest.starts_with('<') {
        return None;
    }
    Some(rest.strip_prefix('-').unwrap_or(rest))
}

fn heredoc_delimiters(words: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let Some(rest) = after_heredoc_operator(word) else {
            continue;
        };
        // `<<EOF>file` holds the delimiter and a redirect in one word.
        let glued = rest.split('>').next().unwrap_or_default();
        let delimiter = if glued.is_empty() {
            words.next().cloned().unwrap_or_default()
        } else {
            glued.to_owned()
        };
        if !delimiter.is_empty() {
            found.push(delimiter);
        }
    }
    found
}

fn command_name(words: &[String]) -> Option<&str> {
    let word = words
        .iter()
        .find(|word| !PREFIX_WORDS.contains(&word.as_str()))?;
    Some(word.rsplit('/').next().unwrap_or(word))
}

/// The text after a redirect of standard output at the start of `word`. `None` for any other
/// word, such as `2>log`.
fn after_stdout_redirect(word: &str) -> Option<&str> {
    let word = word.strip_prefix('1').unwrap_or(word);
    let word = word.strip_prefix('&').unwrap_or(word);
    let rest = word.strip_prefix('>')?;
    let rest = rest.strip_prefix('>').unwrap_or(rest);
    Some(rest.strip_prefix('|').unwrap_or(rest))
}

/// The files that the words redirect standard output to.
fn redirect_targets(words: &[String]) -> Vec<String> {
    let mut targets = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let word = match after_heredoc_operator(word) {
            Some(rest) => match rest.find('>').and_then(|at| rest.get(at..)) {
                Some(redirect) => redirect,
                None => continue,
            },
            None => word.as_str(),
        };
        let Some(rest) = after_stdout_redirect(word) else {
            continue;
        };
        let target = if rest.is_empty() {
            words.next().map(String::as_str).unwrap_or_default()
        } else {
            rest
        };
        // `>&2` copies a file descriptor.
        if !target.is_empty() && !target.starts_with('&') {
            targets.push(target.to_owned());
        }
    }
    targets
}

/// The operands of the command: its words that are no flag, no heredoc and no redirect.
fn operands(words: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut words = words
        .iter()
        .skip_while(|word| PREFIX_WORDS.contains(&word.as_str()))
        .skip(1);
    while let Some(word) = words.next() {
        let operator_tail = after_heredoc_operator(word).or_else(|| after_stdout_redirect(word));
        if let Some(tail) = operator_tail {
            if tail.is_empty() {
                words.next();
            }
            continue;
        }
        if !word.starts_with('-') && !word.contains(['<', '>']) {
            found.push(word.clone());
        }
    }
    found
}

/// The files that `tee` writes, when the segment after the pipe runs `tee`.
fn piped_tee_operands(next_segment: Option<&str>) -> Vec<String> {
    let Some(next_segment) = next_segment else {
        return Vec::new();
    };
    let words = tokenize(next_segment);
    if command_name(&words) == Some("tee") {
        operands(&words)
    } else {
        Vec::new()
    }
}

/// `target` as a path, when it names a file that is repository content.
fn repo_file(target: &str, cwd: &Path) -> Option<PathBuf> {
    // Only the shell can resolve a variable, a command substitution or the home shortcut.
    if target.starts_with('~') || target.starts_with("/dev/") || target.contains(['$', '`']) {
        return None;
    }
    let path = resolve_operand(cwd, target);
    is_repo_content(&path, cwd).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(dir.path().join(".gitignore"), "ignored/\n*.log\n").unwrap();
        dir
    }

    fn target(dir: &TempDir, command: &str) -> Option<String> {
        let cwd = dunce::canonicalize(dir.path()).unwrap();
        heredoc_write_target(command, &cwd).map(|path| {
            path.strip_prefix(&cwd)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned()
        })
    }

    #[test]
    fn the_file_tools_are_named_only_when_the_toolset_has_one() {
        use crate::types::tool::ToolKind;
        use std::collections::HashMap;
        let renderer = |tools: &[(ToolKind, &str)]| {
            TemplateRenderer::new(
                tools
                    .iter()
                    .map(|(kind, name)| (*kind, name.to_string()))
                    .collect(),
                HashMap::new(),
            )
        };
        let both = renderer(&[
            (ToolKind::Edit, "search_replace"),
            (ToolKind::Write, "write"),
        ]);
        assert_eq!(
            file_tool_names(&both).as_deref(),
            Some("search_replace or write")
        );
        let only_edit = renderer(&[(ToolKind::Edit, "search_replace")]);
        assert_eq!(
            file_tool_names(&only_edit).as_deref(),
            Some("search_replace")
        );
        assert_eq!(
            file_tool_names(&renderer(&[(ToolKind::Execute, "bash")])),
            None
        );
    }

    #[test]
    fn a_heredoc_that_cat_or_tee_sends_into_a_repo_file_is_named() {
        let dir = repo();
        for command in [
            "cat > src/main.rs <<'EOF'\nfn main() {}\nEOF",
            "cat <<EOF > src/main.rs\nfn main() {}\nEOF",
            "cat << 'EOF' >> src/main.rs\nfn main() {}\nEOF",
            "cat <<-EOF >src/main.rs\n\tfn main() {}\n\tEOF",
            "cat <<EOF>src/main.rs\nfn main() {}\nEOF",
            "tee src/main.rs <<EOF\nfn main() {}\nEOF",
            "tee -a src/main.rs > /dev/null <<EOF\nfn main() {}\nEOF",
            "cat <<EOF | tee src/main.rs\nfn main() {}\nEOF",
            "cat <<EOF | sudo tee src/main.rs >/dev/null\nfn main() {}\nEOF",
            "mkdir -p src && cat > src/main.rs <<EOF\nfn main() {}\nEOF",
            "/bin/cat 1> src/main.rs <<EOF\nfn main() {}\nEOF",
        ] {
            assert_eq!(
                target(&dir, command).as_deref(),
                Some("src/main.rs"),
                "{command}"
            );
        }
    }

    #[test]
    fn a_heredoc_that_feeds_a_program_or_writes_no_file_can_run() {
        let dir = repo();
        for command in [
            "git commit -F - <<'EOF'\nsubject\n\nbody > not a redirect\nEOF",
            "cat <<EOF\nplain output\nEOF",
            "cat <<EOF | kubectl apply -f -\nkind: Pod\nEOF",
            "node - <<'EOF' > out.json\nconsole.log(1)\nEOF",
            "ssh host 'cat > remote.txt' <<EOF\ntext\nEOF",
            "cat <<EOF 2> errors.txt\ntext\nEOF",
            "cat <<EOF >&2\ntext\nEOF",
            "cat <<< 'here string' > src/main.rs",
            "cargo test > src/test-output.txt",
        ] {
            assert_eq!(target(&dir, command), None, "{command}");
        }
    }

    #[test]
    fn a_heredoc_body_is_not_read_as_a_command() {
        let dir = repo();
        let command = "git commit -F - <<'EOF'\ncat > src/main.rs <<INNER\nEOF";
        assert_eq!(target(&dir, command), None);
        let after_body = "cat <<'EOF'\ntext\nEOF\ncat > src/lib.rs <<EOF\nx\nEOF";
        assert_eq!(target(&dir, after_body).as_deref(), Some("src/lib.rs"));
    }

    #[test]
    fn an_ignored_file_and_a_file_outside_the_repository_can_be_written() {
        let dir = repo();
        let outside = TempDir::new().unwrap();
        for command in [
            "cat > ignored/notes.txt <<EOF\nx\nEOF".to_owned(),
            "cat > build.log <<EOF\nx\nEOF".to_owned(),
            format!(
                "cat > {} <<EOF\nx\nEOF",
                outside.path().join("scratch.sh").display()
            ),
            "cat > /dev/null <<EOF\nx\nEOF".to_owned(),
        ] {
            assert_eq!(target(&dir, &command), None, "{command}");
        }
    }

    #[test]
    fn a_path_that_only_the_shell_can_resolve_can_be_written() {
        let dir = repo();
        for command in [
            "cat > \"$OUT\" <<EOF\nx\nEOF",
            "cat > ~/notes.txt <<EOF\nx\nEOF",
            "cat > `mktemp` <<EOF\nx\nEOF",
        ] {
            assert_eq!(target(&dir, command), None, "{command}");
        }
    }

    #[test]
    fn the_refusal_names_the_path_and_the_file_tools() {
        let text = refusal(Path::new("/w/src/main.rs"), "search_replace or write");
        assert!(
            text.starts_with("Refusing to write /w/src/main.rs with a heredoc.")
                && text.contains("with search_replace or write."),
            "{text}"
        );
    }
}
