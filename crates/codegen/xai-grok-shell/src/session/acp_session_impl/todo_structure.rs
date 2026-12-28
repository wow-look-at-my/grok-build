//! Structured todos: a call that changes something needs a todo item in progress, and no call waits while a startable item is not in progress.

use super::*;
use xai_grok_tools::implementations::grok_build::todo::{
    TodoState, TodoWriteInput, project_todo_write,
};
use xai_grok_tools::types::tool::ToolKind;

/// A call that ends inside this time is not a wait.
pub(super) const WAIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The most startable items a message lists by name.
const LISTED_ITEMS_MAX: usize = 8;
/// The most of an item's text a message quotes.
const LISTED_ITEM_MAX_CHARS: usize = 160;

/// What a call does, for the in-progress rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CallEffect {
    /// The call reads, asks the user, or manages the session's own list and background work.
    Reads,
    Changes,
}

/// The subagent type that only reads.
const READ_ONLY_SUBAGENT_TYPE: &str = "explore";

/// Classify a call. `args` holds the canonical parameter names.
pub(super) fn call_effect(
    kind: Option<ToolKind>,
    is_mcp: bool,
    args: &serde_json::Value,
) -> CallEffect {
    // No MCP server tells this client which of its tools only read.
    if is_mcp {
        return CallEffect::Changes;
    }
    let Some(kind) = kind else {
        return CallEffect::Changes;
    };
    match kind {
        ToolKind::Read
        | ToolKind::ListDir
        | ToolKind::Search
        | ToolKind::Lsp
        | ToolKind::WebSearch
        | ToolKind::WebFetch
        | ToolKind::List
        | ToolKind::MemorySearch
        | ToolKind::MemoryGet
        | ToolKind::Ci
        | ToolKind::Git
        | ToolKind::CodeNav
        | ToolKind::EnterPlan
        | ToolKind::ExitPlan
        | ToolKind::AskUser
        | ToolKind::Plan
        | ToolKind::BackgroundTaskAction
        | ToolKind::KillTaskAction
        | ToolKind::Skill
        | ToolKind::SearchTool
        | ToolKind::ActiveAgentMessage
        | ToolKind::SendMessage
        | ToolKind::Feedback => CallEffect::Reads,
        ToolKind::Execute => {
            let read_only = args
                .get("command")
                .and_then(serde_json::Value::as_str)
                .is_some_and(xai_grok_workspace::permission::bash_script_is_read_only);
            if read_only {
                CallEffect::Reads
            } else {
                CallEffect::Changes
            }
        }
        ToolKind::Task => {
            let read_only = args
                .get("subagent_type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|subagent_type| subagent_type == READ_ONLY_SUBAGENT_TYPE);
            if read_only {
                CallEffect::Reads
            } else {
                CallEffect::Changes
            }
        }
        ToolKind::Edit
        | ToolKind::Delete
        | ToolKind::Write
        | ToolKind::Move
        | ToolKind::ImageGen
        | ToolKind::VideoGen
        | ToolKind::ImageToVideo
        | ToolKind::ReferenceToVideo
        | ToolKind::DeployApp
        | ToolKind::InitOrUpdateApp
        | ToolKind::UseTool
        | ToolKind::Monitor
        | ToolKind::Workflow
        | ToolKind::Other => CallEffect::Changes,
    }
}

/// The failure text for a call that changes something while no item is in progress.
pub(super) fn no_item_in_progress_failure(todo_tool: &str, state: &TodoState) -> String {
    format!(
        "Not run. This call changes something, and no todo item is in progress. \
         Call {todo_tool} first: add an item for this work with status in_progress, or set an \
         item that is on the list to in_progress. Then send this call again. \
         A call that only reads runs with no item in progress.\n\nThe todo list now:\n{}",
        todo_list_echo(state)
    )
}

fn todo_list_echo(state: &TodoState) -> String {
    if state.is_empty() {
        return "(empty)".to_string();
    }
    let mut out = String::new();
    for (id, item) in state.todo_items_with_ids() {
        if item.archived || item.status.is_finished() {
            continue;
        }
        let pad = "  ".repeat(usize::from(item.indent));
        out.push_str(&format!(
            "{pad}- {} {id}: {}\n",
            item.status.tag(),
            quoted_item_text(&item.content)
        ));
    }
    if out.is_empty() {
        return "(every item is finished)".to_string();
    }
    out
}

fn quoted_item_text(content: &str) -> String {
    let first = content.lines().next().unwrap_or("").trim();
    let mut text: String = first.chars().take(LISTED_ITEM_MAX_CHARS).collect();
    if text.len() < content.trim().len() {
        text.push('…');
    }
    text
}

/// The startable items that are not in progress, as the lines a message lists. Empty when there is none.
pub(super) fn idle_startable_lines(state: &TodoState) -> Vec<String> {
    state
        .idle_startable()
        .into_iter()
        .map(|(id, item)| format!("- {id}: {}", quoted_item_text(&item.content)))
        .collect()
}

/// Tells the model why it cannot wait, and both ways to put the list right.
pub(super) fn idle_items_directive(lines: &[String], todo_tool: &str, task_tool: &str) -> String {
    let mut listed = lines
        .iter()
        .take(LISTED_ITEMS_MAX)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > LISTED_ITEMS_MAX {
        listed.push_str(&format!("\n- and {} more", lines.len() - LISTED_ITEMS_MAX));
    }
    format!(
        "You cannot wait while a top-level todo item is not in progress. \
         These items can start now and are still pending:\n{listed}\n\n\
         Do one of these for each of them, now:\n\
         (a) The item cannot start yet. Call {todo_tool} and give it a dependsOn that names the \
         item it waits for. It then sits under that item, and it stops counting.\n\
         (b) The item can run in parallel. Set it to in_progress with {todo_tool}, and start a \
         background subagent for it with {task_tool}."
    )
}

/// The result of a call that moved to the background because a startable item was idle.
pub(super) fn backgrounded_for_idle_items(what: &str, directive: &str) -> String {
    format!(
        "{what} was moved to the background. It keeps running, and its result arrives as a \
         message when it finishes.\n\n{directive}"
    )
}

/// The turn-end feedback: the model ended its turn to wait on background work while an item could start.
pub(super) fn idle_items_stop_feedback(waiting_on: &str, directive: &str) -> String {
    format!(
        "You ended your turn while {waiting_on} still runs. That is a wait.\n\n{directive}\n\n\
         End the turn again once no top-level item is pending."
    )
}

/// Opens the rules reminder. A conversation that holds this line was told the rules.
pub(super) const RULES_MARKER: &str = "Structured todos are on for this session.";

/// The rules, told to the model before its first call so that the call is not a refused one.
pub(super) fn rules_reminder(todo_tool: &str) -> String {
    format!(
        "{RULES_MARKER}\n\
         - A call that changes something fails while no todo item is in_progress: an edit, a \
         command that does more than read, an MCP call, a subagent that is not `explore`. \
         Start an item with {todo_tool} first. A call that only reads always runs.\n\
         - A top-level item is one that can start now. While one is still pending, a call that \
         runs longer than a moment moves to the background, and you cannot end the turn to wait \
         on background work. Give that item a dependsOn that names the item it waits for, or \
         set it to in_progress and start a background subagent for it.\n\
         - Finishing an item does not finish the items that wait for it. It makes them top-level."
    )
}

/// The list as the `todo_write` calls of one response would leave it.
pub(super) fn project_todo_writes<'a>(
    state: &TodoState,
    todo_write_args: impl IntoIterator<Item = &'a serde_json::Value>,
) -> TodoState {
    let mut projected = state.clone();
    for args in todo_write_args {
        let Ok(input) = serde_json::from_value::<TodoWriteInput>(args.clone()) else {
            continue;
        };
        if let Some(next) = project_todo_write(&projected, &input) {
            projected = next;
        }
    }
    projected
}

