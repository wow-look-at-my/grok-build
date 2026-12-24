# Split-and-tee (experimental)

The toggle is `[ui].split_and_tee_commands`, default off, row "Split and tee commands (experimental)" in the settings modal. A session reads it when it starts (`spawn.rs`), and only for a terminal on this machine. The stage files sit next to the session's own logs, and an ACP client terminal cannot write them there.

It does things: it splits a `;`/`&&` chain into one tool call per command. It keeps every stage of a pipe. It turns a trailing `| tail` into a view over the kept output.

## 1. A joined bash call becomes one tool call per command

`cd crates && cargo build && cargo test; ls` from the model runs as `run_terminal_cmd` calls:

| id | command | runs when |
| --- | --- | --- |
| `<id>` | `cd crates && cargo build` | always |
| `<id>_split2` | `cd crates; cargo test` | after the first succeeded |
| `<id>_split3` | `cd crates; ls` | after the second finished |

- The rewrite happens in `turn.rs` before the assistant item is recorded (`split_joined_bash_calls`, `acp_session_impl/command_split.rs`). History and the pager both see the split calls, and each call gets its own result.
- The first call keeps the model's id. As a result, it takes over the row the pager drew while the model streamed the call. Provider fields (`vendor`) stay on that first call only.
- Calls from one response normally run concurrently. `execute_tool_calls_with_chains` runs every later member of a chain in its own batch, after the member before it finished. Calls that are not in a chain keep the old behaviour.
- `&&` skips the rest of the and-list when a member fails, and `;` does not. A member that moved to the background stops the rest of its chain, because a later command will run beside it and not after it. A skipped member gets its own row and a "Not run: ..." result (`chain_step`, `skip_chain_call`).
- Only the grok_build bash tool is split (`ToolKind::Execute` + `ToolNamespace::GrokBuild`), and only when `is_background` is false. The argument names come from the template renderer, so renamed parameters still work.
- Each call runs in a new shell, and the terminal keeps no shell state between calls. The split keeps each state setter in front of the later commands of its chain. The effect ends with the chain, as it does for the unsplit command.
- A setter that a later call cannot repeat stops the split. That is a setter with a command substitution, which runs again. It is also a setter joined with `&&` to the command before it, because a later call cannot know whether it ran.
- A plain `echo` or `printf` is a label for the output that follows it. It stays in the call of the next command, so no call holds a lone `echo '--- errors ---'` (`Segment::is_label`). A later call does not repeat it. A label with an expansion or a redirect is a command. So is a label that runs under a different condition than the next command: in `make && echo built; ls`, `ls` runs when `make` fails.
- `cd dir || exit 1` is a `cd` (`cd_guard_len`). A later call repeats the whole guard. It also stops when the directory is gone. Every other `||` refuses the split.
- The result of the second call of a chain ends with a note that the harness made the split (`with_split_note`). Without it a model reads the extra calls as its own error and runs the command again.
- `split_command_list` (`bash/command_plan.rs`) refuses any other list that needs one shell. That covers an unexported assignment, `$?`/`$!` after the first command, and a stateful builtin. It also covers `||`, `&`, a heredoc, a subshell, a group and every compound command. A refused command runs unchanged.
- The PreToolUse hooks of every call in a response run at the same time, before the first call is prepared (`prefetch_pre_tool_use`). That includes every chain member. Each call's gate then takes its own result. A member that is skipped has still had its hooks run.

## 2. Every stage of a pipe keeps its output

A foreground command that is exactly one pipeline runs rewritten (`plan_pipeline_capture`). Setters may stand in front of the pipeline: `cd x && a | b` keeps `cd x &&` and runs the rewritten pipeline in a `{ }` group behind it.

```
cargo test 2>&1 | grep FAIL | sort
→ cargo test 2>&1 | tee -- '<log>.stage1.log' | grep FAIL | tee -- '<log>.stage2.log' | sort
  __grok_rc=$? __grok_ps=("${PIPESTATUS[@]}" "${pipestatus[@]}"); printf ... > '<log>.stages'; ( exit "$__grok_rc" )
```

