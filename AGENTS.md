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

## No Python

- The repository has no Python script, and no build step, test or example needs a Python interpreter. `the_repository_has_no_python_script` (`xai-grok-tools/tests/it/no_python_in_tree.rs`) fails on a `.py` file or a Python shebang.
- A test that needs a helper process starts its own test binary again. A `#[ctor::ctor]` function reads a flag, serves, and exits before the test harness starts. The mock language servers (`lsp/tests/mock_lsp.rs`) and the recording MCP server (`xai-grok-workspace/src/mcp.rs`) work this way.

## Config files are JSON

[docs/json-config-notes.md](docs/json-config-notes.md) holds this section: the format boundary, the section layout table, the schema, and the TOML migration.

## `--sandbox` jail notes

[docs/sandbox-jail-notes.md](docs/sandbox-jail-notes.md) holds this section.

## The darwin binary is compiled on Linux and linked on macOS

[docs/the-darwin-binary-is-compiled-on-linux-and-linked-on-macos.md](docs/the-darwin-binary-is-compiled-on-linux-and-linked-on-macos.md) holds this section.

## Release-number stamping and the shape of ci.yml

[docs/release-number-stamping-and-the-shape-of-ci-yml.md](docs/release-number-stamping-and-the-shape-of-ci-yml.md) holds this section.

## Dependabot cargo updates

- `.github/dependabot.yml` has one cargo entry on the root workspace. The root manifest is the only cargo project here that resolves alone, because every member crate inherits its edition and its versions from it. The config check rejected the version that listed `directories` with `exclude-paths` for the nested projects. It answered `Your .github/dependabot.yml contained invalid details` for that version. The entry therefore keeps `directory: "/"`.
- Security updates still treat `crates/codegen/xai-grok-tools` and `crates/codegen/xai-grok-markdown/fuzz` as cargo projects of their own. Each of those updates dies with `No Cargo.toml!`, because neither resolves alone. `xai-grok-tools` is a member of the root workspace, so Dependabot loads it at `/` and finds nothing at the member path. The fuzz crate depends by path on `xai-grok-markdown`, which inherits its edition from that same workspace. Those runs land on the default branch's update jobs, not on a pull request branch's CI.

## CI-status feature notes

[docs/ci-status-feature-notes.md](docs/ci-status-feature-notes.md) holds this section.

## Branch-stats notes

[docs/branch-stats-notes.md](docs/branch-stats-notes.md) holds this section.

## Status-bar notes

[docs/status-bar-notes.md](docs/status-bar-notes.md) holds this section: the order of the top-right items. This also covers the merged todo and goal chip, the context percent, and the dashboard button.

## Tooltip notes

[docs/tooltip-notes.md](docs/tooltip-notes.md) holds this section: how a renderer gives a control a tooltip, what hides it, and the model card.

## Code index notes

[docs/code-index-notes.md](docs/code-index-notes.md) holds this section.

## Copy-as-Markdown notes

[docs/copy-as-markdown-notes.md](docs/copy-as-markdown-notes.md) holds this section. A mouse selection copies its Markdown source (`[ui].copy_format`), how a drawn cell maps back to source bytes, and the rule for each kind of selection.

## Git status reuse in `git_gate`

- `git_gate` joins same status and diff walks and keeps the result for `SNAPSHOT_TTL`.
- Each snapshot records the root's `xai_fsnotify::ChangeCounter` count from before its walk. While the count is unchanged, the snapshot serves requests up to `WATCHED_SNAPSHOT_MAX_AGE`. The first walk of a root waits for its watcher to start, so a poll right after it reuses that walk. `with_config` turns the reuse off, so the older gate tests keep their TTL semantics.

## Submodules in a status scan

- A gix status scan reads each submodule with a nested scan that takes no thread limit. It starts one worker for each core. Every scan turns that off (`index_worktree_submodules(None)`, or `NoSubmoduleStatus`).
- `xai_gix_status::submodule_dirtiness` reads the submodules after the scan, one at a time, with the status thread budget. Its tests compare it with the built-in status. The status-bar line count needs no submodule and calls neither.

## CI pipeline notes: the `gh` host worker, the `ci` tool, and the CI stop gate

