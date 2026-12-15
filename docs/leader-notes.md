# Leader notes

- The TUI attaches to the shared leader by default (`resolve_leader_mode` in `xai-grok-pager/src/app/mod.rs`).
- The test sandbox sets `GROK_USE_LEADER=0` (`xai-grok-test-support/src/sandbox.rs`). A leader never exits by itself. The default leaves one process behind per sandbox. A leader test passes `--leader`.
- `grok agent` does not take that default (`agent_asks_for_leader` in `agent_runtime.rs`). An SDK or an editor owns that process and sets it up through `initialize`. The first client of a leader sets those values for every later client.
- A flag that sets up one process keeps the agent in that process (`leader_serves_these_flags`, `process_scoped_flags`). The leader never saw the flag. `--leader` forces the leader, and `connect_via_leader` then warns about each flag it drops.
- A sandboxed session uses the leader of its own sandbox, not the unconfined one. See "One leader for each sandbox" below.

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

## One leader for each sandbox

- Only the process they run in confines a session's tools. So a confined session can share a leader only with sessions that have the same profile on the same folder (`xai_grok_sandbox::leader_share`).
- The first client starts that leader as its own child (`confine_leader_like_this_process` in `leader/mod.rs`). The kernel gives the child the client's confinement. On Linux the leader installs the profile again on top. On macOS a profile cannot be installed twice, so the leader records the one it has (`SandboxManager::adopt_inherited`) after the kernel confirms it.
- Its socket, lock and log are in `$GROK_HOME/sandbox-leaders/<id>/`. The id names the profile, the folder and a custom profile's settings. It ends with its last client.
- A later client must prove it runs in the same sandbox. The proof is a key in `$GROK_HOME/leader-auth/`, which every profile denies. A process reads its key in `apply_sandbox`, before it is confined. The client sends it as `ClientMessage::Admit` before `Register` (`leader/admission.rs`).
- The client checks the leader too. `LeaderCapabilities::sandbox_share` must name the client's own sandbox (`leader_matches_this_confinement`).
- A session gets no shared leader when its sandbox cannot hide the key, and its agent then runs in its own process. `leader_share::usable` reads the key file after confinement to find out. That is the case on Linux with no bwrap.
- An unconfined leader refuses a client the kernel reports as confined (`xai_grok_sandbox::peer`), because that client's tools can leave their sandbox through it. The profile also masks the unconfined leader's socket where it exists at launch. The Linux test compares `NoNewPrivs`. It cannot tell when the leader itself has that flag.
- The sandbox leader uses the host worker of the client that started it (`ci_host::hand_to_leader`, `adopt_handed_fd`). Both hold one connection, so `exchange` takes a file lock for each request.
- macOS is not tested from a Linux session. The Linux path is.

## A panic ends one session

- A release build unwinds (`[profile.release] panic = "unwind"`). `main` calls `xai_spawn::panic_isolation::abort_on_unisolated_panic` first, so a panic on any thread that did not ask for isolation still ends the process with SIGABRT.
- A session thread asks for isolation (`spawn_session_on_thread`). So do the blocking threads of its runtime. tokio ends a panicked task alone. Do this so `run_actor_until_panic` stops the whole actor at the first panic on the thread.
- The supervisor finds the finished thread and reaps the session (`sweep_dead_sessions`). It sends `example.invalid/session/crashed` to the session's client first. The pager loads that one session again from disk (`crashed_session_reloads`, `start_session_reloads`).
- The turn that runs is lost. Other sessions keep their turns.
- A debug build installs no abort. A panic on another thread there unwinds as before.

## What a shared leader does not share

- An LSP server and the no-session MCP pool are per process, not per session.
- Stdio MCP servers are shared between sessions. [mcp-server-sharing-notes.md](mcp-server-sharing-notes.md) holds that.
