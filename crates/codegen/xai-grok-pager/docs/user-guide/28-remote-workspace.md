# Remote Workspace (Proxy Mode)

Run grok on your machine and let its tools work on another. The TUI, the model calls, your login and your sessions stay here. Files, commands, search and Git are on the other machine.

You host both ends. No account, server or relay of anybody else takes part.

## Start it

On the machine that has the project:

```bash
cd ~/my-project
grok workspace serve
```

It prints a secret and the command to use. It listens on `127.0.0.1:2420`, so only that machine can connect. The safest way in is an SSH tunnel:

```bash
ssh -N -L 2420:127.0.0.1:2420 my-server
```

Then, on your machine:

```bash
GROK_WORKSPACE_SECRET=<secret> grok --workspace ws://127.0.0.1:2420
```

### Without a tunnel

```bash
grok workspace serve --bind 0.0.0.0:2420
```

`ws://` is not encrypted: whoever can read the traffic can read the secret. Outside a private network, put a TLS proxy in front and connect to `wss://`.

### Options of `grok workspace serve`

| Option | Meaning |
|--------|---------|
| `--bind <address>` | The address to listen on. Default `127.0.0.1:2420`. |
| `--cwd <dir>` | The folder to serve. Default: the current one. |
| `--secret <secret>` | The secret to accept, also `GROK_WORKSPACE_SECRET`. Without it, each start makes a new one. |

**The secret gives a shell.** Whoever has it can run commands as the user that runs `grok workspace serve`. To limit what they reach, start the server in a sandbox: `grok --sandbox <profile> workspace serve`. See [Sandbox Mode](18-sandbox.md).

## What runs where

| On your machine | On the other machine |
|-----------------|----------------------|
| The TUI, the model calls and your login | Reading, editing and searching files |
| Permission prompts | Commands, `!` commands, background commands and monitors |
| Todos, plans, memory, subagents, workflows | Git, language servers and code navigation |
| MCP servers, web search and web fetch | |
| Hooks | |

Permission prompts appear here, before a call is sent.

grok keeps a copy of the project's instructions in `~/.grok/remote-workspaces/`: `AGENTS.md` and its imports, rules, skills, hooks, agents, `.mcp.json` and settings. It holds no source code. grok updates it at the start of a session and after tool calls.

Hooks and MCP servers that the project defines start on your machine. That Hooks is in that folder. grok asks you to trust the project first, as it does for a local one.

## When the connection drops

grok reconnects by itself. A call that runs is cancelled. The agent is told so. A background command keeps running, and its result arrives after the reconnect. The server ends the commands of a session that nobody connects to for a day. Stopping the server ends them all.

## Limits

- A flag that names a folder of your machine, such as `--cwd`, is an error with `--workspace`.
- Serve the folder that you want to work in.
- A subagent cannot use worktree isolation.
- A session of a remote workspace opens only with `--workspace` and the same URL.
- The status bar shows no line counts.
- Links to files open paths of your machine, so they do not open remote files.
