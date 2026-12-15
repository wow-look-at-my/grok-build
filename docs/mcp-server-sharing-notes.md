# MCP server sharing notes

- Sessions in one agent process share a process of the stdio MCP server (`xai-grok-mcp/src/stdio_pool.rs`). That covers the tabs of one TUI and every session of a shared leader. A subagent already used its parent's clients (`SharedMcpPool`), and still does.
- Each session holds its own `McpClient`, a view over the shared connection (`McpClient::pooled_view`). The name, the timeouts, the event sender and the liveness watcher are the session's own. The state, the request tracker and the client id are shared. So `start_mcp_server` still returns an owned client, and no caller changed.
- The process and the rmcp loop belong to the pool's runtime, which has its own thread for the life of the process. A session's runtime ends with the session and takes the server with it. A pooled client's `ensure_initialized` runs the handshake there.
- The process is enrolled in `global_process_scope`, not in a session's scope. Each view holds a `Lease`. The process is stopped when its last lease ends. The connection is retired: the next session starts a new process.
- A lease ends when its view is dropped, or when its session's process scope closes (`reap_shared_stdio_servers`, called after each `scope.kill_all()` of a session). A client `Arc` can outlive its session. The drop alone is not enough.
- A handshake that no session waits for any more is stopped. A stdio client whose handshake stopped is `ClientState::Empty`. The next session starts a new process.
- sessions share when `Launch::key` is equal. The key holds the name, the command, the arguments, the config's `env`, the session's folder and its base environment. Variables that only name a terminal are left out (`TERMINAL_IDENTITY_VARS`). A variable that is not on that list keeps sessions apart. That is the safe direction.
- The key holds environment values. It stays in the process and is never logged.
- A pooled process gets no `GROK_SESSION_ID`.
- Events from the server reach every view through `forward_events`. A restart is each session's own, as before. The first session to ask starts the new process, and the others take it from the pool.
- A server's input request goes to the session whose call raised it (`RequestTracker::begin_request_for`). A request that no single call owns is declined.
- The shell reads it by server name (`resolve_overrides`), like the timeouts. `GROK_MCP_SHARE=0` turns the pool off.
- Only a session of the agent asks for sharing (`McpSpawnCtx::sharing_stdio_servers`). The workspace daemon, `mcp doctor` and the no-session pool start their own processes.