impl SessionActor {
    /// Whether the structured-todo rules apply to this session now.
    /// A subagent works under the item of the session that started it. A session with no todo tool has no list.
    pub(super) fn todo_structure_applies(&self) -> bool {
        if self.startup_hints.is_subagent || self.plan_mode.lock().is_active() {
            return false;
        }
        let agent = self.agent.borrow();
        agent.reminder_policy().todo_structure
            && agent
                .tool_bridge()
                .toolset()
                .tool_name_for_kind(ToolKind::Plan)
                .is_some()
    }

    /// Tell the model the rules, unless the conversation already holds them. A compaction drops them, and the next turn tells them again.
    pub(super) async fn maybe_inject_todo_structure_rules(&self) {
        if !self.todo_structure_applies() {
            return;
        }
        let told = self
            .chat_state_handle
            .get_conversation()
            .await
            .iter()
            .any(|item| {
                matches!(
                    item,
                    ConversationItem::User(user)
                        if user.synthetic_reason == crate::sampling::SyntheticReason::SystemReminder
                ) && item.text_content().contains(RULES_MARKER)
            });
        if told {
            return;
        }
        self.push_system_reminder(&rules_reminder(
            &self.tool_name_for_kind_or(ToolKind::Plan, "todo_write"),
        ));
    }

