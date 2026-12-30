---
name: learn
description: >-
  Learn from the user's own grok sessions and tune the setup: add a skill for
  what the user keeps typing, fix stale skill lines, and retire skills, plugins
  or MCP servers that nobody uses. Use on "/learn", "learn from my sessions",
  "what skills do I never use". Not for saving notes or memories.
user-invocable: true
argument-hint: "[--mode step|auto|report] [--days N | --since-last | --limit N] [--per-trace] [--exclude-subagents] [--exclude-headless] [--cwd PATH] [--focus TEXT] [--resume]"
---

# learn

Read the sessions the user sat at. Find what the user repeats, corrects and never uses. Then change the setup so that the next session needs less typing.

Every deterministic step is a `grok learn` command. Run the commands in this file as they are written, with the quotes. Each one prints JSON on stdout. Do not write a script to replace one.

`${SKILL_DIR}` is the directory of this file. `GROK_BIN` is set in every shell of the terminal tool.

`<RUN>` is the `run_dir` that the collector prints. `<RUN_NAME>` is its last part. `<HOME>` is its `grok_home`. The skill directory holds `signals.md` (what to look for) and `report-format.md` (the shape of the results).

If the user wants to save a note or a memory, stop and use the memory tools. A run changes a stored memory fact only through a `memory` action of its report.

## Resume or set up

```bash
"${GROK_BIN}" learn status
```

A `pending` run is open until its `status` is `done`. The status says where it stopped:

- `report_ready` or `curating`: tell the user the date and the action count, and offer to continue at "Present".
- `collected`: offer to launch the workflow on that run.
- Any other status: offer to resume the workflow run, to read the newest file under `<RUN>/reduce`, or to start again.

`--resume` takes the first offer without a question.

Price a new run first. Add `--batch 1` for `--per-trace`:

```bash
"${GROK_BIN}" learn collect --estimate
```

Each scope has a `price` (sessions, agents, tokens, minutes) and the `flags` that select it. The token count is an estimate. It can be incorrect by half. When every scope has no sessions, say so and stop.

Then choose the mode and the scope:

- The user said to go ahead: use mode `auto` and the recommended scope. State the price. When the scope has `ask_first: true`, ask before you spend that much.
- The user named a depth ("quick", "everything", "since last time"): use that scope and mode `step`.
- Otherwise ask once with `ask_user_question`: the mode, and the scope with a price in each option.

The first run is always `step`, because the user never saw a report. When `last_completed_at` is null, it is the first run. When nobody can answer (a scheduled or headless run), use mode `report` with `--since-last`.

What each mode does:

```text
step    the user picks from each group of actions
auto    apply each reversible action, then ask about the rest
report  write the report and change nothing
```

## Collect

Use the flags of the scope. For example:

```bash
"${GROK_BIN}" learn collect --days 14
```

The other flags:

```text
--since-last            sessions after the last completed run
--limit N               the N most recent sessions
--batch N               sessions for each mapper; 1 for --per-trace
--exclude-headless      drop the headless sessions
--exclude-subagents     drop the subagent sessions
--cwd PATH              only sessions under PATH
--drop-pattern REGEX    drop the prompts that match
```

The collector keeps subagent sessions and headless sessions. Their `session_kind` says so, and an agent or a script wrote their prompts. It drops sessions in a temporary directory, and sessions of a person with no human prompt. It removes secrets from the prompts. It writes these files:

- `manifest.json`: the parameters, the counts, and `disuse_evidence`.
- `sessions/NNNN-<id>.json`: one record for each session.
- `surfaces.json`: the names and the paths of each skill, plugin, MCP server, hook and workflow.
- `usage.json`: the use count of each surface.
- `phrases.json`: the prompts that several sessions repeat.
- `memory.json`: the stored memory facts of each scope, with the id of each fact.
- `decisions.jsonl`: the earlier decisions, when there are some.

When the output has `enough_sessions: false`, do not launch the workflow. Offer a wider scope.

Before the launch, tell the user what the run costs and reads. Give the sessions seen, kept and dropped, and the price. Say that the prompts of those sessions go to the model.

## Run the workflow

Call the `workflow` tool with `source: {type: "name", name: "learn-traces"}`. Pass `args` as an object and not as a string:

```json
{"run_dir": "<RUN>", "count": 58, "skill_dir": "${SKILL_DIR}", "batch": 10, "today": "<YYYY-MM-DD>", "focus": "<text, or leave it out>"}
```

`count` is `sessions_kept`. When the workflow says that its budget is short, launch again with the `agent_budget` it names.

Record the launch:

```bash
"${GROK_BIN}" learn mark --run-dir "<RUN>" --status running --mode step --scope 14d
```

Then run the next command as a background command, and end the turn. Its end wakes you. `<WORKFLOW_DIR>` is the directory of the `script_path` that the workflow call returned:

```bash
"${GROK_BIN}" learn wait --run-dir "<RUN>" --workflow-state "<WORKFLOW_DIR>/state.json" --timeout-min 120
```

Its exit code says what happened:

