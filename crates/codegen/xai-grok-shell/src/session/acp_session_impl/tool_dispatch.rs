//! Tool dispatch helpers for `SessionActor`.
//! Covers `dispatch_tool` and its lock and display helpers, direct bash-mode execution, and tool argument parse-error formatting.

use super::*;

/// Number of output lines to show in final bash mode output summary
const BASH_MODE_FINAL_OUTPUT_LINES: usize = 10;
const BASH_MODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// How long a delivery waits for an early `!` command to end before it tells the model that the command still runs.
const USER_BASH_DELIVERY_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// How a `!` command ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum UserBashOutcome {
    Finished {
        history_output: String,
        exit_code: i32,
    },
    /// The user moved the command to the background. It still runs.
    Backgrounded,
}

/// A `!` command that started before its queue row reached the model.
pub(crate) struct UserBashRun {
    pub(crate) command: String,
    pub(crate) outcome: tokio::sync::watch::Receiver<Option<UserBashOutcome>>,
    /// The model has the notice that the command still runs.
    pub(crate) notice_sent: bool,
    /// Dropping the record of a command that still runs stops the command.
    pub(crate) task: crate::util::AbortOnDrop,
}

/// The user message that tells the model about a `!` command.
pub(crate) fn user_bash_message(command: &str, outcome: &UserBashOutcome) -> String {
    match outcome {
        UserBashOutcome::Finished {
            history_output,
            exit_code,
        } => format!(
            "I executed a terminal command: `{command}`\n\nOutput:\n```\n{history_output}\n```\n\n[exit code: {exit_code}]"
        ),
        UserBashOutcome::Backgrounded => format!(
            "I started a terminal command: `{command}`\n\nIt still runs, in the background."
        ),
    }
}

/// The user message that tells the model about a `!` command that still runs.
pub(crate) fn user_bash_running_notice(command: &str) -> String {
    format!(
        "I started a terminal command: `{command}`\n\nIt still runs. Its output follows when it ends."
    )
}

/// Phase 2: dispatch a tool call through [`WorkspaceOps::call_tool`].
///
/// Agent sessions always use local workspace ops (in-process toolset).
/// Production dispatch builds the origin itself and calls [`dispatch_observed`].
#[cfg(test)]
pub(super) async fn dispatch_tool(
    workspace_ops: &xai_grok_workspace::WorkspaceOps,
    prepared: &PreparedToolCall,
    session_id: &str,
) -> Result<ToolRunResult, xai_tool_runtime::ToolError> {
    tracing::debug!(
        tool = %prepared.tool_name,
        call_id = %prepared.tool_call_id.0,
        session = %session_id,
        mode = "local",
        "dispatch_tool"
    );
    let origin = crate::session::telemetry::model_origin(
        &prepared.invocation_id,
        session_id,
        None,
        prepared.model_id.as_deref(),
        &prepared.tool_id,
        prepared.tool_version.as_deref(),
    );
    dispatch_observed(
        workspace_ops,
        prepared,
        session_id,
        origin,
        xai_grok_tools::types::source_summary::SourceSummarySlot::new(),
    )
    .await
}

pub(super) async fn dispatch_observed(
    workspace_ops: &xai_grok_workspace::WorkspaceOps,
    prepared: &PreparedToolCall,
    session_id: &str,
    origin: xai_grok_tools::types::tool_call_origin::ToolCallOrigin,
    slot: xai_grok_tools::types::source_summary::SourceSummarySlot,
) -> Result<ToolRunResult, xai_tool_runtime::ToolError> {
    let mut ctx = xai_tool_runtime::ToolCallContext::new(
        xai_tool_protocol::ToolCallId::new(prepared.tool_call_id.0.as_ref())
            .unwrap_or_else(|_| xai_tool_protocol::ToolCallId::new_v7()),
    );
    ctx.insert(origin);
    ctx.insert(slot);
    workspace_ops
        .call_tool_with_context(
            &prepared.tool_name,
            prepared.execution_arguments().clone(),
            Some(session_id),
            ctx,
        )
        .await
}

/// First string-valued argument among `keys`, in priority order.
fn str_arg<'a>(args: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| args.get(*k)?.as_str())
}