- Labels may stand in front of the pipeline too. They print into the same output as the last stage. A trailing `tail` then stays in the pipe, because a view over that output counts the label as a line.
- `<log>` is the call's own output file, `<session>/terminal/<call id>.log`. The last stage's output is that file, as before.
- `<log>.stages` holds one exit code per process. Its tee follows every stage but the last, so the stage codes sit at even indices (`stage_exit_codes`).
- `|&` keeps stderr in the stage file. The terminal gets the model's own command as `display_command`, so the task snapshot and get_task_output show what the model wrote.
- Tee stops on SIGPIPE like any stage. So `cmd | head -5` still stops `cmd` early. The stage file holds what `cmd` wrote before that. Head is left in the pipe on purpose: taking it out will turn `yes | head` into a command that never ends.

## 3. A trailing `| tail` is a view

A last stage that is a bare `tail` over the pipe is taken out of the pipe. The command runs without it. The whole output is kept, and the result shows those lines of it. Tail reads all of its input anyway. As a result, the command costs the same. The exit code is then the real command's, not tail's.

The result footer names the view and reports the real command's exit code.

## 4. A search or a file print becomes a native tool call

A bash call that is one search runs as a `code_nav` call over the code index, with no shell (`native_search` in `bash/command_plan/search_rewrite.rs`). The call keeps its id. The result starts with a line that names the command and tells the model to call `code_nav` itself the next time.

| the model wrote | what runs |
| --- | --- |
| `rg -n 'fn main' src \| head -5` | `search`, query `fn main`, scope `src`, limit 5 |
| `grep -rn needle --include='*.rs' .` | `search`, query `needle`, glob `*.rs` |
| `find crates -name Cargo.toml` | `files`, query `Cargo.toml`, scope `crates` |
| `fd -e proto` | `files`, query `*.proto` |
| `cd crates && rg needle` | `search`, query `needle`, scope `crates` |

A command that only prints lines of one file runs as a `read_file` call (`native_read`), with that tool's line numbers and limits.

| the model wrote | what runs |
| --- | --- |
| `cat src/lib.rs` | `read_file` of `src/lib.rs` |
| `sed -n '590,820p' a/mod.rs` | `read_file`, offset 590, limit 231 |
| `head -n 50 a.rs` | `read_file`, limit 50 |

- `convert_native_calls` makes both conversions. A session whose search or read tool is not the grok_build one keeps the command in the shell.
- Only `cd DIR` and a label may stand in front, and only a `head` stage may follow a search. A read takes no pipe.
- Every word must be plain text. A word the shell expands (`$VAR`, a glob, `~`, a redirect other than `2>/dev/null`) leaves the command in the shell.
- A flag the rewrite does not know leaves the command in the shell. So does a flag that changes which files are read, such as `--hidden`.
- Plain `grep` reads `+ ? | ( ) { }` as text. The index reads them as operators. A plain `grep` pattern with one of them stays in the shell.
- A member of a chain whose exit status the next member waits for stays in the shell. `rg x && echo found` asks the shell whether `rg` matched.
- The index leaves out ignored and hidden files, as `rg` does. `grep -r` and `find` do not. The converted call can list fewer files. The first result line says so.

## Reading it back

The result footer (`bash/capture_report.rs`) lists every stage with its exit code and size, and names the exact call:

```
[every stage of this pipe was kept]
  stage 1 `cargo test 2>&1`: exit 101, 4213 lines, 312.4 KB
  stage 2 `grep FAIL`: exit 1, 0 lines, 0 B
  stage 3 `sort`: exit 0, the output above
Read it with get_task_output("task_ids": ["<id>"], "stage": 1, "tail": 100). ...
```

They read the whole log on disk, not the preview. Its tool call id reads a finished foreground call, through `<session>/terminal/<id>.log`, even though the terminal no longer tracks it. An id that is not a plain file name is refused.