- 0: the report exists. Continue at "Present".
- 2: the time ended. Check that the workflow still runs, and start the wait again.
- 4: no file changed for a long time. Stop the workflow run, and resume it once.
- 6: the workflow waits for the user. Tell the user the `detail`. When the cause is gone, resume the run with `source: {type: "resume", resume_from_run_id: "<run id>"}`. A new launch pays for everything again.
- 7: the workflow ended with no report. Tell the user the `detail`, and offer the `synthesis` file as an unverified result.

Never write `report.md` yourself. The verifiers did not check what you write.

## Present

Read `<RUN>/report.md`. Give the user the overview, the top rows of each table, the coverage line and the path of the report. Keep it under one screen.

In mode `report`, first mark the run `done` with the last command of this file, so that `--since-last` starts from here.

End the turn on that message. Ask nothing in the same turn: the user cannot agree to an action before the user reads it. A report with no action is a valid result.

## Curate and apply

`<RUN>/actions.json` is the work list. Mark the run when you open the first group:

```bash
"${GROK_BIN}" learn mark --run-dir "<RUN>" --status curating
```

These consent rules hold in every mode:

- Apply an action only when the user picked its id. In `auto` mode, also apply each reversible action that has `requires_confirmation: false`.
- An unclear answer is not consent. Ask again with exact options.
- An item that the user did not pick is `deferred`. Only a refusal is `rejected`. A later run offers a deferred item again.
- The answer to one group says nothing about the next group.

In `step` mode, ask one question for each group: new and changed skills, stale lines, retired surfaces, memory facts, then gaps. Split a long group into several questions. Show the evidence in each option. A `group` action is one question: all, pick some, or none.

When `disuse_evidence.sufficient` is false, retire nothing. Say that the window is too narrow to show disuse.

How to apply each action:

- `create`: write `edit.replacement` to `path`.
- `edit`: copy the original file to `<HOME>/learn/trash/<RUN_NAME>/originals/<target>.md` first. Each target has its own name, so no copy replaces another. Then use `search_replace` with `edit.anchor`. When the anchor is absent, read the file again. Never write the whole file.
- `propose`: the target is protected, so do not edit it. For a plugin or a bundled skill, write the complete changed skill to the user skills directory under the same name. For a file that git tracks, write a patch to `<RUN>/patches/`, and tell the user that it needs a pull request.
- `enable` or `disable`: change only the plugin lists in the `config_file` that `surfaces.json` names. In `config.json` they are `extensions.plugins.enabled` and `extensions.plugins.disabled`.
- `delete` of a skill, a workflow or a hook: use the command below. When `referenced_by` has names, ask first.
- `delete` of an MCP server: write its config entry to `<HOME>/learn/trash/<RUN_NAME>/mcp-<name>.json`, run `learn restrict` on that file, then remove the entry. In `config.json` it is `mcp.servers.<name>`. Never print the entry.

```bash
"${GROK_BIN}" learn trash --run-dir "<RUN>" "<HOME>/skills/<name>"
```

```bash
"${GROK_BIN}" learn restrict "<HOME>/learn/trash/<RUN_NAME>/mcp-<name>.json"
```

A `memory` action changes one stored fact, and only a `grok memory fact` command applies it. Never edit a memory file. Take the values from the `memory` field of the action. `create` is the first command, `edit` the second, `delete` the third:

```bash
"${GROK_BIN}" memory fact add --scope "<scope>" --topic "<topic>" --section "<section>" --text "<text>" --source "learn:<RUN_NAME>" --json
```

```bash
"${GROK_BIN}" memory fact replace --scope "<scope>" --id <fact_id> --text "<text>" --source "learn:<RUN_NAME>" --json
```

```bash
"${GROK_BIN}" memory fact retire --scope "<scope>" --id <fact_id> --reason "<reason>" --source "learn:<RUN_NAME>" --json
```

Each command prints JSON with the id of the fact. Record the ids as the `--undo` of the decision, with `rendered_path` as its `--path`. To undo an add, retire `fact_id`. To undo a replace, retire `fact_id` and then restore `superseded_id`. To undo a retire, restore `fact_id`:

```bash
"${GROK_BIN}" memory fact restore --scope "<scope>" --id <fact_id> --source "learn:<RUN_NAME>" --json
```

When a command prints `"ok": false`, the fact is unchanged. Record the action as `deferred` with the error.

Read each changed file again to confirm the change. Record every decision, also the deferred ones:

```bash
"${GROK_BIN}" learn decide --run-dir "<RUN>" --id A3 --kind skill --action delete --target "<name>" --path "<path>" --decision applied --undo "<TRASH_PATH>"
```

When the last group closes, or the user stops, mark the run. `--since-last` counts from this time:

```bash
"${GROK_BIN}" learn mark --run-dir "<RUN>" --status done
```

Finish with what changed, what the user rejected or deferred, how to undo it, and the path of the report.

## Rules

- Retire, edit and move nothing before the user has the report.
- No use is evidence and not proof. Ask before you remove the only copy of a job, a skill that another skill names, or a skill in `slash_mru`.
- One repeated phrase is one action. Add it to the skill that owns the job, when there is one.
- Never print a secret. An inventory is names and paths.