    fn tool_name_for_kind_or(&self, kind: ToolKind, fallback: &str) -> String {
        self.agent
            .borrow()
            .tool_bridge()
            .toolset()
            .tool_name_for_kind(kind)
            .unwrap_or_else(|| fallback.to_string())
    }

    async fn live_todo_state(&self) -> TodoState {
        use xai_grok_tools::types::resources::State;
        self.tool_bridge_handle()
            .read_resource::<State<TodoState>>()
            .await
            .map(|state| state.0)
            .unwrap_or_default()
    }

    /// The canonical arguments of a call, and whether the call is a `todo_write`.
    fn structure_call_facts(
        &self,
        tool_name: &str,
        raw_arguments: &str,
    ) -> (CallEffect, bool, serde_json::Value) {
        let agent = self.agent.borrow();
        let bridge = agent.tool_bridge();
        let kind = bridge.tool_kind(tool_name);
        let is_mcp = super::tool_calls::is_mcp_tool_call(bridge.tool_namespace(tool_name), None);
        let parsed = serde_json::from_str::<serde_json::Value>(raw_arguments)
            .unwrap_or(serde_json::Value::Null);
        let args = bridge.toolset().remap_params(tool_name, parsed);
        let effect = call_effect(kind, is_mcp, &args);
        (effect, kind == Some(ToolKind::Plan), args)
    }

