# Background Tasks and Monitoring

Grok runs long-lived processes without blocking the conversation. This document covers background commands, the `/loop` command, the `monitor` tool, and the scheduler.

---

## Background Commands

Set `background: true` on the `run_terminal_command` tool to run a command in the background. It returns a task ID immediately. A completion message reaches the agent when the command finishes.

### How It Works

1. The agent calls `run_terminal_command` with `background: true`.
2. The command starts in the background.
3. The agent receives a `task_id` for later reference.
4. When the command completes, a notification appears in the conversation.

### Getting Output

Use `get_command_or_subagent_output` to read a background command or subagent. Pass `task_ids` as a list (one id is a one-element array. Maximum 20). The tool never waits: it returns the current output, status, and exit code at once.

To wait for a task, the agent ends its turn. The session goes idle, and a completion message wakes the agent when the task finishes. A still-running task is left alone: the agent does not kill it or tell it to stop.

### Killing Background Tasks

Use `kill_command_or_subagent(task_id)` to terminate a running background task or subagent. The tool sends SIGTERM, then SIGKILL, to shell processes, and sends Cancel and Shutdown to subagents. It reports success if the task was killed or had already exited.

### Common Use Cases

- **Dev servers**: Start a development server and continue coding
- **Test suites**: Run tests in the background while working on fixes
- **Build processes**: Start a build and check results later
- **Long compilations**: Start a compile and continue with other tasks

---

## Send a Running Task to the Background

In the interactive TUI, press `Ctrl+B` to send the running foreground command to the background. It is the only backgrounding shortcut, though sending a new message mid-command also backgrounds that command instead of killing it. Do this when:

- A command takes longer than expected.
- You want to ask the agent something else while a command runs.
- You realize a process is long-running after it has started.

The task keeps running, and you receive a notification when it completes.

---

## The /loop Command

`/loop` runs a prompt on a recurring interval. It is useful for polling tasks, periodic checks, and continuous monitoring.

### Syntax

```
/loop [interval] <prompt>
```

The interval format supports:

| Format | Example | Description        |
| ------ | ------- | ------------------ |
| `Ns`   | `60s`   | Every N seconds (minimum 60) |
| `Nm`   | `5m`    | Every N minutes    |
| `Nh`   | `2h`    | Every N hours      |
| `Nd`   | `1d`    | Every N days       |

### Examples

```
/loop 5m Check if the test suite passes and report any failures
/loop 2h Summarize new commits since the last check
/loop 60s Check if the dev server at localhost:3000 is responding
```

### Behavior

- The prompt fires immediately on creation, then repeats at the specified interval
- Each firing runs in a detached background subagent, not as a turn in your conversation. The fire cannot see the conversation, so the stored prompt must stand on its own; only its result comes back
- Recurring tasks auto-expire after 7 days
- Maximum 50 scheduled tasks can be active at once

---

## The monitor Tool

The `monitor` tool watches an external condition in the background and wakes the agent when the condition is met. The agent gives a command (`argv`) and conditions. The tool runs the command, repeats it, and decides. The agent writes no polling loop.

### Modes

| Mode | The command | The watch ends when |
|---|---|---|
| `wait_exit` | Blocks until the thing is done (`gh run watch`, `kubectl wait`, a build) | The command exits. Its progress output wakes nobody. |
| `json_poll` | Prints JSON, and is run again every `interval_s` | `done_when` or `fail_when` is true |
| `command_poll` | Prints text, and is run again every `interval_s` | `done_regex` or `fail_regex` matches, or the exit code is `done_exit_code` |
| `line_stream` | Runs for a long time and prints lines (`tail -F`) | A line matches `done_regex` or `fail_regex`. `event_regex` reports a line and continues. |

### The first check

The first check runs before the tool call returns, and the result shows what it saw. A command that fails, output that is not JSON, or a condition that names a key the document does not have is rejected. No watch runs, and the error lists the real keys. A condition that is already true is answered in the same call.

### What wakes the agent

- `DONE` and `FAILED`: a condition matched.
- `SCHEMA_ERROR`: a path in a condition stopped resolving. A missing key is never read as empty.
- `PARSE_ERROR` and `WATCHER_ERROR`: the polls kept failing. The message carries the exit code and stderr.
- `STALE` and `EXPECT_TIMEOUT`: the polls work and nothing moved. The watch continues.
- The end of `timeout_ms`, and the exit of a stream with no match.

Every armed watch has a status file, named in the tool result. The watch rewrites it on every poll: the poll count, the last values, the last error.

### Examples

```json
{
  "mode": "json_poll",
  "description": "PR 123 checks",
  "argv": ["gh", "pr", "view", "123", "--json", "statusCheckRollup"],
  "extract": {"checks": "map($.statusCheckRollup, c => [c.name, c.conclusion])"},
  "fail_when": "any($.statusCheckRollup, c => c.conclusion == 'FAILURE')",
  "done_when": "all($.statusCheckRollup, c => c.conclusion == 'SUCCESS')"
}
```

