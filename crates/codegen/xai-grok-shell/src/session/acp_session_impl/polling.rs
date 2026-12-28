//! Polling is blocked: a command that sleeps to wait, and a read the model already made while nothing has changed since.

use super::todo_structure::{CallEffect, call_effect};
use super::*;
use xai_grok_tools::types::tool::ToolKind;
use xai_grok_workspace::permission::{ScriptSleep, bash_script_sleep};

/// Opens the rules reminder. A conversation that holds this line was told the rule.
pub(super) const RULES_MARKER: &str = "Polling is blocked in this session.";

const HOW_TO_WAIT: &str = "To wait for background work, end your turn. Its completion wakes you.";

/// The rule, told to the model before its first call.
pub(super) fn rules_reminder() -> String {
    format!(
        "{RULES_MARKER}\n\
         - A foreground command that sleeps fails. A background command that only sleeps fails \
         too: a timer that wakes you to look again is a poll.\n\
         - A read that you already made fails while nothing has changed since: no call of yours \
         changed anything, no background work started or ended, and no message arrived.\n\
         - {HOW_TO_WAIT} A command that must wait for a condition runs in the background, and \
         its end wakes you."
    )
}

/// Why a call is a poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Poll {
    /// A foreground command sleeps.
    SleepsInForeground,
    /// A background command only sleeps.
    Timer,
    /// The same read was made since something last changed.
    RepeatedRead,
}

impl Poll {
    pub(super) fn failure(self) -> String {
        match self {
            Self::SleepsInForeground => format!(
                "Not run. The command sleeps. A command that sleeps to wait is a poll, and \
                 polling is blocked. {HOW_TO_WAIT} A command that must wait for a condition runs \
                 in the background, and its end wakes you."
            ),
            Self::Timer => format!(
                "Not run. The command only sleeps. A timer that wakes you to look again is a \
                 poll, and polling is blocked. {HOW_TO_WAIT}"
            ),
            Self::RepeatedRead => format!(
                "Not run. You made this same call already, and nothing has changed since: no \
                 call of yours changed anything, no background work started or ended, and no \
                 message arrived. Its result is above. To ask again is a poll, and polling is \
                 blocked. {HOW_TO_WAIT}"
            ),
        }
    }
}

/// Whether a shell command is a poll by what it runs. `foreground` says the turn waits for it.
pub(super) fn command_poll(script: &str, foreground: bool) -> Option<Poll> {
    match (bash_script_sleep(script), foreground) {
        (ScriptSleep::None, _) | (ScriptSleep::BesideWork, false) => None,
        (ScriptSleep::BesideWork | ScriptSleep::Only, true) => Some(Poll::SleepsInForeground),
        (ScriptSleep::Only, false) => Some(Poll::Timer),
    }
}

/// What makes reads the same read, or `None` for a call that is never a poll. `running_tasks` are the background tasks that have not
/// ended: a snapshot of one is the same read whatever part of it the call asks for.
pub(super) fn read_key(
    kind: Option<ToolKind>,
    tool_name: &str,
    args: &serde_json::Value,
    running_tasks: &std::collections::HashSet<String>,
) -> Option<String> {
    let kind = kind?;
    match kind {
        ToolKind::BackgroundTaskAction => {
            let task_id = args.get("task_id").and_then(serde_json::Value::as_str);
            match task_id {
                Some(id) if running_tasks.contains(id) => Some(format!("snapshot of {id}")),
                _ => Some(format!("{tool_name} {args}")),
            }
        }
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
        | ToolKind::SearchTool
        | ToolKind::Execute => Some(format!("{tool_name} {args}")),
        // The rest write, ask the user, or act on the session's own list and work. A repeat of one is not a look at a state.
        ToolKind::Edit
        | ToolKind::Delete
        | ToolKind::Write
        | ToolKind::Move
        | ToolKind::Plan
        | ToolKind::KillTaskAction
        | ToolKind::Skill
        | ToolKind::Task
        | ToolKind::ActiveAgentMessage
        | ToolKind::EnterPlan
        | ToolKind::ExitPlan
        | ToolKind::AskUser
        | ToolKind::ImageGen
        | ToolKind::VideoGen
        | ToolKind::ImageToVideo
        | ToolKind::ReferenceToVideo
        | ToolKind::DeployApp
        | ToolKind::InitOrUpdateApp
        | ToolKind::UseTool
        | ToolKind::Monitor
        | ToolKind::Workflow
        | ToolKind::SendMessage
        | ToolKind::Feedback
        | ToolKind::Other => None,
    }
}

