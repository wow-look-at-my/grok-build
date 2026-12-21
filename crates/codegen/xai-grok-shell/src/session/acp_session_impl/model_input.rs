// model_input.rs holds the model input code.

use super::*;
use xai_grok_sampling_types::SyntheticReason;

impl SessionActor {
    /// Push a user-role item the shell wrote, and show it in the scrollback.
    pub(super) fn push_model_input(&self, item: ConversationItem) {
        self.announce_model_input(&item);
        self.chat_state_handle.push_user_message(item);
    }

    /// Show `item` in the scrollback and store the row in `updates.jsonl`, so a resume replays it.
    /// A message too long to show whole on the collapsed row also gets a one-line summary.
    pub(super) fn announce_model_input(&self, item: &ConversationItem) {
        let Some(mut update) = model_input_update(item) else {
            return;
        };
        let summary_job = self.model_input_summary_job(&mut update);
        self.send_scrollback_row(update);
        if let Some((id, source, text)) = summary_job {
            self.spawn_model_input_summary(id, source, text);
        }
    }

    /// Give `update` an id and return the summary to write for it, or `None` when it needs none.
    /// A subagent's rows are not drawn, and a hidden row shows nothing, so neither gets one.
    fn model_input_summary_job(
        &self,
        update: &mut XaiSessionUpdate,
    ) -> Option<(String, String, String)> {
        use crate::session::helpers::model_input_summary::summarizable_model_input;
        let XaiSessionUpdate::ModelInput { source, text, id } = update else {
            return None;
        };
        if self.startup_hints.is_subagent || !crate::util::config::model_input_summaries_wanted() {
            return None;
        }
        let input = summarizable_model_input(text)?;
        let new_id = uuid::Uuid::new_v4().to_string();
        *id = Some(new_id.clone());
        Some((new_id, source.clone(), input))
    }

    /// Write the summary for the row `id` on the summarization model, then send it.
    fn spawn_model_input_summary(&self, id: String, source: String, text: String) {
        let Some(actor) = self.weak_self.upgrade() else {
            tracing::error!(
                %id,
                "model input summary: the session actor is gone, so the row keeps its preview"
            );
            return;
        };
        xai_spawn::spawn_local(async move {
            let (summary, failed) = match actor.generate_model_input_summary(&source, text).await {
                Ok(summary) => (Some(summary), None),
                Err(reason) => (None, Some(reason)),
            };
            let session_cost_usd_ticks = actor.reported_session_cost_ticks().await;
            actor.send_scrollback_row(XaiSessionUpdate::ModelInputSummary {
                id,
                summary,
                failed,
                session_cost_usd_ticks,
            });
        });
    }

