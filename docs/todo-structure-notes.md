# Structured-todo notes

`[ui].todo_structure`, default on, Settings › "Structured todos". The row turns both rules off. Dependencies are data of the todo list and stay.

## Dependencies

- `todo_write` takes `dependsOn` for an item: the ids of the items that must finish first. `TodoItem::depends_on` holds them. An omitted `dependsOn` keeps them, and an empty array clears them.
- A write is refused whole, as `InvalidArgument`, when an id is unknown. This holds when an item waits for itself, or when the dependencies make a cycle (`dependency_violation` in `grok_build/todo/mod.rs`). It is also refused when it leaves an item `in_progress` that still waits for unfinished work.
- `TodoItem::indent` is the count of levels of unfinished dependencies above the item. `TodoState::relayout` sets it after each change and puts each item that waits right after its deepest unfinished dependency. An item with no unfinished dependency keeps its place among the other such items.
- A finished item does not finish the items that wait for it. They lose one level, and an item at level 0 can start. That is the top level of the list.
- The echo of `todo_write` and the todo pane both indent by `indent`. The echo adds `(after: <ids>)`. The plan entry carries `example.invalid/dependsOn` and `example.invalid/indent` in its meta. The detail popup lists the ids under "Waits for".
- A verifier that sends an item back to open work also sets every in-progress item that waits for it back to pending (`demote_blocked_in_progress`).

## The in-progress rule

- A call that changes something fails while no item is `in_progress` (`fail_calls_without_item_in_progress` in `acp_session_impl/todo_structure.rs`). The check sits next to the required-answer check in `execute_tool_calls_with_chains`. A call that only reads still runs.
- `call_effect` decides by tool kind and names every kind. A new `ToolKind` does not compile until it has an answer. An MCP call changes something, because no server tells this client which of its tools only read. A subagent call changes something unless its type is `explore`.
- A shell command only reads when `permission::bash_script_is_read_only` says so. Every command of the script must be on the permission safe list or on the short list in `read_only_script.rs`. A redirect to a file, a `mkdir` or `touch`, and a script that does not parse into plain commands are not read-only.
- A `todo_write` in the same response counts. The list is read as that call leaves it (`project_todo_write`), so one response can start an item and edit a file.
- The failure text names the todo tool and prints the open list.

## The no-wait rule

- A top-level item that is still `pending` is idle (`TodoState::idle_startable`). While one exists, a call that runs past `WAIT_GRACE` moves to the background. A shorter call is not a wait and returns as usual.
- The move uses the paths a queued user message uses (`ForegroundHandoff` in `tool_calls.rs`). A shell command moves by its call id. An MCP call and a detachable built-in tool run on their own task. A foreground subagent is handed off. `wait_for_handoff` names the cause. The result carries the directive only for `IdleTodoItems`.
- The directive lists the idle items and both ways out. Give the item a `dependsOn`, or set it `in_progress` and start a background subagent for it.
- Ending the turn is how a model waits on background work. The turn-end stop gate sends the same directive when the turn ends with live background work, an item. That item is in progress and an idle item (`idle_items_stop_gate_feedback`). With no item in progress the model stops. That is the todo stop gate's case. The gate uses the stop-hook continuation budget, so a model that never answers still stops.

## Where the rules apply

- `todo_structure_applies` is the test. The rules need the setting, a session that is not a subagent, a toolset with a todo tool, and no plan mode. A subagent works under the item of the session that started it.
- A session with no local config (`effective_cfg` is `None` in `spawn.rs`) runs with the rules off, because no Settings row reaches it.
- `ReminderPolicy::todo_structure` carries the value. `ReloadSessionSettings` changes it in a running session, like the stop gates. `ReminderPolicy::default()` is off: a session built by hand in a test takes the rules only when the test turns them on.
- `GROK_TODO_STRUCTURE` set to `0` or `1` wins over the file (`resolve_todo_structure`). The test sandbox sets it to `0`, because a scripted model calls its tools with no todo list.
- The model learns the rules from one reminder at the start of a turn (`maybe_inject_todo_structure_rules`). The reminder is sent when the conversation does not hold it, so a compaction brings it back.