[docs/ci-pipeline-notes-the-gh-host-worker-the-ci-tool-and-the-ci-stop-gate.md](docs/ci-pipeline-notes-the-gh-host-worker-the-ci-tool-and-the-ci-stop-gate.md) holds this section.

## A blocking wait is a gap, in Queue mode too

[docs/a-blocking-wait-is-a-gap-in-queue-mode-too.md](docs/a-blocking-wait-is-a-gap-in-queue-mode-too.md) holds this section.

## A `!` command starts when it arrives

- A `!` prompt that reaches a busy session starts at once (`starts_user_bash_early`, `launch_user_bash` in `acp_session_impl/tool_dispatch.rs`). Its queue row stays, and only holds the place of its result among the queued messages.
- The harvest delivers that row at a gap, in queue order with the text rows: the result when the command ended, else one notice. That notice is one that it still runs. A row no gap takes runs as its own turn, which awaits the same run and starts no second one.
- The record of a run lives in `SessionActor::user_bash_runs`. Dropping a record stops a command that still runs. A cancel of the row's own turn drops it, and so does a remove of the row. An edit of the row drops it and starts the new text.
- The pager sends a `!` command to a busy shell past a parked local row (`bash_immediate_send_eligible`). An empty Enter on a queued `!` row asks for that delivery (`wire_row_reaches_running_turn`). It no longer cancels the turn to run the row.
- The command runs on the session's `AsyncTerminalRunner`, not on the tool terminal backend. So it is no background task: the model cannot read, wait for or stop it.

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

## Leader notes

[docs/leader-notes.md](docs/leader-notes.md) holds this section. The leader is the TUI default, a newer client retires an older leader, and each session runs in its own client's environment. Each sandbox has its own confined leader. A panic ends only the session it happens in.

## MCP server sharing notes

[docs/mcp-server-sharing-notes.md](docs/mcp-server-sharing-notes.md) holds this section. Sessions in one agent process share a process of the stdio MCP server, and `mcp.servers.<name>.share` sets how far.

## Keep-awake notes

- `[ui.notifications].keep_awake` is `never` | `while_running` (default) | `always`. The old `sleep_prevention` bool still reads as an alias. A child process holds the lock: `caffeinate -i -w <pid>` on macOS, `systemd-inhibit --what=idle` on Linux (`notifications/sleep.rs`).
- `AppView::sync_keep_awake` runs after every `dispatch` and every `acp_handler::handle`. A turn end arrives over ACP, so a sync only in `dispatch` holds the lock until the next keypress. "Running" is `AppView::has_running_work`: a turn or command, an active goal, a running background task, a live subagent or an active workflow.

## `/debug` feature notes

[docs/debug-feature-notes.md](docs/debug-feature-notes.md) holds this section.

## Shift+Tab mode ring notes

[docs/shift-tab-mode-ring-notes.md](docs/shift-tab-mode-ring-notes.md) holds this section.

## Chat-mode notes

[docs/chat-mode-notes.md](docs/chat-mode-notes.md) holds this section. It covers `--chat` and `/chat`: a session that belongs to no project and runs from the home directory. It also covers how a stored chat session is listed and reloaded.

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

[docs/goal-in-explore-mode.md](docs/goal-in-explore-mode.md) holds this section.

## A give-up claim is reviewed, not counted

- The agent claims it cannot finish with a `## Cannot complete` section in its reply. The round end calls `review_blocked_claim` (`acp_session_impl/goal.rs`) before the todo bounce. Lite and full share this path.
- The evaluator judges the claim first (`build_blocked_claim_request` in `goal_evaluator.rs`). A rejection must list concrete untried steps, and `is_vague_step` refuses "try harder" steps. An upheld claim must name the user action. The next review gets the last rejected steps.
- Both modes send an upheld claim to the panel a completion candidate gets (`verify_goal_candidate(Some(claim))`). A lite goal's panel is one skeptic and no summarizer. The `## Cannot complete` rule in `goal_verifier_prompt.md` tells the skeptics how to judge it.

## `@sonnet` / `@haiku` / `@opus` subagents