```json
{
  "mode": "line_stream",
  "description": "errors in app.log",
  "argv": ["tail", "-n", "0", "-F", "/var/log/app.log"],
  "event_regex": "ERROR",
  "persistent": true
}
```

### Persistent Monitors

Set `persistent: true` for monitors that should run for the lifetime of the session:

- PR monitoring
- Log tailing
- CI status watching

Stop persistent monitors with `kill_command_or_subagent(task_id)`.

### Volume Control

If the `event_regex` of a stream matches too many lines, Grok stops the watch automatically. When this happens, restart it with a tighter `event_regex`.

---

## The Scheduler

The scheduler provides a lower-level API for creating recurring tasks. `/loop` is a convenience wrapper around the scheduler.

### scheduler_create

Create a scheduled task:

| Parameter        | Description                                              |
| ---------------- | -------------------------------------------------------- |
| `interval`       | How often to run: `"5m"`, `"2h"`, `"1d"`, `"60s"`       |
| `prompt`         | The prompt text to execute on each fire                  |
| `fire_immediately`| Fire on creation in addition to the interval (default: `false`) |
| `recurring`      | Repeat (default: `true`) or fire once (`false`)          |
| `durable`        | Persist across sessions (default: `false`)               |

Every fire runs in a detached background subagent; there is no option to run one as a turn in the conversation.

### scheduler_list

List all active scheduled tasks with their IDs, prompts, intervals, and next fire times.

### scheduler_delete

Cancel a scheduled task by ID. Returns success if the task was found and removed.

---

## The Tasks Pane

In the interactive TUI, press `Ctrl+G` to toggle the tasks pane. This pane lists, in a single view:

- Running subagents and their progress
- Active background tasks and their status
- Monitor and `/loop` tasks, each with a live line-count badge
- The task ID for each entry

To toggle the prompt queue instead, press `Ctrl+;`.

---

## The Still-Running Status Line

Whenever background work is still running while the agent looks idle — between turns, or while a turn is blocked on a user-interruptible wait — a persistent status line appears above the prompt:

```
◎ 1 command · 2 monitors · 1 loop · 1 subagent still running
```

It counts running background commands, monitors, scheduled `/loop` tasks, and background subagents, and updates live as each finishes. Any of them can wake the agent for a new turn (commands and subagents on completion, monitors on events, loops on their timer), so the cue stays up until nothing is left. The running counts live only on this status line: completions land in the transcript as a single "Task completed" chip, and "Worked for" markers stay plain — the transcript never repeats or restates the running counts.

While a turn is blocked on a foreground command or subagent, the status line adds a hint that typing takes over immediately:

```
◎ 1 command still running · send a message to interrupt
```

The same hint appears as `◎ waiting · send a message to interrupt` when the agent is waiting on something with no live counter (a sleep, or work that already finished). Sending a message interrupts the wait and runs your message right away. The transcript keeps its usual shape throughout: one "Worked for" marker when the turn ends. When a completion wakes the agent and it replies, that reply gets its own "Worked for" marker; a wake the agent answers silently leaves no trace in the transcript — unless it fails, in which case a "Turn failed" line appears even for a silent wake, so a standing instruction never stops executing invisibly.

---

## Use Cases and Patterns

### Dev Server + Coding

Start a dev server in the background and continue coding:

```
Start the dev server with `npm run dev` in the background, then implement the login form.
```

The agent runs the dev server with `background: true` and continues writing code. When the server starts, you see a notification.

### Continuous Test Monitoring

```
/loop 5m Run the test suite and report any new failures since the last run
```

Every 5 minutes, the agent runs tests and reports only new failures.

### Log Monitoring

Use `monitor` to watch for specific events:

```
Monitor /var/log/app.log for ERROR and WARN entries.
```

The agent starts a `line_stream` watch on `tail -F` with `event_regex` set to `ERROR|WARN`. Each matching line appears as a notification in the conversation.

### CI Pipeline Watching

```
/loop 2m Check the status of the GitHub Actions run for this PR. Report when it completes.
```

---

## Best Practices

- **Use `background` for one-shot long commands** (builds, test suites, server starts)
- **Use `/loop` for periodic checks** (CI status, test runs, health checks)
- **Use `monitor` to wait for an external condition** (a build, a deploy, CI checks) and for real-time event streams (log tailing)
- **Use `scheduler_create` with `recurring: false`** for delayed one-shot tasks
- **Keep `event_regex` tight** — every matching line is a message
- **Do not use sleep loops** in normal commands to poll — end the turn instead, and the completion message wakes the agent
- **Set reasonable poll intervals** — 30s+ for remote APIs to avoid rate limits, shorter for local checks
