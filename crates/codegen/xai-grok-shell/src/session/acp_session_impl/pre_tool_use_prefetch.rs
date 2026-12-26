//! The PreToolUse hooks of every call in one model response start together.

use xai_grok_hooks::discovery::HookRegistry;
use xai_grok_hooks::dispatcher::{PreToolUseResult, dispatch_pre_tool_use, runnable_count};
use xai_grok_hooks::event::{HookEventEnvelope, HookEventName};
use xai_grok_hooks::runner::RunContext;
use xai_grok_tools::types::ToolInput;
use xai_grok_tools::types::tool::ToolKind;

use super::SessionActor;
use super::tool_calls::is_file_backed_exit_plan_kind;
use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
use crate::sampling::types::ToolCallResponse;

/// A PreToolUse result that ran before its call's gate.
pub(crate) struct PrefetchedPreToolUse {
    call: ToolCallResponse,
    tool_name: String,
    input: serde_json::Value,
    permission_mode: Option<String>,
    result: PreToolUseResult,
}

impl SessionActor {
    /// Run the PreToolUse hooks of `calls` at the same time. Calls are prepared one by one.
    /// This is because each can ask the user for permission. A gate that ran its own hooks
    /// would make every later call wait for them.
    pub(super) async fn prefetch_pre_tool_use(&self, calls: &[ToolCallResponse]) {
        self.pre_tool_use_prefetch.borrow_mut().clear();
        // The gate of a lone call runs its own hooks.
        if calls.len() < 2 || !self.has_enabled_hooks_for(HookEventName::PreToolUse) {
            return;
        }
        let Some(registry) = self.hook_registry.borrow().clone() else {
            return;
        };
        let ctx = self.hook_run_ctx();
        let mut gates = Vec::new();
        for call in calls {
            if let Some((tool_name, input)) = self.prefetchable_hook_input(call).await {
                let envelope = self.make_pre_tool_use_envelope(&tool_name, &call.id, &input);
                gates.push((call, tool_name, input, envelope));
            }
        }
        if gates.len() < 2 {
            return;
        }

        // The pager holds one hook phase, so the whole set is one batch to it.
        let count: usize = gates
            .iter()
            .map(|(_, _, _, envelope)| runnable_count(&registry, envelope, &ctx))
            .sum();
        if count == 0 {
            return;
        }
        let event_name = HookEventName::PreToolUse.to_string();
        self.send_xai_notification_transient(XaiSessionUpdate::HookRunStarted {
            event_name: event_name.clone(),
            tool_name: None,
            prompt_id: None,
            count,
        });
        let runs = gates.into_iter().map(|(call, tool_name, input, envelope)| {
            let (registry, ctx) = (&registry, &ctx);
            async move {
                let result = dispatch_pre_tool_use(registry, &envelope, ctx).await;
                let prefetched = PrefetchedPreToolUse {
                    call: call.clone(),
                    tool_name,
                    input,
                    permission_mode: envelope.permission_mode,
                    result,
                };
                (call.id.clone(), prefetched)
            }
        });
        let done = futures::future::join_all(runs).await;
        // Each gate reports its own runs. This only ends the phase.
        self.send_xai_notification_transient(XaiSessionUpdate::HookExecution {
            event_name,
            tool_name: None,
            prompt_id: None,
            runs: Vec::new(),
        });
        self.pre_tool_use_prefetch.borrow_mut().extend(done);
    }

    /// What the hooks say about the call a gate is about to prepare.
    /// A permission mode that changed makes the result of every waiting call stale, so those
    /// hooks run again together. A gate that ran only its own would put the calls in a queue.
    pub(super) async fn pre_tool_use_result(
        &self,
        registry: &HookRegistry,
        ctx: &RunContext<'_>,
        call_id: &str,
        tool_name: &str,
        input: &serde_json::Value,
        envelope: &HookEventEnvelope,
    ) -> PreToolUseResult {
        let mode_changed = self
            .pre_tool_use_prefetch
            .borrow()
            .get(call_id)
            .is_some_and(|p| p.permission_mode != envelope.permission_mode);
        if mode_changed {
            let waiting: Vec<ToolCallResponse> = self
                .pre_tool_use_prefetch
                .borrow_mut()
                .drain()
                .map(|(_, p)| p.call)
                .collect();
            self.prefetch_pre_tool_use(&waiting).await;
        }
        match self.take_prefetched_pre_tool_use(call_id, tool_name, input, envelope) {
            Some(result) => result,
            None => dispatch_pre_tool_use(registry, envelope, ctx).await,
        }
    }

    /// The prefetched result of `call_id`, when its hooks saw what `envelope` would show them now.
    fn take_prefetched_pre_tool_use(
        &self,
        call_id: &str,
        tool_name: &str,
        input: &serde_json::Value,
        envelope: &HookEventEnvelope,
    ) -> Option<PreToolUseResult> {
        self.pre_tool_use_prefetch
            .borrow_mut()
            .remove(call_id)
            .filter(|p| {
                p.tool_name == tool_name
                    && p.input == *input
                    && p.permission_mode == envelope.permission_mode
            })
            .map(|p| p.result)
    }

    /// The tool name and input the gate of `call` will show its hooks. `None` leaves the hooks to
    /// the gate: a hook that ran early for a different input. Otherwise, none leaves for a call
    /// that never reaches its gate, would run once too often.
    async fn prefetchable_hook_input(
        &self,
        call: &ToolCallResponse,
    ) -> Option<(String, serde_json::Value)> {
        use crate::session::helpers::tool_input_parsing::normalize_empty_arguments;
        use crate::session::mcp_servers::parse_mcp_tool_name;

        let bridge = self.tool_bridge_handle();
        let (name, arguments) = (&call.function.name, &call.function.arguments);
        let kind = bridge.tool_kind(name);
        // It runs after the rest of its batch, and its hooks can read the plan those calls write.
        if is_file_backed_exit_plan_kind(kind) {
            return None;
        }
        let input: serde_json::Value =
            serde_json::from_str(normalize_empty_arguments(arguments)).ok()?;
        let parsed = if kind == Some(ToolKind::UseTool) {
            let wrapper = bridge
                .toolset()
                .parse_mcp_wrapper_json(name, arguments)
                .ok()?;
            ToolInput::UseTool(wrapper)
        } else {
            if let Some((server, _)) = parse_mcp_tool_name(name)
                && !super::mcp_server_dispatchable(&self.mcp_state, &server).await
            {
                return None;
            }
            bridge.try_parse(name, input.clone()).await.ok()?
        };
        // The gate reads the arguments out of the file.
        if matches!(&parsed, ToolInput::UseTool(wrapper) if wrapper.source_path().is_some()) {
            return None;
        }
        let tool_name = parsed
            .dispatch_target_name()
            .unwrap_or_else(|| name.clone());
        Some((tool_name, input))
    }
}
