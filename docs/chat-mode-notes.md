# Chat-mode notes

- A chat session is a session that belongs to no project. It runs from the home directory, not from the launch directory. It is the same session as a Build session in every other way. The same agent and tools, the same agent profile, the same MCP servers.
- Chat mode is not a gateway to a backend chat product. It samples through the same provider stack as a Build session: the model catalog, `[model_providers.<id>]`, the hops, the effort fallback. So it works on every provider.
- `grok --chat` makes every session of the process a chat. `/chat` makes one. Both stamp `_meta["example.invalid/session"].kind = "chat"` on `session/new` (`SessionFlags::to_meta`, `wants_chat_session_kind`). Headless takes `--chat` too (`new_session_meta` in `headless.rs`).

## The home directory

- `--chat` moves the process to the home directory before anything reads the cwd (`PagerArgs::apply_cwd_from`, `chat_session_dir`). `--cwd` wins over it. No home directory is an error that names `--cwd`.
- A `/chat` session takes the home directory as its cwd in `dispatch_new_session_inner_with_id`, whatever the active session's cwd is. The next `/new` from that chat goes back to the launch directory (`app.cwd`), not to the chat's cwd.
- By cwd, sessions are stored. Every chat has the same cwd, so `--chat -c` and the `--chat` picker find the chats from any directory.

## Stored sessions

- A chat session is stored like any session. `Summary::session_kind` is `chat` (`CHAT_SESSION_KIND`, `Summary::is_chat`). The kind wins over `headless` at `session/new`, so the `--chat` list shows a chat that `-p` started.
- A load never reads the kind from the request. The stored session decides (`summary.is_chat()` in `attach_session`).
- The session list gives a stored chat session the kind `chat` and the source `local` (`stored_session_kind`). The pager keeps the source `conversation` for a backend conversation, which this build never lists.
- `merge` cuts the local list to a page. A kind filter that ran after it finds no chat behind a full page of Build rows, so `retain_listed_kinds` runs first.

## The process switch

- `--chat` sets `GROK_CHAT_MODE=1` (`configure_process_env`). `process_chat_mode_enabled` reads it. It has one effect in the shell: every session list is forced to the kind `chat`.
- The pager refuses to open a Build session under `--chat` (`chat_mode_refuses_local_build_load`, and `materialize_startup_for_cwd` for `--resume <id>`). `local_build_session_on_disk` is false for a stored chat session. That one opens.
- `--chat -c` continues the most recent chat session. A Build session of the same directory never answers it (`most_recent_session_id`).
- `--chat` runs the agent in the pager process. A leader serves every client and cannot list chat sessions only for one of them, so `--chat --leader` is an error.

## Tests

- `test_chat_mode_e2e` (`xai-grok-shell/tests/it`) runs the built binary with `--chat` against a mock provider in each dialect: Chat Completions, Messages and Responses. It starts a chat inside a project. It asserts that the session is stored for the home directory with the kind `chat`, and that its requests carry the agent's tools. It continues that chat from another directory. It asserts that `--chat` refuses to resume a Build session.