    /// The error is the text the client shows in place of the summary.
    async fn generate_model_input_summary(
        &self,
        source: &str,
        text: String,
    ) -> Result<String, String> {
        use crate::session::helpers::model_input_summary as helpers;
        use crate::session::helpers::thinking_summary::{
            clean_thinking_summary, summary_refusal_text,
        };
        let setup = match self.prepare_side_call("model_input_summary").await {
            Ok(setup) => setup,
            Err(e) => {
                tracing::warn!(error = %e, "model input summary: no sampling client");
                return Err(format!("no sampling client: {e}"));
            }
        };
        let reasoning_effort = self.models_manager.reasoning_effort_for(
            crate::agent::reasoning_policy::ReasoningNeed::Off,
            &setup.model,
        );
        let request = ConversationRequest {
            items: vec![ConversationItem::user(
                helpers::model_input_summary_instruction(source, &text),
            )],
            model: Some(setup.model.clone()),
            reasoning_effort: Some(reasoning_effort),
            max_output_tokens: Some(helpers::MODEL_INPUT_SUMMARY_MAX_OUTPUT_TOKENS),
            x_grok_conv_id: Some(format!("model-input-summary-{}", uuid::Uuid::new_v4())),
            x_grok_session_id: Some(self.session_info.id.to_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            ..Default::default()
        };
        let response = match super::side_call::collect_aux_call(
            &setup.client,
            &request,
            "model-input-summary",
            |e, delay| tracing::debug!(error = %e, ?delay, "model input summary: retrying"),
        )
        .await
        {
            Ok(response) => response,
            Err(e) => {
                tracing::warn!(error = %e, "model input summary: model call failed");
                return Err(format!("model call failed: {e}"));
            }
        };
        if response.stop_reason == Some(xai_grok_sampling_types::StopReason::ContentFilter) {
            tracing::warn!(model = %setup.model, "model input summary: the provider refused");
            return Err(summary_refusal_text(
                &setup.model,
                response.stop_message.as_deref(),
            ));
        }
        let summary = clean_thinking_summary(&response.assistant_text());
        if summary.is_empty() {
            tracing::warn!("model input summary: the model returned no text");
            return Err("the model returned no text".to_string());
        }
        Ok(summary)
    }

    /// Show a row for a model call the shell makes on its own between steps.
    pub(super) fn announce_side_model_call(&self, purpose: impl Into<String>) {
        self.send_scrollback_row(XaiSessionUpdate::SideModelCall {
            purpose: purpose.into(),
        });
    }

    /// Send `update` to the pager and store it in `updates.jsonl`. It needs no await, so a sync caller can use it.
    fn send_scrollback_row(&self, update: XaiSessionUpdate) {
        let notification = XaiSessionNotification {
            session_id: self.session_info.id.clone(),
            update,
            meta: Some(self.build_notification_meta()),
        };
        let _ = self
            .notifications
            .persistence_tx
            .send(PersistenceMsg::Update(
                crate::session::storage::SessionUpdate::Xai(Box::new(notification.clone())),
            ));
        let Ok(params) =
            serde_json::to_value(&notification).and_then(|v| serde_json::value::to_raw_value(&v))
        else {
            return;
        };
        self.notifications
            .gateway
            .forward_fire_and_forget(acp::ExtNotification::new(
                "example.invalid/session_notification",
                params.into(),
            ));
    }
}

/// The row for a shell-authored item, or `None` for an item the user already sees or wrote.
pub(super) fn model_input_update(item: &ConversationItem) -> Option<XaiSessionUpdate> {
    let source = model_input_source(item.synthetic_reason()?)?;
    let text = item.text_content();
    if text.trim().is_empty() {
        return None;
    }
    Some(XaiSessionUpdate::ModelInput {
        source: source.to_string(),
        text,
        id: None,
    })
}

/// The user-facing name of what wrote an item. `None` for text the user typed or already has on screen.
fn model_input_source(reason: &SyntheticReason) -> Option<&'static str> {
    Some(match reason {
        SyntheticReason::Human
        | SyntheticReason::Interjection
        | SyntheticReason::DirectBash
        | SyntheticReason::Primary
        | SyntheticReason::ProjectInstructions
        | SyntheticReason::SessionPrefix
        | SyntheticReason::GoalSetup
        | SyntheticReason::HistoryFlattened
        | SyntheticReason::CompactionMeta => return None,
        SyntheticReason::SystemReminder => "system reminder",
        SyntheticReason::LengthContinue => "output-limit continue",
        SyntheticReason::AutoContinue => "auto-continue",
        SyntheticReason::AutoRecovery => "auto-recovery",
        SyntheticReason::AgentMessage | SyntheticReason::ParentHumanMessage => "agent message",
        SyntheticReason::TaskCompleted => "background task",
        SyntheticReason::SubagentCompleted => "subagent",
        SyntheticReason::TodoAdded => "todo capture",
        SyntheticReason::NotificationDrain => "notifications",
        SyntheticReason::GoalSummary => "goal",
        SyntheticReason::GoalClassifierNudge => "goal check",
        SyntheticReason::SchedulerFired => "scheduled task",
        SyntheticReason::StopHookFeedback => "stop gate",
        SyntheticReason::WorkingDirectorySwitch => "working directory",
        SyntheticReason::Unknown => "shell",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_gate_feedback_is_shown_in_full() {
        let item = ConversationItem::stop_hook_feedback("CI is red\nfix it");
        assert_eq!(
            model_input_update(&item),
            Some(XaiSessionUpdate::ModelInput {
                source: "stop gate".into(),
                text: "CI is red\nfix it".into(),
                id: None,
            })
        );
    }

    #[test]
    fn goal_directive_is_shown() {
        let item = ConversationItem::goal_summary("keep going");
        assert!(matches!(
            model_input_update(&item),
            Some(XaiSessionUpdate::ModelInput { source, .. }) if source == "goal"
        ));
    }

    #[test]
    fn text_the_user_typed_gets_no_row() {
        assert_eq!(model_input_update(&ConversationItem::user("hi")), None);
    }

    #[test]
    fn an_empty_item_gets_no_row() {
        assert_eq!(
            model_input_update(&ConversationItem::stop_hook_feedback("  ")),
            None
        );
    }
}
