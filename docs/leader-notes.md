# Leader notes

- The TUI attaches to the shared leader by default (`resolve_leader_mode` in `xai-grok-pager/src/app/mod.rs`).
- The test sandbox sets `GROK_USE_LEADER=0` (`xai-grok-test-support/src/sandbox.rs`). A leader never exits by itself. The default leaves one process behind per sandbox. A leader test passes `--leader`.
- `grok agent` does not take that default (`agent_asks_for_leader` in `agent_runtime.rs`). An SDK or an editor owns that process and sets it up through `initialize`. The first client of a leader sets those values for every later client.
- A flag that sets up one process keeps the agent in that process (`leader_serves_these_flags`, `process_scoped_flags`). The leader never saw the flag. `--leader` forces the leader, and `connect_via_leader` then warns about each flag it drops.
- A sandboxed session runs its own agent. Only the process they run in confines its tools. The shared leader is not confined. The startup note about it shows only when a flag or the config asked for the leader.

## Versions

- A released binary reports a bare build number, not a semver. `compare_binary_versions` (`leader/mod.rs`) orders two build numbers, or semvers. A build number and a semver have no order, so a local build and a release leave each other alone.
- A newer client asks an older leader to retire (`ControlCommand::Retire`). The leader gives up the socket and the lock, keeps the sessions it runs, takes no new client, and exits when its last client leaves. The newer client then starts its own leader.
- A leader that does not advertise `retire` gets SIGTERM, which ends the turns it runs.
- `grok leader list` finds a leader by its socket and lock files. A retired leader has neither. The list does not show it.

## Each session runs in its client's environment

- The leader's own environment is the environment of the client that started it. A later client comes from another shell.
- A client sends its environment after it registers (`ClientMessage::Env`, `leader/client_env.rs`), when the leader advertises `client_env`. The values stay in the leader's memory. They enter no ACP message and no log line.
- `bind_session` gives a session the environment of the client that sent `session/new` or `session/load`, and the session's folder. A subagent inherits it. `xai_grok_tools::util::session_base_env` holds the bindings.
- The shell tool starts from it through `ShellEnvironmentPolicy::base_env`. A hook and a stdio MCP server start from it through `session_base_env::apply`. The MCP server starts in the session's folder.
- A model's `env_key` and `env_http_headers` read it through `xai_grok_sampler::env_source`. A session's thread installs its client's environment for its whole life. The main thread installs it around one synchronous call (`credentials_for_meta`, `credentials_for_session`), not across an `await`.
- A process that serves one client binds nothing, and all of this leaves its commands untouched.
- Not covered: an LSP server starts in the leader's environment. The no-session MCP pool and the plugin registry still use the leader's launch folder.

## What the leader says reaches the clients

- The leader's stderr is `~/.grok/leader.log`. `leader_notice` (`leader/server.rs`) sends a line to every client as `example.invalid/leader/notice`, and the pager shows it as a toast.
- The background sign-in run sends what its command prints. A configuration error at leader startup sends its text before the leader exits.

## What a shared leader does not share

- Each session starts its own MCP servers (`McpState` in `spawn_session_actor`). Sessions with the same server config run one server process each, inside a leader the same as in separate processes. Only a subagent reuses its parent's servers.
- A release build aborts on a panic. A panic in one session ends the leader and every turn it runs. Each client then starts a leader again and reloads its sessions.
