use super::*;

impl SessionActor {
    /// Count a finished call for [`crate::session::lost_thinking`].
    pub(super) async fn record_call_thinking(&self, reasoning_tokens: Option<u32>) {
        let thinks = self
            .chat_state_handle
            .get_sampling_config()
            .await
            .is_some_and(|cfg| {
                xai_grok_sampling_types::gemini_thinking::is_gemini_model(&cfg.model)
                    && cfg.reasoning_effort != Some(xai_grok_sampling_types::ReasoningEffort::None)
            });
        self.lost_thinking
            .lock()
            .record_call(thinks, reasoning_tokens);
    }

    /// Fold the history to text when the model stopped thinking, so it has no steps without
    /// thoughts to copy. Returns true when it changed the history.
    pub(super) async fn repair_lost_thinking(&self) -> bool {
        if !self.lost_thinking.lock().is_due() || !self.history_has_signed_thoughts().await {
            return false;
        }
        let Some(silent_calls) = self.lost_thinking.lock().take_due() else {
            return false;
        };
        let report = self.handle_flatten_history().await;
        if !report.changed_anything() {
            return false;
        }
        xai_grok_telemetry::unified_log::warn(
            "shell.turn.lost_thinking_repaired",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({
                "silent_calls": silent_calls,
                "items_before": report.items_before,
                "items_after": report.items_after,
            })),
        );
        true
    }

    /// Only a signed thought can be refused. A history without one has lost nothing, and a fold
    /// would only cost its prompt cache.
    async fn history_has_signed_thoughts(&self) -> bool {
        let history = self.chat_state_handle.get_conversation().await;
        history.iter().any(|item| {
            matches!(item, ConversationItem::Reasoning(thought) if thought.encrypted_content.is_some())
        })
    }
}
