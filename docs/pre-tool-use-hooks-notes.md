# PreToolUse hooks run in parallel

- `dispatch_pre_tool_use` starts every eligible handler at once and waits for all of them. It folds the results in config order. The deny reason, the winning rewrite and the context order therefore never depend on which handler finishes first. `UserPromptSubmit` keeps one handler at a time (`GateOrder::UntilBlock`).
- `prefetch_pre_tool_use` (`acp_session_impl/pre_tool_use_prefetch.rs`) runs the hooks of every call in a response together, before the first call is prepared. Preparation stays one call at a time, because a call can ask the user for permission.
- A gate takes its prefetched result only for the same tool name, input and permission mode. Otherwise it runs the hooks again. A changed permission mode makes the result of every waiting call stale. `pre_tool_use_result` then runs the hooks of all of them again together.
- `HookRunResult::Failed` carries a `HookRunSource`: the unexpanded command, the file, the entry and the matcher. The first line of its `error` is the reason, and the lines after it are the hook's own output. The pager draws them all in one row (`failed_hook_message`).
- A call whose gate input is not known yet is left to its gate, so no hook runs twice. Examples are an MCP call that reads its arguments from a file, and a call that does not parse. An ExitPlan call is left too, because its hooks can read the plan that the other calls write.
- The pager holds one hook phase. The whole prefetch announces itself as one batch with no tool name.
- Hooks that an SDK client registers run at the same time for one call. Across calls they still run one call at a time, because they read the input after a settings-file hook rewrote it.
