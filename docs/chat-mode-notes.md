# Chat-mode notes

- A chat session is a local session that runs the chat agent, `AgentDefinition::chat()` (`grok-chat` in `xai-grok-agent/src/config.rs`). That agent has a full system prompt of its own and no tool. The request carries no tool list, so a model that takes no tool calls can answer it. This is what makes chat mode work on every provider.
- Chat mode is not a gateway to a backend chat product. It samples through the same provider stack as a Build session: the model catalog, `[model_providers.<id>]`, the hops, the effort fallback.
- `grok --chat` makes every session of the process a chat. `/chat` makes one. Both stamp `_meta["example.invalid/session"].kind = "chat"` on `session/new` (`SessionFlags::to_meta`, `wants_chat_session_kind`). Headless takes `--chat` too (`new_session_meta` in `headless.rs`).
- `SessionSpawnOptions::into_chat` removes every tool source a client can hand a session: the MCP servers and the client file, terminal and code-nav access. `spawn_and_register_session` then builds the chat agent whatever the request, the config or the model names.
- The builder refuses an agent with `inject_default_tools = false` and an empty tool list, because that is what a missing registry preset looks like. `AgentDefinition::is_tool_free` exempts the chat agent.

## Stored sessions

- A chat session is stored like any session. `Summary::session_kind` is `chat` (`CHAT_SESSION_KIND`). A headless or worktree stamp takes that one slot, so `Summary::is_chat` also reads the stored agent name.
- A load never reads the kind from the request. The stored session decides (`summary.is_chat()` in `attach_session`).
- The session list gives a stored chat session the kind `chat` and the source `local` (`stored_session_kind`). The pager keeps the source `conversation` for a backend conversation, which this build never lists.
- `merge` cuts the local list to a page. A kind filter that ran after it finds no chat behind a full page of Build rows, so `retain_listed_kinds` runs first.

## The process switch

- `--chat` sets `GROK_CHAT_MODE=1` (`configure_process_env`). `process_chat_mode_enabled` reads it. It has one effect in the shell: every session list is forced to the kind `chat`.
- The pager refuses to open a Build session under `--chat` (`chat_mode_refuses_local_build_load`). `local_build_session_on_disk` is false for a stored chat session. That one opens.
- `--chat` runs the agent in the pager process. A leader serves every client and cannot list chat sessions only for one of them, so `--chat --leader` is an error.

## Model switches

- A model switch asks for the model's own agent and rebuilds the harness on a mismatch. `resolve_required_agent_type` keeps the chat agent instead. A chat session stays a chat on every model.
- A model marked `use_concise` gets the compact Build prompt on a switch. A chat session keeps its own prompt.

## Slash commands

- A chat session advertises the builtin commands and no skill (`AcuSkillSource::None`). The chat agent has no tool to read a `SKILL.md` with. The tool gate hides every command that needs a tool.

## Tests

- `test_chat_mode_e2e` (`xai-grok-shell/tests/it`) runs the built binary with `--chat` against a mock provider in each dialect: Chat Completions, Messages and Responses. It asserts that no request carries a tool, that the session stays a chat when it is resumed without the flag. It also asserts that a Build session of the same setup does carry tools.