- A prompt that starts with `@sonnet [level] <task>` runs as `/sonnet` (`rewrite_model_mention` in `slash/commands/model_agent.rs`). The same goes for `@haiku` and `@opus`. The level is an optional `ReasoningEffort` word. Like `/btw`, it skips the queue and works mid-turn.
- The pager sends `example.invalid/model_agent`. The shell picks the newest eligible catalog model whose id names the family (`resolve_family_model` in `acp_session_impl/model_mention.rs`). It spawns a background `general-purpose` child with that model and effort and no owning prompt. A Stop does not cancel it. Its completion reaches the main agent like a background `task` child's.
- No model of the family in the catalog is an error that lists the available ids. It never falls back to the parent model.

## PreToolUse hooks run in parallel

[docs/pre-tool-use-hooks-notes.md](docs/pre-tool-use-hooks-notes.md) holds this section: the handlers of one call. The calls of one response, and the order the outcome is read in.

## Subagent start-up cost

[docs/subagent-start-up-cost.md](docs/subagent-start-up-cost.md) holds this section: what a child starts with, `fork_context`, and the effort of a spawn.

## `/todo` capture feature notes

[docs/todo-capture-feature-notes.md](docs/todo-capture-feature-notes.md) holds this section.

## Thinking-summary notes

- Every non-empty thinking block gets a summary, subagents included (`acp_session_impl/thinking_summary.rs`). Thinking is drawn collapsed. As a result, the summary is the only part of a short block anyone reads.
- It arrives after its model call ends, keyed by `stream_start_ms`. The root agent and the child-session handler both route it to `set_thinking_summary` on their own tracker.
- A summarized thought is `RunStep::Transparent` in a verb-group run. It keeps its row rather than fold to height 0.
- The summary is strictly async: nothing waits for it. The row redraws when the summary lands.
- `[ui].thinking_summaries` and `[ui].thinking_summary_history_*` apply to a session that already runs. The config watcher sends `ReloadThinkingSummaries` to every resident session, the same path as the output-rate floor.
- Headless `streaming-json` emits a `thinking_summary` line. The Messages format has no field for it and drops it.

## "Sent to the model" summaries

- `[ui].model_input_display` defaults to `collapsed`. A collapsed row reads `Sent to the model · <source> · <summary>`: the label is `gray_dim`, the summary `thinking_summary` with DIM.
- A message of more than one line, or longer than `MODEL_INPUT_SHOWN_WHOLE_MAX_CHARS`, gets a side call on the `model_input_summary` slot (summarization group). The `ModelInput` update then carries an `id`, and a persisted `ModelInputSummary` with the same id follows (`acp_session_impl/model_input.rs`). No call runs for a subagent or while the setting is `hidden`. Until the summary lands, the first line of the message stands in. A failure shows `no summary: <reason>`.

## A model that takes an effort always carries one

- Without an effort, the Messages builder sends no `thinking` block, so the model returns no thinking and no `display: "summarized"` summary. No effort is never a stand-in for "off". Reasoning goes off only through an explicit `none` (`/effort none`, also spelled `off` or `disabled`), and only on a model whose menu offers it.
- `ModelsManager::apply_supported_effort` (`mvp_agent/reasoning_effort.rs`) enforces it. Every path that builds a session's config calls it: new session, load, model switch, subagent spawn. Called with no effort on a config that carries none, it applies `default_effort_for`. That is the catalog default, else `ReasoningNeed::Default` (`reasoning_policy.rs`): the menu's marked option, else Medium, else the nearest offered tier. The default never resolves to `none`.
- A child pinned to its own model (a `[subagents.models]` pin, its definition, a goal role, `@sonnet`) first tries the parent's live effort, else the root default (`child_effort_fallback` in `subagent/handle_request.rs`).

## Streaming tool-call notes

[docs/streaming-tool-call-notes.md](docs/streaming-tool-call-notes.md) holds this section.

## Edit-tool notes

[docs/edit-tool-notes.md](docs/edit-tool-notes.md) holds this section. The block edit, the line hints, several edits in one call, the result text and the card before the call runs.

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

[docs/tool-schema-fallback-notes.md](docs/tool-schema-fallback-notes.md) holds this section.