/// Extract the workspace path that a tool call targets, to serialize concurrent same-file edits inside `execute_tool_calls`.
/// Shared with `FinalizedToolset`'s per-call write lock (`xai_grok_tools::util::lock_path`) so both dispatchers key one file identically.
pub(super) fn lock_path_for_args(args: &serde_json::Value, cwd: &Path) -> Option<String> {
    xai_grok_tools::util::lock_path::lock_path_for_args(args, cwd)
}

/// Pull the path a read/list tool targets and classify it against the store.
/// Keys span harnesses: `read_file` uses `target_file`, grep uses `path`, `list_dir` uses `target_directory`.
/// The path grammar lives in `xai_compaction_transcript`.
pub(super) fn compaction_artifact_read(
    args: &serde_json::Value,
) -> Option<xai_compaction_transcript::CompactionArtifact> {
    let path = str_arg(
        args,
        &["target_file", "file_path", "path", "target_directory"],
    )?;
    xai_compaction_transcript::classify_compaction_path(path)
}

/// Map a backend-hosted tool name to a user-facing title, ACP ToolKind, and `raw_input` JSON for display in the pager's tool call UI.
/// The `raw_input` carries metadata that the pager's `tool_call_to_block()` uses to select the correct renderer.
pub(super) fn backend_tool_display(name: &str) -> (String, acp::ToolKind, serde_json::Value) {
    match name {
        "web_search" => (
            "Web search:".to_string(),
            acp::ToolKind::Search,
            serde_json::json!({"variant": "WebSearch", "backend": true}),
        ),
        "x_search" => (
            "X search:".to_string(),
            acp::ToolKind::Search,
            serde_json::json!({"variant": "XSearch", "backend": true}),
        ),
        n => (
            n.to_string(),
            acp::ToolKind::Other,
            serde_json::json!({"backend": true}),
        ),
    }
}

/// The backend reports each call's real success or failure in the payload's `status` field.
/// A `"failed"` status becomes [`acp::ToolCallStatus::Failed`]; any other or absent status stays `Completed`.
/// Consumers, notably the headless `streaming-messages-json` `web_search_tool_result_error` branch, see the real failure instead of `Completed`.
pub(super) fn backend_tool_call_status(result: Option<&serde_json::Value>) -> acp::ToolCallStatus {
    let failed = result
        .and_then(|r| r.get("status"))
        .and_then(serde_json::Value::as_str)
        == Some("failed");
    if failed {
        acp::ToolCallStatus::Failed
    } else {
        acp::ToolCallStatus::Completed
    }
}

/// Expose the resolved model ID only when the backend actually routed elsewhere AND the catalog opted this model into checkpoint identity.
/// It checks the same `show_model_fingerprint` flag as the fingerprint itself, so one server-side setting governs both.
/// The client keeps no per-slug default.
pub(super) fn should_show_resolved_model(
    requested: &str,
    resolved: &str,
    show_checkpoint_identity: bool,
) -> bool {
    show_checkpoint_identity && requested != resolved
}

