# A `!` command starts when it arrives

- A `!` prompt that reaches a busy session starts at once (`starts_user_bash_early`, `launch_user_bash` in `acp_session_impl/tool_dispatch.rs`). Its queue row stays, and only holds the place of its result among the queued messages.
- The harvest delivers that row at a gap, in queue order with the text rows: the result when the command ended, else one notice. That notice is one that it still runs. A row no gap takes runs as its own turn, which awaits the same run and starts no second one.
- The record of a run lives in `SessionActor::user_bash_runs`. Dropping a record stops a command that still runs. A cancel of the row's own turn drops it, and so does a remove of the row. An edit of the row drops it and starts the new text.
- The pager sends a `!` command to a busy shell past a parked local row (`bash_immediate_send_eligible`). An empty Enter on a queued `!` row asks for that delivery (`wire_row_reaches_running_turn`). It no longer cancels the turn to run the row.
- The command runs on the session's `AsyncTerminalRunner`, not on the tool terminal backend. So it is no background task: the model cannot read, wait for or stop it.