    /// Fail each call that changes something while no todo item is in progress. Returns the calls that still run.
    /// A `todo_write` in the same response counts: the list is read as that call would leave it.
    pub(super) async fn fail_calls_without_item_in_progress(
        &self,
        tool_calls: Vec<crate::sampling::types::ToolCallResponse>,
    ) -> Result<Vec<crate::sampling::types::ToolCallResponse>, acp::Error> {
        if !self.todo_structure_applies() {
            return Ok(tool_calls);
        }
        let facts: Vec<(CallEffect, bool, serde_json::Value)> = tool_calls
            .iter()
            .map(|call| self.structure_call_facts(&call.function.name, &call.function.arguments))
            .collect();
        if !facts
            .iter()
            .any(|(effect, _, _)| *effect == CallEffect::Changes)
        {
            return Ok(tool_calls);
        }
        let state = self.live_todo_state().await;
        let projected = project_todo_writes(
            &state,
            facts
                .iter()
                .filter(|(_, is_todo_write, _)| *is_todo_write)
                .map(|(_, _, args)| args),
        );
        if projected.has_in_progress() {
            return Ok(tool_calls);
        }
        let failure = no_item_in_progress_failure(
            &self.tool_name_for_kind_or(ToolKind::Plan, "todo_write"),
            &projected,
        );
        let mut run = Vec::with_capacity(tool_calls.len());
        let mut failed = 0usize;
        for (call, (effect, _, _)) in tool_calls.into_iter().zip(facts) {
            if effect == CallEffect::Reads {
                run.push(call);
                continue;
            }
            failed += 1;
            // The client needs the call registered before it can show the failure.
            let tool_call_id = acp::ToolCallId::new(std::sync::Arc::from(call.id.clone()));
            let raw_input =
                serde_json::from_str::<serde_json::Value>(&call.function.arguments).ok();
            self.send_update(
                acp::SessionUpdate::ToolCall(
                    acp::ToolCall::new(tool_call_id.clone(), call.function.name.clone())
                        .kind(acp::ToolKind::Other)
                        .status(acp::ToolCallStatus::Pending)
                        .raw_input(raw_input)
                        .meta(self.stamp_tool_meta(None, &call.function.name, None)),
                ),
                None,
            )
            .await;
            self.handle_tool_not_executed(&call.id, &tool_call_id, failure.clone())
                .await?;
        }
        xai_grok_telemetry::unified_log::info(
            "shell.todo_structure.tool_calls_failed",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({ "tool_calls": failed })),
        );
        Ok(run)
    }

    /// The directive for the calls of one batch when a startable item is not in progress, else `None`.
    /// `todo_write_args` are the canonical arguments of the batch's own `todo_write` calls.
    pub(super) async fn idle_items_directive_for_batch<'a>(
        &self,
        todo_write_args: impl IntoIterator<Item = &'a serde_json::Value>,
    ) -> Option<String> {
        if !self.todo_structure_applies() {
            return None;
        }
        let state = self.live_todo_state().await;
        let lines = idle_startable_lines(&project_todo_writes(&state, todo_write_args));
        if lines.is_empty() {
            return None;
        }
        Some(idle_items_directive(
            &lines,
            &self.tool_name_for_kind_or(ToolKind::Plan, "todo_write"),
            &self.tool_name_for_kind_or(ToolKind::Task, "task"),
        ))
    }

    /// The turn-end feedback when the model stops to wait on background work while an item can start, else `None`.
    pub(super) async fn idle_items_stop_gate_feedback(
        &self,
        continuations_this_turn: u32,
    ) -> Option<String> {
        if continuations_this_turn >= super::stop_gate::MAX_STOP_HOOK_CONTINUATIONS_PER_TURN
            || !self.todo_structure_applies()
        {
            return None;
        }
        let live = self.live_background_work().await;
        if live.is_empty() {
            return None;
        }
        // With no item in progress the model does not wait on its work. It stops, and the todo stop gate judges that.
        if !self.live_todo_state().await.has_in_progress() {
            return None;
        }
        let directive = self
            .idle_items_directive_for_batch(std::iter::empty())
            .await?;
        xai_grok_telemetry::unified_log::info(
            "shell.todo_structure.stop_blocked",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({ "continuations": continuations_this_turn })),
        );
        Some(idle_items_stop_feedback(&live.describe(), &directive))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xai_grok_tools::implementations::grok_build::todo::TodoStatus;

    fn state_after(writes: &[serde_json::Value]) -> TodoState {
        project_todo_writes(&TodoState::default(), writes)
    }

    #[test]
    fn a_call_that_reads_or_keeps_the_list_needs_no_item() {
        let none = json!({});
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::ListDir,
            ToolKind::WebFetch,
            ToolKind::Plan,
            ToolKind::AskUser,
            ToolKind::BackgroundTaskAction,
            ToolKind::KillTaskAction,
        ] {
            assert_eq!(
                call_effect(Some(kind), false, &none),
                CallEffect::Reads,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_call_that_writes_runs_code_or_reaches_an_mcp_server_needs_an_item() {
        let none = json!({});
        for kind in [
            ToolKind::Edit,
            ToolKind::Write,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Workflow,
            ToolKind::UseTool,
            ToolKind::Other,
        ] {
            assert_eq!(
                call_effect(Some(kind), false, &none),
                CallEffect::Changes,
                "{kind:?}"
            );
        }
        assert_eq!(
            call_effect(Some(ToolKind::Read), true, &none),
            CallEffect::Changes,
            "an MCP tool"
        );
        assert_eq!(call_effect(None, false, &none), CallEffect::Changes);
    }

    #[test]
    fn a_shell_command_is_judged_by_what_it_runs() {
        let effect = |command: &str| {
            call_effect(
                Some(ToolKind::Execute),
                false,
                &json!({ "command": command }),
            )
        };
        assert_eq!(effect("git status && ls -la"), CallEffect::Reads);
        assert_eq!(effect("rg -n TODO src | head -5"), CallEffect::Reads);
        assert_eq!(effect("cargo test"), CallEffect::Changes);
        assert_eq!(effect("ls && rm -rf build"), CallEffect::Changes);
        assert_eq!(effect("echo hi > notes.txt"), CallEffect::Changes);
        assert_eq!(
            call_effect(Some(ToolKind::Execute), false, &json!({})),
            CallEffect::Changes,
            "a call with no command"
        );
    }

    #[test]
    fn a_subagent_needs_an_item_unless_it_only_explores() {
        let effect = |args: serde_json::Value| call_effect(Some(ToolKind::Task), false, &args);
        assert_eq!(
            effect(json!({ "subagent_type": "explore", "prompt": "find it" })),
            CallEffect::Reads
        );
        assert_eq!(
            effect(json!({ "subagent_type": "general-purpose", "prompt": "fix it" })),
            CallEffect::Changes
        );
        assert_eq!(effect(json!({ "prompt": "fix it" })), CallEffect::Changes);
    }

    #[test]
    fn a_todo_write_in_the_same_response_counts() {
        let state = state_after(&[json!({
            "todos": [{ "id": "a", "content": "Build the parser", "status": "in_progress" }]
        })]);
        assert!(state.has_in_progress());

        // A write the tool would refuse changes nothing.
        let refused = state_after(&[json!({
            "todos": [{ "id": "a", "content": "x", "status": "in_progress", "dependsOn": ["nope"] }]
        })]);
        assert!(!refused.has_in_progress());
        assert!(refused.is_empty());
    }

    #[test]
    fn only_a_pending_item_with_nothing_to_wait_for_is_idle() {
        let state = state_after(&[json!({
            "todos": [
                { "id": "build", "content": "Build the parser", "status": "in_progress" },
                { "id": "wire", "content": "Wire it into the CLI", "dependsOn": ["build"] },
                { "id": "changelog", "content": "Update the changelog" },
                { "id": "old", "content": "Done before", "status": "completed" }
            ]
        })]);
        assert_eq!(
            idle_startable_lines(&state),
            ["- changelog: Update the changelog"]
        );

        // The item under `build` starts to count when `build` is finished.
        let state = project_todo_writes(
            &state,
            &[json!({ "todos": [
                { "id": "build", "status": "completed" },
                { "id": "changelog", "status": "in_progress" }
            ] })],
        );
        assert_eq!(
            state.item(&"wire".to_string()).unwrap().status,
            TodoStatus::Pending
        );
        assert_eq!(
            idle_startable_lines(&state),
            ["- wire: Wire it into the CLI"]
        );
    }

    #[test]
    fn the_directive_names_the_items_and_both_ways_out() {
        let directive = idle_items_directive(
            &["- changelog: Update the changelog".to_string()],
            "todo_write",
            "task",
        );
        assert!(
            directive.contains("- changelog: Update the changelog"),
            "{directive}"
        );
        assert!(directive.contains("dependsOn"), "{directive}");
        assert!(directive.contains("background subagent"), "{directive}");
    }

    #[test]
    fn the_refusal_shows_the_open_list_and_how_to_start_an_item() {
        let state = state_after(&[json!({
            "todos": [
                { "id": "build", "content": "Build the parser" },
                { "id": "old", "content": "Done before", "status": "completed" }
            ]
        })]);
        let failure = no_item_in_progress_failure("todo_write", &state);
        assert!(failure.contains("no todo item is in progress"), "{failure}");
        assert!(
            failure.contains("- [pending] build: Build the parser"),
            "{failure}"
        );
        assert!(!failure.contains("Done before"), "{failure}");
        assert!(
            no_item_in_progress_failure("todo_write", &TodoState::default()).contains("(empty)")
        );
    }
}