#[derive(Debug, Default)]
struct PollState {
    /// The reads made since something last changed.
    reads: std::collections::HashSet<String>,
    conversation_len: usize,
    live_background_work: usize,
}

/// Remembers the reads the model made since something last changed.
#[derive(Debug, Default)]
pub(crate) struct PollGuard(parking_lot::Mutex<PollState>);

impl PollGuard {
    /// Something changed: a call of the model changed something, or a message arrived.
    pub(crate) fn reset(&self) {
        self.0.lock().reads.clear();
    }

    /// Take in what can change without a call of the model. A shorter
    /// conversation lost results to a compaction or a rewind. A different
    /// count of live background work means that work started or ended. Either
    /// makes every read new again.
    pub(crate) fn observe(&self, conversation_len: usize, live_background_work: usize) {
        let mut state = self.0.lock();
        if conversation_len < state.conversation_len
            || live_background_work != state.live_background_work
        {
            state.reads.clear();
        }
        state.conversation_len = conversation_len;
        state.live_background_work = live_background_work;
    }

    /// Record a read. Returns false when the same read was made since something last changed.
    pub(crate) fn admit(&self, key: String) -> bool {
        self.0.lock().reads.insert(key)
    }
}

/// What the poll check needs to know about one call.
struct PollCallFacts {
    effect: CallEffect,
    kind: Option<ToolKind>,
    args: serde_json::Value,
    foreground_command: bool,
}

impl SessionActor {
    /// Whether polling is blocked in this session now. A subagent is held to it too.
    pub(super) fn polling_blocked(&self) -> bool {
        self.agent.borrow().reminder_policy().block_polling
    }

    /// Tell the model the rule, unless the conversation already holds it. A compaction drops it, and the next turn tells it again.
    pub(super) async fn maybe_inject_polling_rules(&self) {
        if !self.polling_blocked() {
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
        if !told {
            self.push_system_reminder(&rules_reminder());
        }
    }

    fn poll_call_facts(&self, tool_name: &str, raw_arguments: &str) -> PollCallFacts {
        let agent = self.agent.borrow();
        let bridge = agent.tool_bridge();
        let kind = bridge.tool_kind(tool_name);
        let is_mcp = super::tool_calls::is_mcp_tool_call(bridge.tool_namespace(tool_name), None);
        let authored = serde_json::from_str::<serde_json::Value>(raw_arguments)
            .unwrap_or(serde_json::Value::Null);
        let foreground_command = super::tool_calls::is_foreground_command_call(kind, &authored);
        let args = bridge.toolset().remap_params(tool_name, authored);
        PollCallFacts {
            effect: call_effect(kind, is_mcp, &args),
            kind,
            args,
            foreground_command,
        }
    }

    /// Fail each call that is a poll. Returns the calls that still run.
    pub(super) async fn fail_polling_calls(
        &self,
        tool_calls: Vec<crate::sampling::types::ToolCallResponse>,
    ) -> Result<Vec<crate::sampling::types::ToolCallResponse>, acp::Error> {
        if !self.polling_blocked() || tool_calls.is_empty() {
            return Ok(tool_calls);
        }
        let facts: Vec<PollCallFacts> = tool_calls
            .iter()
            .map(|call| self.poll_call_facts(&call.function.name, &call.function.arguments))
            .collect();
        let listed = self.tool_bridge_handle().list_background_tasks().await;
        let running_tasks: std::collections::HashSet<String> = listed
            .iter()
            .filter(|task| task.is_outstanding())
            .map(|task| task.task_id.clone())
            .collect();
        let live = self.live_background_work().await;
        self.poll_guard.observe(
            self.chat_state_handle.get_conversation_len().await,
            live.tasks + live.subagents + live.workflows,
        );
        // A call of this response that changes something can land before or after a read beside it. So the reads of this response are not kept.
        let changes_something = facts.iter().any(|f| f.effect == CallEffect::Changes);
        if changes_something {
            self.poll_guard.reset();
        }
        let mut run = Vec::with_capacity(tool_calls.len());
        let mut failed = 0usize;
        for (call, fact) in tool_calls.into_iter().zip(facts) {
            let poll = if fact.kind == Some(ToolKind::Execute)
                && let Some(poll) = fact
                    .args
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|script| command_poll(script, fact.foreground_command))
            {
                Some(poll)
            } else if fact.effect == CallEffect::Reads && !changes_something {
                read_key(fact.kind, &call.function.name, &fact.args, &running_tasks)
                    .filter(|key| !self.poll_guard.admit(key.clone()))
                    .map(|_| Poll::RepeatedRead)
            } else {
                None
            };
            let Some(poll) = poll else {
                run.push(call);
                continue;
            };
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
            self.handle_tool_not_executed(&call.id, &tool_call_id, poll.failure())
                .await?;
        }
        if failed > 0 {
            xai_grok_telemetry::unified_log::info(
                "shell.polling.tool_calls_failed",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({ "tool_calls": failed })),
            );
        }
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn no_tasks() -> std::collections::HashSet<String> {
        std::collections::HashSet::new()
    }

