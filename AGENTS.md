# AGENTS.md

Guidelines for autonomous coding agents working in this repository.

## Push-first workflow (most important)

CI is the source of truth and builds every pushed branch. A branch that is only built locally is not production-real, and holding work back while you verify serially wastes time. This applies when a parallel CI build can runs.

**PUSH FIRST, VERIFY AFTER.**

- As soon as a feature branch compiles (`cargo check` on the touched crate passes), commit it and push it so GitHub Actions gets a head start on the build.
- Do not let real-time verification of every edge case block the push. Push a compiling, self-consistent branch promptly, then continue verifying (unit tests, integration tests, evidence capture) while CI runs.
- Follow up on CI results and fix any failures reported for the pushed branch in follow-up commits rather than deferring the push.
- A feature branch must be created from freshly-pulled `master` and pushed with an explicit upstream: `git push --set-upstream origin <branch>` (or rely on `push.autoSetupRemote`).

## Branch hygiene

- Always branch off `master`, not off another WIP branch.
- Commit messages: concise, imperative mood, describing the change.
- Keep the working tree clean before switching context. Use `git stash` / `git stash pop` for temporary changes and restore them promptly.

## Build prerequisites

- A Linux build needs `mold` (`.cargo/config.toml` links with `-fuse-ld=mold`) and `protoc` (`xai-grok-tools-api`'s build script). Install both before the first `cargo check`: `apt-get install -y mold protobuf-compiler`.
- `bin/protoc` is a dotslash file. Without `dotslash` on `PATH`, the build script falls back to the `protoc` on `PATH`, and fails when there is none.

## Verification

[docs/verification.md](docs/verification.md) holds this section.

## Config files are JSON

[docs/json-config-notes.md](docs/json-config-notes.md) holds this section: the format boundary, the section layout table, the schema, and the TOML migration.

## `--sandbox` jail notes

[docs/sandbox-jail-notes.md](docs/sandbox-jail-notes.md) holds this section.

## The darwin binary is compiled on Linux and linked on macOS

[docs/the-darwin-binary-is-compiled-on-linux-and-linked-on-macos.md](docs/the-darwin-binary-is-compiled-on-linux-and-linked-on-macos.md) holds this section.

## Release-number stamping and the shape of ci.yml

[docs/release-number-stamping-and-the-shape-of-ci-yml.md](docs/release-number-stamping-and-the-shape-of-ci-yml.md) holds this section.

## CI-status feature notes

[docs/ci-status-feature-notes.md](docs/ci-status-feature-notes.md) holds this section.

## Branch-stats notes

[docs/branch-stats-notes.md](docs/branch-stats-notes.md) holds this section.

## Status-bar notes

[docs/status-bar-notes.md](docs/status-bar-notes.md) holds this section: the order of the top-right items. This also covers the merged todo and goal chip, the context percent, and the dashboard button.

## Git status reuse in `git_gate`

- `git_gate` joins same status and diff walks and keeps the result for `SNAPSHOT_TTL`.
- Each snapshot records the root's `xai_fsnotify::ChangeCounter` count from before its walk. While the count is unchanged, the snapshot serves requests up to `WATCHED_SNAPSHOT_MAX_AGE`. The first walk of a root waits for its watcher to start, so a poll right after it reuses that walk. `with_config` turns the reuse off, so the older gate tests keep their TTL semantics.

## CI pipeline notes: the `gh` host worker, the `ci` tool, and the CI stop gate

[docs/ci-pipeline-notes-the-gh-host-worker-the-ci-tool-and-the-ci-stop-gate.md](docs/ci-pipeline-notes-the-gh-host-worker-the-ci-tool-and-the-ci-stop-gate.md) holds this section.

## A blocking wait is a gap, in Queue mode too

[docs/a-blocking-wait-is-a-gap-in-queue-mode-too.md](docs/a-blocking-wait-is-a-gap-in-queue-mode-too.md) holds this section.

## Background waits and the goal check

[docs/background-waits-and-the-goal-check.md](docs/background-waits-and-the-goal-check.md) holds this section: no tool waits on a background task. The goal checker holds while background work runs.

## `/context` shows provider counts only

- The bar and legend are the last request's usage JSON: cache read, cache write, uncached input, output (`ProviderUsage` in `xai_chat_state::context_ledger`). No bytes/4 estimate is drawn. Before any request reports usage, the bar is empty and says so.
- Each main-loop response records a `ContextSample` before its assistant item is pushed (`record_prompt_measurement`). The modal lists one row per request. A row expands into the items it added, with their real byte size. A replace (compaction) or restore clears the samples. A rewind keeps only the ones before it.
- `o` or the footer button opens `chat_history.jsonl`. When no opener runs, it copies the path.

## Compaction report

- Every successful compaction writes `{session_dir}/compaction_reports/<checkpoint id>.md` (`helpers/compaction_report.rs`). It lists every item of the compacted history with its kind, bytes/4 estimate and a preview. It also holds the largest items, the full summary text, and the reseed arithmetic.
- "Tokens after" is a projection, not a measurement. `replace_conversation` scales the new history's estimate by `tokens_before ÷ estimate_at_last_response` and caps it at `tokens_before`. The report prints each factor. As a result, an inflated scale reads apart from a history that really stayed large.
- `AutoCompactCompleted` carries a one-line `breakdown` and the `report_path`. The pager draws both under "Context compacted".

## Compaction-failure reporting and mid-turn `/compact`

[docs/compaction-failure-reporting-and-mid-turn-compact.md](docs/compaction-failure-reporting-and-mid-turn-compact.md) holds this section.

## Harness model-slot notes

[docs/harness-model-slot-notes.md](docs/harness-model-slot-notes.md) holds this section.

## Memory notes

[docs/memory-notes.md](docs/memory-notes.md) holds this section: capture after every turn, the global and workspace split, and automatic Dream on both scopes. It also covers recall of stored notes from the conversation, and the rule that memory has no switch. The database is the store. The Markdown files are a read-only mirror that no tool writes.

## Keep-awake notes

- `[ui.notifications].keep_awake` is `never` | `while_running` (default) | `always`. The old `sleep_prevention` bool still reads as an alias. A child process holds the lock: `caffeinate -i -w <pid>` on macOS, `systemd-inhibit --what=idle` on Linux (`notifications/sleep.rs`).
- `AppView::sync_keep_awake` runs after every `dispatch` and every `acp_handler::handle`. A turn end arrives over ACP, so a sync only in `dispatch` holds the lock until the next keypress. "Running" is `AppView::has_running_work`: a turn or command, an active goal, a running background task, a live subagent or an active workflow.

## `/debug` feature notes

- `/debug <question>` injects the question plus an execution-context snapshot (`slash/commands/debug_context.rs`) through `CommandResult::InjectSkill`. Everything else is free text. So a question must never come back as an "unknown option" error again.
- Staleness is `current_exe()` versus a canonicalized `$GROK_HOME/bin/grok`. `current_exe()` resolves the symlink at exec time, so after an update the two disagree. The block says the running process is not what is on disk. Both sides must stay canonicalized or every symlinked install reads as stale.
- `GROK_*`/`XAI_*` values whose NAME looks like a credential are withheld — the prompt leaves the session and lands in the model's transcript.
- `/debug` turns the firehose on. With no `GROK_DEBUG_LOG`/`GROK_LOG_FILE`, `install_firehose` installs the routing layer DORMANT behind `RuntimeGate`, and `debug_log::enable_firehose` wakes it. Spans pass the gate while it is closed. The routing layer must see a session span when it opens, or that session's later events go to the fallback file.
- The agent can be a separate leader process, so the pager's switch does not reach it. The `/debug` prompt block carries `ENABLE_FIREHOSE_META`, and the shell's `prompt` handler calls `enable_firehose` on it. Events before the switch are not in the log. The injected context says so.

## Shift+Tab mode ring notes

[docs/shift-tab-mode-ring-notes.md](docs/shift-tab-mode-ring-notes.md) holds this section.

## `/goal` role-model notes

[docs/goal-role-model-notes.md](docs/goal-role-model-notes.md) holds this section.

## Plan approval starts a goal

- Plan mode is the interactive goal planner. Approving the plan calls `setup_goal_from_approved_plan` (`acp_session_impl/plan_goal.rs`). That creates a goal and copies `plan.md` to the goal's plan and baseline. And the planner never runs.
- A mid-turn approval sends the goal-start reminder as a deferred followup after the `exit_plan_mode` result. A resume approval puts it at the front of the implement turn.
- An active goal is never replaced, and a subagent or a session without the goal harness gets no goal. The plan-mode reminder asks for the planner's sections. It names the contract only when `goal_contract` is true, since that is the only case where approval makes a goal.

## Goal-plan-to-todos notes

[docs/goal-plan-to-todos-notes.md](docs/goal-plan-to-todos-notes.md) holds this section.

## The run log is the goal verifier's runtime evidence

[docs/the-run-log-is-the-goal-verifier-s-runtime-evidence.md](docs/the-run-log-is-the-goal-verifier-s-runtime-evidence.md) holds this section.

## Verification does not widen the goal

- A `## Verification plan` step reads back what the goal built. It is not a permit. The implementer read "do X to confirm Y" as an instruction to do X. A planner-invented check then became an action on a system nobody put in scope. Every place that demands verification says so now. Those are the planner prompt's `## Verification plan` contract, `goal_rules.md`'s VERIFY AS YOU GO, `goal_plan_block.md`, and the per-turn continuation directive.
- The planner is told to prefer reading what the work already produced over operating anything. Files, logs, hashes, build output and source are what it reads. That is the whole mechanism. There is no label grammar and no validator. An earlier try added a reach DSL, a keyword list and a reject-and-retry loop to a planner prompt that is already long. That buys rigidity rather than scope discipline.

## Goal verification runs in the background

[docs/goal-verification-runs-in-the-background.md](docs/goal-verification-runs-in-the-background.md) holds this section: the panel task, its hold, and the `/goal` queue.

## A user cancel of a skeptic stops the panel

- The first cancelled skeptic cancels the rest of the panel (`run_panel_cancel_together`, `ChannelSpawner::panel_cancel`). The stage returns `GoalClassifierOutcome::UserCancelled`. It is no verdict and no infra failure: the try is rolled back and the goal stays active. A cancel never pauses or ends a goal.
- The next continuation directive carries `USER_CANCELLED_VERIFICATION_NOTE` one time (`verification_cancelled_by_user`). It tells the model the user thinks it is not ready, and to re-read the user's messages. The legacy `update_goal` ack carries the same text.

## Open todos block the goal validator

- While the todo list has a `pending` or `in_progress` item, no validator runs. `run_goal_round_end` skips the evaluator and the panel and continues the round (`bounce_round_for_unfinished_todos`).
- The bounce starts with `UNFINISHED_TODOS_BOUNCE` and list every open item with its status and id (`unfinished_todos_bounce` in `goal_support.rs`). A missing todo resource reads as no open item. The validator still runs.

## Lite `/goal` mode

- `/goal <objective>` is lite: no planner and no skeptic panel. `/goal --full <objective>` runs the planner and the full panel. A flag may also be the last token. `parse_goal_args` resolves the mode, and `GoalOrchestration::mode` holds it. A snapshot with no `mode` field reads as `Full`.
- A lite goal starts the way `/todo <objective>` does. So does a full goal when the planner is off. `setup_goal` runs the capture (`run_todo_capture`) before it creates the goal. No capture failure stops the goal. When the capture adds nothing, the objective itself goes on the list as one item (`append_objective_todo`). An agent with no todo tool has no list. Its goal starts with no capture (`TodoCaptureError::NoTodoTool`). The evaluator is the check.
- The per-round evaluator (`goal_evaluator.rs`) is the whole check. Its `candidate_complete` ends the goal (`complete_lite_goal`). Any other verdict sends the model back. And the directive carries the evaluator's evidence as the reason. The evaluator prompt changes with the mode, because a lite verdict is last.
- Every planner entry and plan-path read goes through `goal_planner_on()`, which is false for a lite goal. That includes the load-time reconcile, which otherwise pauses an active goal that has no plan.

## `/goal` in explore mode

- Explore keeps a todo list (`TodoWriteTool` in `explore_toolset`). The list is session state. The workspace stays read-only. `every_shift_tab_agent_keeps_a_todo_list` is the guard.
- The harness spawns each `/goal` role (planner, skeptic, summarizer, strategist) as a `general-purpose` child. `SubagentRuntimeOverrides::harness_role` exempts that spawn from the parent's `allowed_subagent_types`, which limits the model's own spawns. `[subagents.toggle]` still applies.
- The planner is a forked child, so it offers the parent's tools. Under explore it has no tool that writes a file. `RoleToolNames::can_write` is then false: the prompt gets `PLAN_BY_REPLY_INSTRUCTION`, the planner replies with the plan, and the harness saves that reply (`reply_is_a_plan` in `goal_planner.rs`).
- A skeptic is not forked. It keeps its own tools under an explore parent. It can run a command.
- `pty_e2e_queue::goal_starts_in_explore_mode` and `goal_plan_is_published_in_explore_mode` run these flows in the real pager with a scripted model, and CI runs them. `live_model::live_goal_runs_in_explore_mode` runs them against a live model. It needs the `GROK_LIVE_*` variables that [docs/background-waits-and-the-goal-check.md](docs/background-waits-and-the-goal-check.md) names.
- A todo item's verifier is different: the model writes its condition, so the allow-list applies. Under a list that leaves out `general-purpose`, it runs as the first allowed type that can run (`verifier_subagent_type` in `grok_build/todo/mod.rs`).

## A give-up claim is reviewed, not counted

- The agent claims it cannot finish with a `## Cannot complete` section in its reply. The round end calls `review_blocked_claim` (`acp_session_impl/goal.rs`) before the todo bounce. Lite and full share this path.
- The evaluator judges the claim first (`build_blocked_claim_request` in `goal_evaluator.rs`). A rejection must list concrete untried steps, and `is_vague_step` refuses "try harder" steps. An upheld claim must name the user action. The next review gets the last rejected steps.
- Both modes send an upheld claim to the panel a completion candidate gets (`verify_goal_candidate(Some(claim))`). A lite goal's panel is one skeptic and no summarizer. The `## Cannot complete` rule in `goal_verifier_prompt.md` tells the skeptics how to judge it.

## `@sonnet` / `@haiku` / `@opus` subagents

- A prompt that starts with `@sonnet [level] <task>` runs as `/sonnet` (`rewrite_model_mention` in `slash/commands/model_agent.rs`). The same goes for `@haiku` and `@opus`. The level is an optional `ReasoningEffort` word. Like `/btw`, it skips the queue and works mid-turn.
- The pager sends `example.invalid/model_agent`. The shell picks the newest eligible catalog model whose id names the family (`resolve_family_model` in `acp_session_impl/model_mention.rs`). It spawns a background `general-purpose` child with that model and effort and no owning prompt. A Stop does not cancel it. Its completion reaches the main agent like a background `task` child's.
- No model of the family in the catalog is an error that lists the available ids. It never falls back to the parent model.

## `/todo` capture feature notes

[docs/todo-capture-feature-notes.md](docs/todo-capture-feature-notes.md) holds this section.

## Thinking-summary notes

- Every non-empty thinking block gets a summary, subagents included (`acp_session_impl/thinking_summary.rs`). Thinking is drawn collapsed. As a result, the summary is the only part of a short block anyone reads.
- It arrives after its model call ends, keyed by `stream_start_ms`. The root agent and the child-session handler both route it to `set_thinking_summary` on their own tracker.
- A summarized thought is `RunStep::Transparent` in a verb-group run. It keeps its row rather than fold to height 0.
- The summary is strictly async: nothing waits for it. The row redraws when the summary lands.
- `[ui].thinking_summaries` and `[ui].thinking_summary_history_*` apply to a session that already runs. The config watcher sends `ReloadThinkingSummaries` to every resident session, the same path as the output-rate floor.
- Headless `streaming-json` emits a `thinking_summary` line. The Messages format has no field for it and drops it.

## A model that takes an effort always carries one

- Without an effort, the Messages builder sends no `thinking` block, so the model returns no thinking and no `display: "summarized"` summary. No effort is never a stand-in for "off". Reasoning goes off only through an explicit `none` (`/effort none`, also spelled `off` or `disabled`), and only on a model whose menu offers it.
- `ModelsManager::apply_supported_effort` (`mvp_agent/reasoning_effort.rs`) enforces it. Every path that builds a session's config calls it: new session, load, model switch, subagent spawn. Called with no effort on a config that carries none, it applies `default_effort_for`. That is the catalog default, else `ReasoningNeed::Default` (`reasoning_policy.rs`): the menu's marked option, else Medium, else the nearest offered tier. The default never resolves to `none`.
- A child pinned to its own model (a `[subagents.models]` pin, its definition, a goal role, `@sonnet`) first tries the parent's live effort, else the root default (`child_effort_fallback` in `subagent/handle_request.rs`).

## Streaming tool-call notes

[docs/streaming-tool-call-notes.md](docs/streaming-tool-call-notes.md) holds this section.

## Explore-mode `git` tool

- Explore has no shell. Its `git` tool (`grok_build/git/`) runs an argument array, not a shell line. `policy.rs` allowlists the subcommands.
- In those subcommands a value option must be `--opt=value`. A bare `--sort` takes the next argument as its value, so `branch --sort --list foo` creates `foo`. A denied long option matches by prefix, and the arguments after `--` are checked too.
- Argument checks alone are not enough. `git diff` and `describe --dirty` rewrite `.git/index`, even with `GIT_OPTIONAL_LOCKS=0`. So git runs in `xai_grok_sandbox::read_only_child`, which denies every write but `/dev/null`: Landlock on Linux, `sandbox-exec` on macOS. Other platforms refuse to run the tool.

## Todo detail popup

- A double-click or `Enter` on a todo pane row opens `views/todo_detail.rs`. It shows the full text, status, priority, the `verification` condition with its verifier verdict, and any `meta`. `←`/`→` (`h`/`l`) step through the rows the pane shows and wrap. `↑`/`↓` scroll. `Esc` closes it. Input lives in `agent_view/todo_detail_overlay.rs`.
- Pane clicks map against the list body the last render drew (`TodoPane::body`), not the whole pane. The whole pane includes the `done/total` header row, so a map against it is one row off.

## The todo list cannot be discarded or overwritten

[docs/the-todo-list-cannot-be-discarded-or-overwritten.md](docs/the-todo-list-cannot-be-discarded-or-overwritten.md) holds this section. A todo is never deleted, every `todo_write` is a merge, and finished items are archived, not removed.

## Cost-indicator feature notes

[docs/cost-indicator-feature-notes.md](docs/cost-indicator-feature-notes.md) holds this section.

## Output-budget notes

[docs/output-budget-notes.md](docs/output-budget-notes.md) holds this section.

## Model-pricing resolution notes

[docs/model-pricing-resolution-notes.md](docs/model-pricing-resolution-notes.md) holds this section.

## Request-body compression

- JSON bodies of 64 KiB. This covers and up go out zstd-compressed toward the cli-chat-proxy that lists `zstd` in its settings. And toward any origin whose last response with an `Accept-Encoding` header listed `zstd` (RFC 7694, `xai-grok-sampler/src/request_compression.rs`). A later `Accept-Encoding` without `zstd` stops it for that origin.
- `GROK_REQUEST_COMPRESSION=0` maps to `RequestCompression::Off`, which no advertisement overrides.
- An origin that also sends `X-Zstd-Delta: sha256` keeps request bodies (ai-proxy). Each later body there is a zstd frame against the client's previous one, named in `X-Zstd-Base` (`SamplingClient::send_net`). A 409 with `X-Zstd-Base-Missing` sends the same body once more as a full frame. The bases are process-wide (`pick_delta_base`), because each turn builds a new client. A body builds on the kept body for its URL that shares its longest prefix, so concurrent conversations keep their own base.
- `xai-grok-shell`'s `test_ai_proxy_delta_e2e` runs the built binary through a real `ai-proxy` (`$AI_PROXY`, else `PATH`) to a mock Messages and a provider of the mock Chat Completions. It asserts the deltas on the wire with `RecordingProxy`.

## Stream-timing notes

- `itl_intervals_ms` truncates every gap to whole milliseconds. A stream above many chunks/s reads as a run of zeros and `itl_p50_ms` reports 0 for one that stutters. `InferenceLatencyStats.chunk_offsets_us` keeps each content chunk's arrival offset from `stream_start` in microseconds instead, off the `Instant`s all backend streams already record.
- `GROK_LOG_STREAM_TIMING=1` adds it to `shell.turn.inference_done` in `~/.grok/logs/unified.jsonl`. Opt-in: it is one number per chunk on a log that is otherwise one line per model call. The gate is read once per process (`inference_metrics::log_stream_timing`), so one run's entries agree.
- The offsets are client-side SSE-parse times, so transport jitter is in them. They are not a measurement of server decode.

## Thinking-replay notes

[docs/thinking-replay-notes.md](docs/thinking-replay-notes.md) holds this section: what a model switch and a compaction do with thinking. The client-note form on Messages, and `features.compact_on_model_switch`.

## Tool-schema fallback notes

- Every tool schema goes out as the tool published it (`ToolSchemaForm::Native`). A top-level `oneOf`/`anyOf`/`allOf` is valid JSON Schema. Anthropic's Messages API still rejects it with a 400, and MCP servers publish that shape.
- `SamplingClient` answers that 400 in `tool_schema_fallback::send`, which every `conversation*` method runs through. So the actor, `conversation_collect` and the compaction summarizer share it. `ConversationRequest::degrade_tool_schemas` moves the request to `NoTopLevelCombinators` and sends it again. Every builder reads the form (`tool_parameters`), so the fallback covers every backend. A schema with no top-level combinator is same in both forms. The resend stays inside the client: the session sees no retry row. The unified log gets a warning that names the tools.
- The fallback merges the branches into one `type: object` (`conversation/tool_schema.rs`). `allOf` keeps every required field. `anyOf`/`oneOf` keep only the fields that every branch requires, and the description lists each branch's required set. The tool still validates its input against its own schema.
- A process-wide set in `tool_schema_fallback` remembers the model. Later requests start in the fallback form instead of paying the same 400 first. The fallback runs one time per request: a second rejection is the real error, and the actor treats it as fatal.
- A provider names a bad tool by index (`tools.16.custom.input_schema`). `name_tool_indices` adds the tool's name to that path in the error text for the Messages, Chat Completions and Ollama clients. Responses is not covered, because its wire `tools` array also holds hosted tools.

## Effort fallback

- A 400 or 422 that names an effort (`is_reasoning_effort_rejected_error`) sends the request again at the next level (`xai-grok-sampler/src/effort_fallback.rs`): weaker levels nearest first, then stronger. `None` is never sent. Every `conversation*` method runs it, outside the tool-schema fallback.
- Each (base URL, model) keeps the levels it rejected and took, process-wide. A rejected level is skipped on later requests. A level it took is sent with no copy kept for a resend.
- A listing row with only `capabilities.supports_reasoning: true` offers the whole minimal..max ladder and relies on this fallback (`parse_remote_model_value`).

## API-backend autodetection

- A model the provider refuses on the configured backend goes out again on the others (`xai-grok-sampler/src/backend_detect.rs`). The triggers are `is_unsupported_backend_error` ("only supported in v1/responses", Copilot's `unsupported_api_for_model`) and `is_endpoint_missing_error` (a router 404, any 405), in `xai-grok-sampling-types/src/backend_mismatch.rs`.
- A backend the error names goes first, then Chat Completions, Responses, Messages. Ollama's native API never takes part. Once the request left its first backend, any 4xx other than 401/403/429 moves it on. When none answers, the first refusal is the reported error.
- The backend that answers is kept per (base URL, model) for the process. `SamplingClient::new` and `resolve_api_backend` read it. The actor loop (`RetryWithBackendSwitch`) and `conversation_collect` both run the walk.
- A gateway can serve a model on a translated API that works but loses features: a Claude on Chat Completions has no thinking. No error fires. A listed model starts on the API it is native to (`listed_apis` in `remote/client.rs`). A per-model `supported_endpoints` list decides first: Messages, then Responses, then Chat Completions. Otherwise an Anthropic model (by `owned_by`, model family, Anthropic's row shape or a `claude` id) takes Messages. An `apiBackend` in the row or the config wins. A gateway with no `/v1/messages` route falls back through the walk above.

## Tool-call provider-field notes

- A tool call carries keys this client only relays: `extra_content` (Google's spelling) and `provider_specific_fields` (a translating gateway's). Gemini 3 rejects a replayed function call whose thought signature is missing, and that signature reaches an OpenAI-shaped client only inside one of them.
- `ToolCall::vendor` holds them from the response — including off the streaming chunk that opens the call, which is where Gemini puts the signature. `ToolCallRequest` flattens them back onto the replay. Nothing reads them: verbatim is the only form the provider accepts.
- The allowlist (`TOOL_CALL_VENDOR_KEYS`) is what keeps response-shaped bookkeeping out of the request. A provider that sends none leaves the map empty, and an empty map flattens to nothing, so its requests are unchanged.

## Goal-planner cancellation notes

- Nothing replans. A Send Now delivers its text to the planner already running (`SubagentEvent::Interject`, routed by the coordinator id the spawn publishes on the goal tracker) instead of cancelling it. An `Interrupted` reaching the loop is a bare cancel and is terminal. Retrying one spawned dead planners in 2.3 s before the try cap paused the goal.
- The planner runs off a slash command, not a turn. And a user Stop latches the session's Task spawns closed until a turn reopens them (`open_subagent_spawn_admission`). `maybe_run_goal_planner` reopens them itself. Without that, `/goal resume` after a Stop is rejected before a subagent exists, at latency 0, for every message the session left.
- A pause the user asked for says so (`planner_cancelled_pause_message`). "Planning failed" on a cancel sends the reader hunting a broken planner that does exactly what it was told.

## Messages thinking-dialect notes

- Claude 4.6 replaced `thinking: {type:"adaptive"}` for `{type:"enabled", budget_tokens:N}`, and each generation rejects the other's spelling outright ("Input tag 'adaptive' ... does not match any of the expected tags"), so `build_messages_request` picks by model id (`speaks_adaptive_thinking`).
- The generation is parsed off the id itself (`claude_version`), because nothing else in the request carries it. Both spellings the family used are read (`claude-haiku-4-5`, `claude-3-7-sonnet`), through a gateway prefix and a snapshot stamp. A name that is not a Claude is a gateway's own model and keeps the adaptive request it has always been sent.
- `output_config.effort` is 4.6-and-later too. So the older dialect sends the effort as `budget_tokens` instead and nothing beside it. `output_config.format` is untouched — structured outputs are not what 4.6 changed.
- A budget must clear the API's 1024 floor and stay under `max_tokens`. One that cannot do both leaves thinking off with a warning, rather than sending a request the API answers with a 400.

## CI builds from clean

- A crate's integration tests build as one `it` binary (`tests/it/main.rs`, one module per former file). Select tests by module path (`cargo nextest run -E 'binary(it) and test(/^module::/)'`). Run them with nextest: several set process-global state (`grok_home()`, env vars, the tracer) and pass only one test per process.
- CI downloads GitHub release assets through `mirror.pazer.build` (`.github/actions/release-mirror`, called by `setup-protoc`), with the read token secret-server vends. A new release download in CI or in a build script goes through `$GROK_RELEASE_MIRROR/github.com/...` too.
- CI has no compile cache. Every job compiles the whole dependency graph, so the number of registry crates is what sets its build time. Check what a new dependency pulls in (`cargo tree -e normal,build,dev -i <crate>`) before adding it.
- Spawn tasks through `xai_spawn`, not through tokio directly. tokio compiles its task code once for each future type. The wrappers box the future first, so tokio compiles it once for each output type.
- The read tools reach `pdf_oxide` only through `xai_tool_types::pdf`. `xai-grok-pdf` holds the engine, and each binary calls `xai_grok_pdf::install()` in `main`. Never add `pdf_oxide` or `xai-grok-pdf` to a library's `[dependencies]`. That puts a crate of several hundred thousand lines back in front of tools, workspace, shell and pager.

## Why build-test is not on the self-hosted runner

Pointing `build-test` at `vars.CI_RUNNER` turns tests red, because they assert on host semantics the org's lean image does not give. Measured on that runner, with unmodified test sources:

- Plus `scope_teardown_kills_a_background_grandchild`, which hangs to the 60s timeout instead of failing.
- overlayfs reports `st_blocks=2` for every file, so `disk_usage_cmd` and `fs_size` measure ~1 KiB for anything.
- no UTF-8 locale by default, so `xai-grok-sandbox`'s `fails_closed_on_non_utf8_*` hit errno 84.

Every one of those is the test doing its job. Making them pass there means weakening what they check, so the fix belongs to the runner image (an init/reaper, a real filesystem for `/tmp`). That image is the fleet's, not this repo's. Revisit the runner once it has one. Until then this job is `runs-on: ubuntu-22.04`, like every other Linux job in the workflow, which is what `master` builds green on.

## Split-and-tee notes (experimental)

- `[ui].split_and_tee_commands`, default off, read at session start and only for a local terminal. A `;`/`&&` bash chain runs as one ordered tool call per command. Every pipe stage is teed to `<call log>.stageN.log`, and a trailing `| tail` becomes a view over the kept output.
- `get_task_output` reads any saved log with `stage`/`head`/`tail`/`grep`, including a finished foreground call by its call id. Depth, and what refuses a split: `docs/split-and-tee.md`.

## Required-answer mode

- `[ui].required_answer`, default on, Settings › "Required answer". A user message that a running turn takes in (`drain_pending_interjections`) and that asks a question owes an answer (`acp_session_impl/required_answer.rs`). A prompt that starts a turn owes none.
- While the answer is owed, `execute_tool_calls_with_chains` fails every call and runs none. A reply with text and no tool call is the answer. The turn loop then sends `RESUME_WORK_REMINDER` and makes another request. The answer does not end the turn. A question that arrives after the model's last reply gets its answer and no order to continue.
- `asks_question` reads a sentence that ends with `?`, or with `/` when its last clause starts like a question. It skips code spans, fenced blocks and `>` quotes, so a query string, a path and a ternary do not count. The shell reads the setting through a cache keyed on the `config.json` mtime, so a change reaches a running session.

## Todo-stop-gate notes

[docs/todo-stop-gate-notes.md](docs/todo-stop-gate-notes.md) holds this section.

## `send_message` notes

[docs/send-message-notes.md](docs/send-message-notes.md) holds this section.

## History-flattening notes

[docs/history-flattening-notes.md](docs/history-flattening-notes.md) holds this section.

## Project-instruction `@import` notes

- An `@ref` in a discovered instruction file names a file to deliver (`prompt/agents_md_imports.rs`). Before it existed, this repo's `CLAUDE.md` shipped the literal line `@AGENTS.md` and none of the rules under it.
- An imported file is its OWN `AgentConfigFile`, placed right after the file that named it, rather than text spliced into the importer. That keeps the `## From:` path on every instruction. It also lets discovery's canonical-path dedup cover imports. A ref to a file discovery already found therefore adds nothing.
- The gitignore filter is discovery's, not the import path's. A ref is a deliberate instruction to read that file. Applying the filter to it makes a personal `CLAUDE.local.md` unimportable, which is the one thing people gitignore it for.
- A rule file's frontmatter is stripped from the RULE, not from what the rule imports. The import is read as written.
- `MAX_IMPORT_DEPTH` plus the seen-set bound the walk. The seen-set is what terminates a cycle. The depth cap only bounds a chain.

## Retry-visibility notes

[docs/retry-visibility-notes.md](docs/retry-visibility-notes.md) holds this section: what a retry row shows, the countdown, and the `Retry-After` clamp.

## Stream-interruption retry notes

- A response stream that dies mid-body has its own retry budget: `STREAM_INTERRUPT_MAX_RETRIES` = 10, on the transport path's exponential backoff (2s, 4s, 8s, ... capped at `MAX_RETRY_BACKOFF`, jittered). `SamplingError::is_stream_interrupted` names the class. `request_task` charges it to `stream_retry_count` and not to the transport budget. A dropped connection is not a server fault, and the next 5xx still needs its own retries.
- `conversation_collect` side calls send a dropped stream again with the same budget and backoff (`collect_switching_backends`). The collect keeps the class: an `Http` failure after the stream opened becomes `EventStreamError`, not an `Api` 500. Compaction reads the same constant through `FullReplaceConfig::stream_interrupt_retries`.
- The budget is a floor as well as a cap. A model configured with `max_retries = 3` still gets these 10. Only `max_retries = 0` (observe-only) and a caller that cannot take duplicate output (`retry_only_before_output` after output) get zero, through `stream_interrupt_budget`.
- An HTTP decode failure is in that class, and `is_retryable_request` answers true for it. Its Display is "error decoding response body". A body that stopped arriving mid-read is transient, so calling it fatal ends a turn on one network blip. The same failure reaches the user as `EventStreamError` when the SSE stream is what broke.

## Output-rate floor notes

[docs/output-rate-floor-notes.md](docs/output-rate-floor-notes.md) holds this section.

## `/fork` and running subagents

[docs/fork-and-running-subagents.md](docs/fork-and-running-subagents.md) holds this section.

## Reasoning-effort support gate notes

[docs/reasoning-effort-support-gate-notes.md](docs/reasoning-effort-support-gate-notes.md) holds this section.

## Model-request parallelism cap

[docs/model-request-parallelism-cap.md](docs/model-request-parallelism-cap.md) holds this section.

## Workflow agent-concurrency notes

- `WorkflowHostParams.agent_slots` is a semaphore owned by `WorkflowManager` and shared by every run it launches (`session/workflow/manager.rs`), not one fresh semaphore per run. Up to `WORKFLOW_MAX_ACTIVE_RUNS_PER_SESSION` runs can be active at once. A per-run semaphore will let total live agent-spawned LLM requests scale with active run count instead of staying under the configured cap (`GROK_WORKFLOW_MAX_CONCURRENT_AGENTS` / `workflow_max_concurrent_agents`). The knob operators lower to stay under a hard per-host concurrent-request limit.

## No paywall

- This build never shows a subscription gate. The shell's `settings_allow_access` is always true, so a remote `allow_access = false` blocks nothing and the auth meta carries no gate.
- The pager's `impose_gate` logs a gate and drops it, and `apply_auth_meta` clears one that an older shell sent. `settings_that_deny_access_show_no_paywall` runs the real pager against settings that deny access.

## Endpoint allowlist notes

- The pricing catalog is the one compiled-in endpoint (`DEFAULT_PRICING_CATALOG_URL`, modelinfo), and its request skips the allowlist (`check_catalog_url`). Nothing else prices an Anthropic model: the wire carries no cost and `/v1/models` lists no price. The proxy, the xAI API, the grok.invalid clients, the env crate's hosts and voice all resolve to BLANK when unconfigured. A blank URL builds no request.
- A model request reaches only an endpoint in `[endpoints] allowed_endpoints` or `GROK_ALLOWED_ENDPOINTS` (`xai_grok_extra_ca::endpoint_allowlist`), or one the user or admin config names as a URL. Every `*url` string in those config layers adds its origin (`allow_urls_written_in_config` in `util/config/campaigns.rs`), so a provider's `base_url` needs no second entry. Campaigns and remote settings add nothing: nobody local wrote them. The check runs where each request is made. Those places are `SamplingClient::new`, the model listings, the local-runtime reads, web search, image and video generation, embeddings, voice and pricing.
- A DNS resolver or a connector layer cannot enforce it. Behind a proxy the resolver sees the proxy's host. The HTTP client keeps a connector's target URI private.
- `.cargo/config.toml` sets `GROK_ALLOWED_ENDPOINTS` to loopback so tests reach their mock servers. An installed binary does not get it.

## Configured context windows are pinned

- A `context_window` from a `[model.<id>]` block, a provider block or a listing sets `ModelInfo::context_window_pinned`. The sibling and provider lookups. The idle-resume refresh and the response-header upgrade never replace a pinned window, even when it equals a default value.
- A block keyed by a listed model's own id (`[model."<provider>/<slug>"]`) claims that listing (`claiming_block`). Without the claim, `merge_additive_catalog` replaced the block with the listing.
- A config reload sends `ReloadContextWindow` to every running session. Settings › "Context window limit" writes the value through `set_model_context_window` (`settings/context_limits.rs` in the pager).
- A limit belongs to one catalog key. A session finds its entry by the id it sends AND the URL it sends to (`resolve_route_catalog_key`). After a limit on `beta/opus`, a bare `opus` lookup names beta's block for every provider. The sibling window pass never donates a block's own `context_window`. The chooser adds the provider to a shared model name (`row_labels`).

## `[model_providers.<id>]` notes

[docs/model-providers-id-notes.md](docs/model-providers-id-notes.md) holds this section.

## Hop-chain notes

[docs/hop-chain-notes.md](docs/hop-chain-notes.md) holds this section: the proxy hops of a provider and the route dialog. This also covers the transport record and the provider label with its mark.

## Provider model autodetection and favorites notes

[docs/provider-model-autodetection-and-favorites-notes.md](docs/provider-model-autodetection-and-favorites-notes.md) holds this section.

## Local-runtime notes: Ollama and LM Studio

[docs/local-runtime-notes-ollama-and-lm-studio.md](docs/local-runtime-notes-ollama-and-lm-studio.md) holds this section.

# CLAUDE.md