/// Resolve the shell name for the system prompt `Shell:` field.
/// Unix: basename of `$SHELL`.
/// Windows: name from the `detect_windows_shell` cascade (pwsh, then powershell.exe, then Git Bash, then cmd.exe), since `$SHELL` is absent.
pub(super) fn resolve_session_shell() -> String {
    #[cfg(unix)]
    {
        std::env::var("SHELL")
            .ok()
            .and_then(|s| {
                std::path::Path::new(&s)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| "bash".to_string())
    }

    #[cfg(not(unix))]
    {
        xai_grok_config::shell::detect_windows_shell()
            .name()
            .to_string()
    }
}

/// Key in `ToolError::details` that carries the HTTP status code.
/// Used by both error producers (image_gen, video_gen, test helpers) and the `is_auth_tool_error` classifier to avoid accidental key mismatch.
pub(crate) const HTTP_STATUS_DETAILS_KEY: &str = "status";

impl SessionActor {
    pub(super) fn extract_bash_command(prompt_blocks: &[acp::ContentBlock]) -> Option<String> {
        crate::extensions::prompt_meta::PromptBlockMeta::command_in(prompt_blocks)
    }

    /// The request environment of a bash-mode command: the session's client environment, then the session's own variables over it.
    /// This runner layers the request over the environment it inherits, so a client value replaces the leader's.
    fn bash_mode_env(&self) -> std::collections::HashMap<String, String> {
        let mut env = self
            .tool_context
            .session_id
            .as_ref()
            .and_then(|sid| crate::leader::client_env::base_env_for_session(sid.0.as_ref()))
            .map(|base| base.vars().clone())
            .unwrap_or_default();
        env.extend(
            self.tool_context
                .session_env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
        env
    }

    /// Whether a `!` command must start now, ahead of its queue row.
    /// An idle session starts the row's own turn at once, so only a busy session needs this.
    /// A send-now row cancels the running turn and runs next, and that cancel would move an early run to the background.
    pub(super) async fn starts_user_bash_early(
        &self,
        input_origin: &InputOrigin,
        prompt_blocks: &[acp::ContentBlock],
        send_now: bool,
    ) -> Option<String> {
        if send_now || !input_origin.policy().authority.is_human_intent() {
            return None;
        }
        let command = Self::extract_bash_command(prompt_blocks)?;
        state_is_busy(&*self.state.lock().await).then_some(command)
    }

    /// Start a `!` command while its queue row waits.
    /// The row keeps the command's place among the messages the model reads.
    pub(super) async fn launch_user_bash(session: &Arc<Self>, prompt_id: &str, command: String) {
        let tool_call_id = session.announce_user_bash(&command).await;
        let (outcome_tx, outcome) = tokio::sync::watch::channel(None);
        let actor = Arc::clone(session);
        let run_command = command.clone();
        let task = xai_spawn::spawn_local(async move {
            let outcome = actor.run_user_bash(tool_call_id, run_command).await;
            let _ = outcome_tx.send(Some(outcome));
        });
        session.user_bash_runs.borrow_mut().insert(
            prompt_id.to_string(),
            UserBashRun {
                command,
                outcome,
                notice_sent: false,
                task: crate::util::AbortOnDrop(task),
            },
        );
    }

    /// An edit replaces the command of a `!` row. The run of the text stops,
    /// and its result reaches nobody.
    pub(super) fn retire_user_bash_run_on_edit(&self, prompt_id: &str, new_text: &str) {
        let mut runs = self.user_bash_runs.borrow_mut();
        if runs
            .get(prompt_id)
            .is_some_and(|run| run.command != new_text)
        {
            runs.remove(prompt_id);
        }
    }

    /// Start the command of an edited `!` row, which has no run after [`Self::retire_user_bash_run_on_edit`].
    pub(super) async fn launch_edited_user_bash(session: &Arc<Self>, prompt_id: &str) {
        if session.user_bash_runs.borrow().contains_key(prompt_id) {
            return;
        }
        let command = {
            let state = session.state.lock().await;
            if state.running_prompt_id() == Some(prompt_id) {
                return;
            }
            state
                .pending_inputs
                .iter()
                .find(|item| item.prompt_id == prompt_id)
                .filter(|item| {
                    item.input_origin.policy().authority.is_human_intent() && !item.send_now
                })
                .and_then(|item| Self::extract_bash_command(&item.prompt_blocks))
        };
        if let Some(command) = command {
            Self::launch_user_bash(session, prompt_id, command).await;
        }
    }

    /// Send the execute block that shows a `!` command in the TUI.
    async fn announce_user_bash(&self, command: &str) -> acp::ToolCallId {
        let tool_call_id = acp::ToolCallId::from(format!("bash-mode-{}", uuid::Uuid::new_v4()));

        use xai_grok_tools::types::ToolInput;
        // Use the stripped command as the description so the pager shows the real command (not a generic label) while satisfying the required field
        let title_command = xai_grok_tools::util::strip_redundant_session_cd(
            command,
            self.tool_context.cwd.as_path(),
        );
        let tool_input = ToolInput::Bash(BashToolInput {
            command: command.to_string(),
            timeout: None,
            description: title_command.clone().into_owned(),
            is_background: false,
            block_until_ms: None,
        });
        // Bash mode has no model-issued wire name; resolve the toolset's execute tool by kind so the example.invalid/tool identity still stamps
        let bash_marker = serde_json::json!({"bash_mode": true}).as_object().cloned();
        let exec_wire = {
            let agent = self.agent.borrow();
            agent
                .tool_bridge()
                .toolset()
                .tool_name_for_kind(xai_grok_tools::types::tool::ToolKind::Execute)
        };
        let bash_meta = match exec_wire {
            Some(wire) => self.stamp_tool_meta(bash_marker.clone(), &wire, Some(&tool_input)),
            None => bash_marker,
        };
        self.send_update(
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(tool_call_id.clone(), format!("Execute `{title_command}`"))
                    .kind(acp::ToolKind::Execute)
                    .status(acp::ToolCallStatus::InProgress)
                    .content(Vec::new())
                    .locations(Vec::new())
                    .raw_input(serde_json::to_value(&tool_input).ok())
                    .meta(bash_meta),
            ),
            None,
        )
        .await;
        tool_call_id
    }

    /// Run a `!` command on the remote machine, through the session's own execute tool.
    async fn run_remote_bash(
        &self,
        tool_call_id: &acp::ToolCallId,
        command: &str,
    ) -> Result<TerminalRunResult, String> {
        use xai_grok_tools::types::tool::ToolKind;
        let toolset = self.agent.borrow().tool_bridge().toolset();
        let name = toolset
            .tool_name_for_kind(ToolKind::Execute)
            .ok_or("this agent has no tool that runs commands on the remote machine")?;
        let ctx = xai_tool_runtime::ToolCallContext::new(
            xai_tool_protocol::ToolCallId::new(tool_call_id.0.as_ref())
                .map_err(|e| e.to_string())?,
        );
        let args = serde_json::json!({
            "command": command,
            "description": "Run the user's command",
        });
        let session_id = self.session_id_string();
        let result = self
            .workspace_ops
            .call_tool_with_context(&name, args, Some(&session_id), ctx)
            .await
            .map_err(|e| e.to_string())?;
        match result.output {
            ToolsToolOutput::Bash(bash) => Ok(TerminalRunResult {
                combined_output: String::from_utf8_lossy(&bash.output).into_owned(),
                exit_code: Some(bash.exit_code),
                timed_out: bash.timed_out,
                signal: bash.signal,
                ..Default::default()
            }),
            // The command takes long, and the server moved it to the background.
            _ => Ok(TerminalRunResult {
                combined_output: result.prompt_text,
                exit_code: Some(0),
                ..Default::default()
            }),
        }
    }

    /// Run a `!` command to its end and close its execute block.
    async fn run_user_bash(
        &self,
        tool_call_id: acp::ToolCallId,
        command: String,
    ) -> UserBashOutcome {
        let request = TerminalRunRequest {
            tool_call_id: tool_call_id.clone(),
            command: command.clone(),
            cwd: self.tool_context.cwd.clone(),
            env: self.bash_mode_env(),
            timeout: BASH_MODE_TIMEOUT,
            output_byte_limit: 1_048_576,
            stream: true,      // Enable streaming for bash mode
            output_file: None, // No file logging for interactive bash mode
        };

        let result = match self.workspace_ops.remote() {
            Some(_) => self.run_remote_bash(&tool_call_id, &command).await,
            None => self
                .tool_context
                .terminal
                .run(request)
                .await
                .map_err(|e| e.to_string()),
        };

        let (output, exit_code, timed_out, signal) = match result {
            Ok(res) => (
                res.combined_output,
                res.exit_code.unwrap_or(-1),
                res.timed_out,
                res.signal,
            ),
            Err(e) => (format!("Error running command: {}", e), -1, false, None),
        };

        // The background task closes the block of a backgrounded command.
        if signal.as_deref() == Some("backgrounded") {
            return UserBashOutcome::Backgrounded;
        }

        // Full stdout for the TUI; prompt/history keep a last-N tail so dumps do not inflate the next turn
        let full_output = output.trim_end().to_string();
        let lines: Vec<&str> = full_output.lines().collect();
        let total_lines = lines.len();
        let history_output = if total_lines > BASH_MODE_FINAL_OUTPUT_LINES {
            let start = total_lines - BASH_MODE_FINAL_OUTPUT_LINES;
            let last_lines = lines.get(start..).unwrap_or(&[]).join("\n");
            format!("... ({} lines)\n{}", total_lines, last_lines)
        } else {
            full_output.clone()
        };

        let final_status = if exit_code == 0 && signal.is_none() {
            acp::ToolCallStatus::Completed
        } else {
            acp::ToolCallStatus::Failed
        };
        let bash_output = BashOutput {
            output_for_prompt: BashOutput::make_output_for_prompt(&history_output),
            output: full_output.as_bytes().to_vec(),
            exit_code,
            command,
            truncated: false,
            signal,
            timed_out,
            description: None,
            current_dir: self.tool_context.cwd.to_string(),
            output_file: String::new(),
            total_bytes: full_output.len(),
            output_delta: None,
            was_bare_echo: false,
        };
        self.send_update(
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                tool_call_id,
                acp::ToolCallUpdateFields::new()
                    .status(Some(final_status))
                    .raw_output(serde_json::to_value(ToolsToolOutput::Bash(bash_output)).ok()),
            )),
            None,
        )
        .await;

        UserBashOutcome::Finished {
            history_output,
            exit_code,
        }
    }

    /// Prompt ids of the early `!` commands whose outcome is known.
    pub(super) fn settled_user_bash_ids(&self) -> std::collections::HashSet<String> {
        self.user_bash_runs
            .borrow()
            .iter()
            .filter(|(_, run)| run.outcome.borrow().is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Give each of these early `!` commands a short time to end.
    /// The grace starts at the first command and covers them all, so a delivery waits once.
    pub(super) async fn await_user_bash_grace(&self, prompt_ids: &[String]) {
        let deadline = tokio::time::Instant::now() + USER_BASH_DELIVERY_GRACE;
        for prompt_id in prompt_ids {
            let Some(mut outcome) = self
                .user_bash_runs
                .borrow()
                .get(prompt_id)
                .filter(|run| !run.notice_sent)
                .map(|run| run.outcome.clone())
            else {
                continue;
            };
            let _ = tokio::time::timeout_at(deadline, outcome.wait_for(Option::is_some)).await;
        }
    }

    /// The user message that tells the model about a settled early `!` command, and removes its record.
    /// `None` when the command has no record or no outcome yet.
    pub(super) fn take_settled_user_bash_message(&self, prompt_id: &str) -> Option<String> {
        let mut runs = self.user_bash_runs.borrow_mut();
        let outcome = runs.get(prompt_id)?.outcome.borrow().clone()?;
        let run = runs.remove(prompt_id)?;
        Some(user_bash_message(&run.command, &outcome))
    }

    /// The notice for an early `!` command that still runs, one time for each command.
    pub(super) fn take_user_bash_running_notice(&self, prompt_id: &str) -> Option<String> {
        let mut runs = self.user_bash_runs.borrow_mut();
        let run = runs.get_mut(prompt_id)?;
        if run.notice_sent || run.outcome.borrow().is_some() {
            return None;
        }
        run.notice_sent = true;
        Some(user_bash_running_notice(&run.command))
    }

    /// Handle a direct bash command from bash mode.
    /// A command that started early is awaited here. Any other command runs here with streaming output.
    pub(super) async fn handle_direct_bash_command(
        &self,
        prompt_id: &str,
        command: String,
        prompt_blocks: &[acp::ContentBlock],
    ) -> PromptTurnResult {
        tracing::info!("Handling direct bash command");

        // Send user message chunks to scrollback (so the user sees their command)
        let model_id = self.current_model_id().await;
        let user_chunk_meta = serde_json::json!({ "modelId": model_id })
            .as_object()
            .cloned();
        for block in prompt_blocks.iter() {
            let update = acp::SessionUpdate::UserMessageChunk(
                acp::ContentChunk::new(block.clone()).meta(user_chunk_meta.clone()),
            );
            let notification_meta = self.build_notification_meta();
            let _ = self
                .notifications
                .persistence_tx
                .send(PersistenceMsg::Update(SessionUpdate::Acp(Box::new(
                    acp::SessionNotification::new(self.session_info.id.clone(), update)
                        .meta(notification_meta.as_object().cloned()),
                ))));
        }

        // Persist the user message for session history
        let _ = self
            .notifications
            .persistence_tx
            .send(PersistenceMsg::ContentChunk(PersistenceContentChunk::new(
                prompt_blocks.to_vec(),
            )));
        // Bash turns bypass `handle_prompt`'s commit point; the command is now in the ordered persistence stream, so a send-now may cancel this turn
        self.mark_front_message_committed().await;

        let early = self.user_bash_runs.borrow_mut().remove(prompt_id);
        // An early run keeps the command it started with, whatever a later queue edit wrote.
        let (command, outcome) = match early {
            // `run` lives to the end of this arm. A cancel of this turn drops it, and that stops the command.
            Some(mut run) => {
                let outcome = match run.outcome.wait_for(Option::is_some).await {
                    Ok(settled) => settled.clone(),
                    Err(_) => None,
                }
                .unwrap_or(UserBashOutcome::Finished {
                    history_output: "The command ended with no result.".to_string(),
                    exit_code: -1,
                });
                (run.command.clone(), outcome)
            }
            None => {
                let tool_call_id = self.announce_user_bash(&command).await;
                let outcome = self.run_user_bash(tool_call_id, command.clone()).await;
                (command, outcome)
            }
        };

        // No AgentMessageChunk summary is sent here: the execute block
        // already shows the full output, so an agent copy duplicates
        // scrollback.

        // Add to chat history as a user message only
        self.chat_state_handle
            .push_user_message(ConversationItem::user(user_bash_message(
                &command, &outcome,
            )));

        self.chat_state_handle.flush();

        let flush_error = self.flush_to_disk().await.err();
        self.disk_full_acp_error(flush_error.as_ref())?;

        let total_tokens = self.chat_state_handle.get_total_tokens().await;
        ok_end_turn(total_tokens, None)
    }
}

// ── Tool argument error formatting ─────────────────────────────────────

// `truncate_bytes` is the UTF-8-safe truncation helper from xai-grok-sampling-types

/// Maximum bytes of `raw_arguments` echoed in a parse-error tool_result.
/// The model already holds the full arguments in context, so a prefix plus the JSON error position is enough; echoing more grows every later turn.
/// A syntax error position past this limit points into truncated text, but the model still has the full arguments in context.
pub(crate) const MAX_ARGS_IN_ERROR: usize = 2_000;

/// Build the user-facing error message shown when tool arguments cannot be parsed.
/// The message is stored as a `tool_result` in the conversation history, so the model sees it on the very next turn.
/// Without the echoed original, the model would only see that empty object and have to regenerate all its work from scratch.
pub(super) fn build_tool_parse_error_message(
    function_name: &str,
    err: &xai_tool_runtime::ToolError,
    raw_arguments: &str,
) -> String {
    let mut msg = format!("Failed to parse arguments for tool `{function_name}`: {err}");

    if raw_arguments.is_empty() {
        return msg;
    }

    // Append the original arguments (capped) so the model knows what it sent.
    // Use truncate_bytes to avoid panicking on a multi-byte UTF-8 boundary.
    msg.push_str("\n\nYour original arguments:\n");
    let prefix = truncate_bytes(raw_arguments, MAX_ARGS_IN_ERROR);
    msg.push_str(prefix);
    if prefix.len() < raw_arguments.len() {
        msg.push_str("\n... (truncated)");
    }

    // If the arguments string is not valid JSON, append the exact position of the syntax error so the model can fix it directly
    // Use `IgnoredAny`: we only need the error, not a DOM
    if let Err(json_err) = serde_json::from_str::<serde::de::IgnoredAny>(raw_arguments) {
        msg.push_str(&format!(
            "\n\nNote: the arguments above contain invalid JSON — {json_err}\n\
             Please fix the syntax and retry."
        ));
    }

    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_sampling_types::rs;

    fn web_search_payload(status: rs::WebSearchToolCallStatus) -> serde_json::Value {
        // The exact serialized `web_search_call` payload the sampler forwards on `BackendToolCallCompleted` (via `serde_json::to_value(ws)`)
        serde_json::to_value(rs::WebSearchToolCall {
            action: rs::WebSearchToolCallAction::Search(rs::WebSearchActionSearch {
                query: "rust async runtime".to_string(),
                sources: None,
            }),
            id: "ws1".to_string(),
            status,
        })
        .expect("serialize web_search_call payload")
    }

    /// A backend web-search failure must map to ACP `Failed` so the headless `web_search_tool_result_error` branch is reachable in production.
    /// A completed call or an absent payload stays `Completed`.
    /// Exercises the real payload shape, not a hand-built status.
    #[test]
    fn backend_failed_web_search_maps_to_failed_status() {
        let failed = web_search_payload(rs::WebSearchToolCallStatus::Failed);
        assert_eq!(
            failed
                .pointer("/status")
                .unwrap_or(&serde_json::Value::Null),
            "failed",
            "wire field name is `status`"
        );
        assert_eq!(
            backend_tool_call_status(Some(&failed)),
            acp::ToolCallStatus::Failed
        );

        let completed = web_search_payload(rs::WebSearchToolCallStatus::Completed);
        assert_eq!(
            backend_tool_call_status(Some(&completed)),
            acp::ToolCallStatus::Completed
        );

        assert_eq!(
            backend_tool_call_status(None),
            acp::ToolCallStatus::Completed
        );
    }
}