## Effort fallback

- An effort rejection (`is_reasoning_effort_rejected_error`) sends the request again at the next level (`xai-grok-sampler/src/effort_fallback.rs`). A 400 or 422 counts when it names an effort. A 500 counts when it names the reasoning effort, which is how llama.cpp answers.
- The order of the levels is: weaker levels nearest first, then stronger. No level falls to `none`. A rejected `none` goes up to the weakest level the model takes. Every `conversation*` method runs it, outside the tool-schema fallback.
- Each (base URL, model) keeps the levels it rejected and took, process-wide. A rejected level is skipped on later requests. A level it took is sent with no copy kept for a resend.
- A listing row with only `capabilities.supports_reasoning: true` offers the whole minimal..max ladder and relies on this fallback (`parse_remote_model_value`).

## API-backend autodetection

[docs/api-backend-autodetection.md](docs/api-backend-autodetection.md) holds this section.

## Tool-call provider-field notes

- A tool call carries keys this client only relays: `extra_content` (Google's spelling) and `provider_specific_fields` (a translating gateway's). Gemini 3 rejects a replayed function call whose thought signature is missing, and that signature reaches an OpenAI-shaped client only inside one of them.
- `ToolCall::vendor` holds them from the response — including off the streaming chunk that opens the call, which is where Gemini puts the signature. `ToolCallRequest` flattens them back onto the replay. Nothing reads them: verbatim is the only form the provider accepts.
- A call Gemini did not make has no signature: one from another model, or one this client wrote into the history (memory recall, a split command). For Gemini 3 and later, `gemini_thinking::fill_thought_signatures` gives the first call of each such assistant message Google's `skip_thought_signature_validator` value on the request body. The stored history is unchanged.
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

## Gemini thought-summary notes

- Gemini's returns of the thought of the Chat Completions endpoint summaries only on request. For a model whose id names a Gemini, the streamed request carries `extra_body.google.thinking_config.include_thoughts` (`gemini_thinking::request_thoughts` in `xai-grok-sampling-types`).
- Gemini refuses `reasoning_effort` beside a `thinking_config`. So the effort moves into the config: `thinking_level` from Gemini 3 on, `thinking_budget` on 2.x. An effort of `none`, and a `thinking_config` from `[model.<id>].extra_body`, stay as written.
- A streamed summary is a `delta.content` with `extra_content.google.thought: true` and no tag. `ChatChunkDelta`'s parse moves that content to `reasoning_content`, so it draws as thinking.
- A summary can also arrive in the answer text between `<thought>` or `<think>` tags. A whole `message` uses `<think>`, and its flag covers the answer too. The parse drops that flag. `ThoughtTagSplitter` moves the tagged text to `reasoning_content`. It reads a tag only before the answer text begins. A tag after that is the model's own text.

## CI builds from clean

[docs/ci-builds-from-clean.md](docs/ci-builds-from-clean.md) holds this section.

## Why build-test is not on the self-hosted runner

Pointing `build-test` at `vars.CI_RUNNER` turns tests red, because they assert on host semantics the org's lean image does not give. Measured on that runner, with unmodified test sources:

- Plus `scope_teardown_kills_a_background_grandchild`, which hangs to the 60s timeout instead of failing.
- overlayfs reports `st_blocks=2` for every file, so `disk_usage_cmd` and `fs_size` measure ~1 KiB for anything.
- no UTF-8 locale by default, so `xai-grok-sandbox`'s `fails_closed_on_non_utf8_*` hit errno 84.

Every one of those is the test doing its job. Making them pass there means weakening what they check, so the fix belongs to the runner image (an init/reaper, a real filesystem for `/tmp`). That image is the fleet's, not this repo's. Revisit the runner once it has one. Until then this job is `runs-on: ubuntu-22.04`, like every other Linux job in the workflow, which is what `master` builds green on.

## Settings apply at runtime

[docs/settings-apply-at-runtime.md](docs/settings-apply-at-runtime.md) holds this section. No Settings row needs a restart. The pager applies its own rows, the config watcher reloads the agent's, and a tool parameter rebuilds the agent of a running session.

## Split-and-tee notes (experimental)