    #[test]
    fn a_foreground_command_that_sleeps_is_a_poll() {
        for script in [
            "sleep 30",
            "sleep 5 && cargo check",
            "for i in 1 2 3; do sleep 5; grep -q done log && break; done",
            "while [ ! -e done.flag ]; do sleep 1; done",
        ] {
            assert_eq!(
                command_poll(script, true),
                Some(Poll::SleepsInForeground),
                "{script}"
            );
        }
        assert_eq!(command_poll("cargo test", true), None);
        assert_eq!(command_poll("echo 'sleep 5'", true), None);
    }

    #[test]
    fn a_background_command_may_wait_for_a_condition_and_may_not_be_a_timer() {
        assert_eq!(
            command_poll("until curl -sf localhost:8080; do sleep 1; done", false),
            None,
            "its end is the event"
        );
        assert_eq!(command_poll("sleep 60", false), Some(Poll::Timer));
        assert_eq!(
            command_poll("sleep 60; echo look again", false),
            Some(Poll::Timer)
        );
    }

    #[test]
    fn the_same_read_twice_is_refused_until_something_changes() {
        let guard = PollGuard::default();
        let key = || {
            read_key(
                Some(ToolKind::Read),
                "read_file",
                &json!({ "path": "build.log" }),
                &no_tasks(),
            )
            .expect("a read has a key")
        };
        assert!(guard.admit(key()), "the first read runs");
        assert!(!guard.admit(key()), "the same read again is a poll");

        guard.reset();
        assert!(guard.admit(key()), "a change makes the read new");
    }

    #[test]
    fn a_read_with_other_arguments_is_another_read() {
        let guard = PollGuard::default();
        let read = |path: &str| {
            read_key(
                Some(ToolKind::Read),
                "read_file",
                &json!({ "path": path }),
                &no_tasks(),
            )
            .unwrap()
        };
        assert!(guard.admit(read("a.rs")));
        assert!(guard.admit(read("b.rs")));
        assert!(
            !guard.admit(read("a.rs")),
            "a look in between does not make it new"
        );
    }

    #[test]
    fn a_snapshot_of_a_running_task_is_one_read_whatever_part_it_asks_for() {
        let running: std::collections::HashSet<String> = ["bg-1".to_string()].into();
        let snapshot = |args: serde_json::Value, running: &std::collections::HashSet<String>| {
            read_key(
                Some(ToolKind::BackgroundTaskAction),
                "get_task_output",
                &args,
                running,
            )
            .unwrap()
        };
        assert_eq!(
            snapshot(json!({ "task_id": "bg-1", "tail": 5 }), &running),
            snapshot(json!({ "task_id": "bg-1", "tail": 20 }), &running)
        );
        // The output of a task that ended is final. Another part of it is another read.
        assert_ne!(
            snapshot(json!({ "task_id": "bg-1", "tail": 5 }), &no_tasks()),
            snapshot(json!({ "task_id": "bg-1", "tail": 20 }), &no_tasks())
        );
    }

    #[test]
    fn work_that_starts_or_ends_and_a_shorter_conversation_make_every_read_new() {
        let guard = PollGuard::default();
        let key = "read_file build.log".to_string();
        guard.observe(10, 1);
        assert!(guard.admit(key.clone()));
        guard.observe(12, 1);
        assert!(
            !guard.admit(key.clone()),
            "a longer conversation changes nothing"
        );

        guard.observe(14, 0);
        assert!(guard.admit(key.clone()), "the background task ended");

        guard.observe(6, 0);
        assert!(guard.admit(key), "a compaction dropped the result");
    }

    #[test]
    fn a_call_that_is_no_look_at_a_state_has_no_key() {
        for kind in [
            ToolKind::Plan,
            ToolKind::Edit,
            ToolKind::AskUser,
            ToolKind::Task,
            ToolKind::KillTaskAction,
        ] {
            assert!(
                read_key(Some(kind), "tool", &json!({}), &no_tasks()).is_none(),
                "{kind:?}"
            );
        }
        assert!(read_key(None, "tool", &json!({}), &no_tasks()).is_none());
    }
}
