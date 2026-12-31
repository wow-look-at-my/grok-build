# Settings apply at runtime

No row of the Settings sheet needs a restart or a new session. `SettingMeta` has no restart flag, and `no_setting_description_asks_for_a_restart` (`settings/registry.rs`) fails on a row that tells the user to restart.

The sheet lists `display_refresh_auto_cadence` and `contextual_hints.image_input` only where the probe the row acts through works (`RowGates` in `views/settings_modal/state.rs`). The cadence row needs the cached startup probe to read a rate (`outcome=ok`), on every OS. The gate never probes and never waits on a probe. The cadence row is also hidden when `GROK_MIN_DRAW_MS` and `GROK_SCROLL_CADENCE_MS` are both present, because they pin both paint clocks (`auto_cadence_has_a_clock` in `app/display_refresh_startup.rs`). With one of them present, the row still sets the other clock. The image row is listed on macOS, and on Linux once the clipboard watch connected and found wlr-data-control or XFixes (`clipboard_watch::Capability`).

The app starts the watch at startup. With the row off the watch runs only that check, and the row off stops a running watch.

A session over SSH lists neither row. A stored value still loads while its row is hidden.

Keys read only at process or session start, keys that load with no effect. List, map, connection, definition and policy keys are excluded from the sheet.

## Where a row sits

- `settings/layout.rs` alone sets the section, the order and the sub-sheet of each row. A row with no place there panics when the registry is built, so any registry test catches it.
- Select the section by the question the user has, not by the config file. The rows people change most come first. A knob that tunes another row goes in a sub-sheet right after that row.
- The tests in that file limit how long a section gets, refuse a sub-sheet with one row. It refuse the same label on different rows.

## Where a change is applied

| The value lives in | What applies a change |
| --- | --- |
| The pager (`AppView`, a render cache) | The setter in `app/dispatch/settings/setters.rs` writes it. |
| A running session's policy | The config watcher sends `ConfigUpdate::SessionSettingsChanged`, and `ReloadSessionSettings` changes the live agent. |
| A tool parameter of the built agent | The same reload stores the value in the rebuild spec and rebuilds the agent when no turn runs. |
| The hunk tracker of a session | The pager sends `example.invalid/hunk-tracker/set-mode`. |

## The tests that hold every row to this

- `config/settings_runtime.rs` in the shell names, for each value row, how a running agent takes a change. The pager applies the row. The config watcher sends an update, a reader loads the key at each use, or the pager sends a request.
- `a_change_on_disk_of_each_agent_row_reaches_the_running_agent` writes each agent row's key to `config.json`. A watched key must make `global_config_updates` send its update. A key read at use must change what its reader answers on the next call.
- `every_settings_row_commits_through_the_sheet_and_applies_in_the_running_app` (`app/dispatch/tests/settings_runtime.rs` in the pager) commits every row with the keys of the open sheet in one running app. The app must read the new value. The commit must write or send it.
- A new row with no entry in the table fails `every_value_row_has_an_agent_runtime_entry_and_no_entry_is_stale`. A new `SettingKind` does not compile until the walk can commit it.

## The session reload

- `session_setting_inputs` (`config/reloader.rs`) lists the keys from `SESSION_SETTING_PATHS`: the session policy keys and the internal path of every config-file row in `CONFIG_ROWS` (`config/settings_runtime.rs`). A change to one sends `ConfigUpdate::SessionSettingsChanged`.
- `handle_reload_session_settings` (`extensions/session_admin.rs`) resolves the values from the config on disk and re-resolves the agent's runtime fields (`Config::re_resolve_runtime_fields`). It also writes the `[features]` rows into the agent's own config, because a new session and a new subagent read them from there. The reloaded settings carry the config-derived values baked into the built agent (`AgentBuildSettings`). The values the session actor holds directly (`SessionRuntimeSettings`), and the bash and ask-question tool parameters.
- `SessionActor::handle_reload_session_settings` (`acp_session_impl/settings_reload.rs`) takes them. The stop gates, split mode and the approval gate change at once. Session runtime values reach the actor's accessors at once. A changed `AgentBuildSettings`, bash parameter, ask-question parameter or subagent inheritance value refreshes the rebuild spec and sets `settings_rebuild_pending`. A reload that changes no value baked into the built agent does not rebuild it.
- `apply_pending_settings_rebuild` rebuilds the agent with its current definition. A running turn keeps its agent. The run loop calls it again at turn end, next to `apply_pending_mode_agent`.
- A session that started with no `[ui]` config (no local terminal) keeps its start values for the `[ui]` keys (`reads_ui_config`).

## Subagents

- A running subagent session is not in the session registry. `session::live_children` holds its command channel, and `send_reload_to_residents` sends each reload there too.
- A subagent takes the policy changes and the rebuild, like its parent. A verbatim fork (`fork_context`) rebuilds its tools and keeps the system prompt of its parent (`preserve_inherited_system`).

## Model slots

- `ReloadModels` marks every harness slot stale, so a session resolves a slot again at its next use.
- The `web_search` model is part of the built agent. The `image_description` model is a field of the session. The session title sampler belongs to the persistence actor (`PersistenceMsg::TitleSampler`). `ReloadAuxModels` sends all of them to each resident session and each running subagent session after a model reload. The command carries one web search sampler, and each session checks it against its own endpoint (`web_search_for_this_endpoint`).
- The auto-mode classifier worker resolves its model, effort and timeout at each classification (`permission_classifier_route`). The prompt type is read when the worker is wired.
- `handle_reload_models` runs `resolve_subagents` again. The next spawn reads the new `[subagents]` models.

## The embedding model

- `ConfigUpdate::Memory` calls `ModelsManager::set_configured_embedding`. Recall reads the choice at each call (`SessionRecall::embedding_route`), for a provider's model and for a model at the endpoint of the memory config.
- The memory backend of the older memory mode reads the model from `ReloadedEmbeddingModel` at each provider build. The stored vectors are not embedded again. The `base_url`, the key and the dimensions of `[memory.embedding]` are read when a session starts.

## The hunk tracker

- A client that names a mode gets an actor in every session, in any mode. With `off` the actor starts paused: `HunkTrackerHandle::set_tracking(None)` makes the handle send nothing, the same as `noop()`.
- `set-mode` calls `set_tracking` on every resident session and records the mode for later sessions (`set_hunk_mode_override`). A mode that pauses the tracker drops the tracked state.

## The default permission mode

- The `permission_mode` row is the mode that a new session starts in. `AppView::new_session_permission_mode` reads it from `default_yolo` and `default_permission_mode`. The row does not show the mode of the session in focus.
- A commit calls `set_default_permission_mode` (`app/dispatch/modes.rs`). It stores `ui.permission_mode` and changes no open session. An agent that has no session yet takes the new mode, because its session starts later.
- `note_persisted_default` copies each `Effect::PersistPermissionMode` onto the default.
- `session_flags_for_effects` sends the default with each `session/new`, as `_meta.yoloMode` and `_meta.autoMode`. The next session takes a changed default with no restart.

## Pager rows that resolve again

- Show tips: `apply_show_tips` resolves the tip list with the new value in place of the user key.
- Match display refresh rate: `display_refresh_startup::resolve_live` gives new `MotionClocks`. The event loop reads `app.motion_clocks` on every draw.
- Max thoughts width: the body of a thinking block wraps at `appearance::cache::max_thoughts_width`.
- Mermaid and max thoughts width invalidate the heights of every scrollback, because a drawn message keeps its rows.