- `[ui].split_and_tee_commands`, default off, only for a local terminal. A running session takes a change after its turn. A `;`/`&&` bash chain runs as one ordered tool call per command. A `cd` or `export` stays in front of each later command, because no call keeps shell state. Every pipe stage is teed to `<call log>.stageN.log`, and a trailing `| tail` becomes a view over the kept output.
- `get_task_output` reads any saved log with `stage`/`head`/`tail`/`grep`, including a finished foreground call by its call id. Depth, and what refuses a split: `docs/split-and-tee.md`.

## Required-answer mode

- `[ui].required_answer`, default on, Settings › "Required answer". A user message that a running turn takes in (`drain_pending_interjections`) and that asks a question owes an answer (`acp_session_impl/required_answer.rs`). A prompt that starts a turn owes none.
- While the answer is owed, `execute_tool_calls_with_chains` fails every call and runs none. A reply with text and no tool call is the answer. The turn loop then sends `RESUME_WORK_REMINDER` and makes another request. The answer does not end the turn. A question that arrives after the model's last reply gets its answer and no order to continue.
- `asks_question` reads a sentence that ends with `?`, or with `/` when its last clause starts like a question. It skips code spans, fenced blocks and `>` quotes, so a query string, a path and a ternary do not count. The shell reads the setting through a cache keyed on the `config.json` mtime, so a change reaches a running session.

## Structured-todo notes

[docs/todo-structure-notes.md](docs/todo-structure-notes.md) holds this section. A call that changes something needs a todo item in progress. An item can wait for other items and is drawn under them. No call waits while a top-level item is still pending. `[ui].todo_structure` turns the rules off.

## Todo-stop-gate notes

[docs/todo-stop-gate-notes.md](docs/todo-stop-gate-notes.md) holds this section.

## `send_message` notes

[docs/send-message-notes.md](docs/send-message-notes.md) holds this section.

## Peer-messaging notes

[docs/peer-messaging-notes.md](docs/peer-messaging-notes.md) holds this section. Sessions on one machine send each other direct messages and share a message board, and `send_message` takes several recipients with a value set for each. `/board` is the user's view of the board. The user writes on it as the user. `[ui].peer_messaging` turns it off. A subagent and a sandboxed process do not join.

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

[docs/stream-interruption-retry-notes.md](docs/stream-interruption-retry-notes.md) holds this section.

## Output-rate floor notes

[docs/output-rate-floor-notes.md](docs/output-rate-floor-notes.md) holds this section.

## `/fork` and running subagents

[docs/fork-and-running-subagents.md](docs/fork-and-running-subagents.md) holds this section.

## Reasoning-effort support gate notes

[docs/reasoning-effort-support-gate-notes.md](docs/reasoning-effort-support-gate-notes.md) holds this section.

## Model-request parallelism cap

[docs/model-request-parallelism-cap.md](docs/model-request-parallelism-cap.md) holds this section.

## Request-priority notes

[docs/request-priority-notes.md](docs/request-priority-notes.md) holds this section: the service tier of the main session and of background work.

## Workflow agent-concurrency notes

- `WorkflowHostParams.agent_slots` is a semaphore owned by `WorkflowManager` and shared by every run it launches (`session/workflow/manager.rs`), not one fresh semaphore per run. Up to `WORKFLOW_MAX_ACTIVE_RUNS_PER_SESSION` runs can be active at once. A per-run semaphore will let total live agent-spawned LLM requests scale with active run count instead of staying under the configured cap (`GROK_WORKFLOW_MAX_CONCURRENT_AGENTS` / `workflow_max_concurrent_agents`). The knob operators lower to stay under a hard per-host concurrent-request limit.

## No paywall

- This build never shows a subscription gate. The shell's `settings_allow_access` is always true, so a remote `allow_access = false` blocks nothing and the auth meta carries no gate.
- The pager's `impose_gate` logs a gate and drops it, and `apply_auth_meta` clears one that an older shell sent. `settings_that_deny_access_show_no_paywall` runs the real pager against settings that deny access.

## Endpoint allowlist notes

[docs/endpoint-allowlist-notes.md](docs/endpoint-allowlist-notes.md) holds this section.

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
