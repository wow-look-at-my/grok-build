# Monitor notes

The `monitor` tool takes an `argv` and conditions. It takes no shell script. The tool owns each poll, each parse and each wake, so a watch that cannot become true fails loud.

## Modes

| Mode | Process | Verdict |
|---|---|---|
| `wait_exit` | The argv, one time | The exit code, in the completion message |
| `line_stream` | The argv, one time, under `stdbuf -oL` when it exists | A regex on each line, in the pipeline |
| `json_poll` | A poller script that runs the argv on an interval | `done_when` / `fail_when` on the document |
| `command_poll` | The same poller script | Regexes and exit codes |

`MonitorInput::to_watch` (`monitor/types.rs`) checks the call. A field that the mode does not read is an error. Every expression and regex compiles there.

## The first check

`arm_watch` (`monitor/tool.rs`) proves the watch before it answers.

- A poll watch runs its command one time in the foreground (`first_poll`). A failed command, output that does not parse, a path to a missing key, or a false `assert_initial` is `ARM_REJECTED`. No background task starts.
- A condition that is already true returns `DONE` or `FAILED` in the tool result.
- A `wait_exit` or `line_stream` watch waits `startup_check_ms` on the started task. A task that ends in that time is the tool result. The wait marks the task as waited on, so no completion wake repeats it.

## Conditions

`monitor/expr.rs` is the condition language. A path to a missing key is an error that lists the keys that exist. `has()` is the way to test for a key. Both sides of `&&` and `||` are evaluated, and `any` / `all` / `count` / `map` visit every element. A incorrect key in one operand therefore fails on the first poll that has an element.

## The poller script

`watch::loop_command` writes the script. The model does not. Each poll prints one frame:

```
@@poll <seq> <exit code> <timed out 0|1> (=|b<base64 stdout>) e<base64 stderr>
```

`=` means the stdout is the same as on the poll before. Any other line from the script ends the watch with `WATCHER_ERROR`.

## The pipeline

`run_monitor_pipeline` reads the output file and calls `Watch::poll` or `Watch::line`.

- A verdict of a running task is a monitor event, and the pipeline then kills the task. That kill counts as a model-tool kill. It sends no completion wake.
- A task that ends by itself wakes through `TaskCompleted`. `format_monitor_completion` adds the verdict, which `watch::task_verdict` reads from the stored spec. A `wait_exit` watch gets `DONE` or `FAILED` from the exit code. A stream with no match gets `STREAM_ENDED_WITHOUT_MATCH`. A poller that died gets `WATCHER_ERROR`.
- Failed polls have a budget (`max_consecutive_errors`). Output that is not JSON ends a `json_poll` watch on the second such poll in a row.
- `STALE` and `EXPECT_TIMEOUT` wake one time and the watch continues.
- A poller that prints no frame for `interval_s + poll_timeout_s + 60` seconds is stopped.

## Files beside the output file

- `monitor-<call id>.spec.json` is the validated call. A pipeline that restarts after a reparent reads it, and so does the completion message.
- `monitor-<call id>.status.json` is rewritten on every poll: the poll count, the `extract` values, the last error, the verdict.
