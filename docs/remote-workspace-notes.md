# Remote-workspace notes (proxy mode)

- The agent runs on one machine and its project tools run on another. `grok workspace serve` is the server. `grok --workspace <url>` is the client. The user page is `docs/user-guide/28-remote-workspace.md` in `xai-grok-pager`.
- It is self-hosted. The server process runs a hub (`xai-computer-hub-server`) and a workspace that dials that hub over loopback. No xAI host, account, leader or remote feature flag takes part, so `run_workspace_mgmt` handles `serve` before its gate.

```text
your machine                                  the other machine
grok TUI + agent  --- ws:// or wss:// --->  hub  <--- loopback ---  workspace
RemoteWorkspace                             xai-computer-hub-server  WorkspaceHandle
```

## The hub

- The hub speaks the existing computer-hub protocol, so the SDK on both sides is unchanged. It implements the methods that a workspace and a harness use.
- It has separate secrets for the harness and for the tool server. The server makes the second one at start. A client therefore cannot register as a workspace.
- The SDK sends `AuthCredential::Bearer` only to xAI hosts, because it is an xAI login. `remote::hub_credential` sends the secret as an `authorization` header instead.
- A tool event for a session with no harness waits in `Session::missed` and leaves after the next bind. The harness subscribes before it binds.

## The mirror

- The session's cwd is a local folder, `~/.grok/remote-workspaces/<host>-<hash>/tree`. It holds the project's context files and no source code. Discovery of instructions, skills, permissions, hooks and folder trust therefore needs no proxy code.
- `workspace.context_snapshot` fills it. The path depends on the URL alone, so `-c` finds the session again.
- The server names the paths in a snapshot. `safe_path` keeps each inside the tree and outside `.git`. The `.git` there is a stub with a branch and an origin. `is_plain_remote` refuses an origin form that makes git run a command.
- The model sees the remote path. It is the session's `display_cwd`. `RemoteWorkspace::to_remote` maps a mirror path in the arguments of a call.
- `check_session_cwd` refuses a mirror session outside proxy mode, and every other folder inside it. Both acts on the incorrect files.

## Routing

- `remote::route` picks the machine by `ToolKind`. The match names every kind, so a new kind does not compile until somebody picks a side.
- A file call stays local when it names a file of the agent under the grok home: a plan, a user skill, a saved result.
- `get_task_output` and `kill_task` try the local side first, because a task id can belong to a subagent.
- The remote half of a session binds at its first remote call, with the session's own tool config filtered to the remote kinds.
- A call that finds no route binds again and is sent one more time. A call that was cut off is not sent again, because it can have run.

## Events and rewind

- The server's `system_notify` forwards each tool event, and `pass_events` hands it to the session's own notification handle. So a finished background command wakes the agent through the usual bridge.
- `FileWritten` carries the content before the write. The local tracker keeps the rewind points. A write too large for a frame leaves the old content in a temporary file on the server. The client fetches and deletes it.
- `RemoteFs` is the session's file system. Rewind writes through it.

## Tests

- `xai-computer-hub-server` drives the hub with the real SDK.
- `remote::tests` in `xai-grok-workspace` runs a server and a client in one process.
- `remote_workspace_pty` runs both binaries: an edit, a background command that wakes the agent, a `!` command and `@` completion.
