//! The harness model slots: every place the harness picks a model.

/// One model-choosing job in the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSlot {
    /// Stable id.
    pub id: &'static str,
    /// Settings-modal row label.
    pub label: &'static str,
    /// Settings-modal row description, and the docs one-liner.
    pub description: &'static str,
    /// Environment variable that overrides every other source.
    pub env: &'static str,
    /// Settings-modal search keywords, all lowercase.
    pub keywords: &'static [&'static str],
    /// What an unset slot falls back to.
    pub fallback: SlotFallback,
}

/// What a slot resolves to when nothing sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotFallback {
    /// The session's own model, whatever `/model` last selected.
    SessionModel,
    /// A compiled default from `default_models.json`.
    Compiled,
    /// A default the consumer owns, with its own guards.
    ConsumerDefault,
}

impl ModelSlot {
    /// The settings-modal registry key for this slot. The key is a `&'static
    /// str` because the registry stores metadata without allocating.
    pub fn setting_key(&self) -> &'static str {
        slot_setting_keys()
            .iter()
            .find(|(id, _)| *id == self.id)
            .map(|(_, key)| *key)
            .expect("every slot has a setting key")
    }

    /// Whether no turn waits for this slot's calls. They follow the background request priority.
    pub fn runs_in_background(&self) -> bool {
        matches!(
            self.id,
            "session_summary"
                | "prompt_suggestion"
                | "laziness_classifier"
                | "recap"
                | "turn_summary"
                | "thinking_summary"
                | "model_input_summary"
                | "memory_flush"
        )
    }

    /// The compiled default for this slot, or `None` when the slot
    /// inherits the session model.
    pub fn compiled_default(&self) -> Option<&'static str> {
        match self.fallback {
            SlotFallback::SessionModel | SlotFallback::ConsumerDefault => None,
            SlotFallback::Compiled => Some(match self.id {
                "web_search" => crate::default_web_search_model(),
                "image_description" => crate::default_image_description_model(),
                "session_summary" => crate::default_session_summary_model(),
                _ => crate::default_model(),
            }),
        }
    }
}

/// Every model-choosing job in the harness, in settings-modal order.
pub const HARNESS_MODEL_SLOTS: &[ModelSlot] = &[
    ModelSlot {
        id: "web_search",
        label: "Web search model",
        description: "Model that synthesizes web-search results.",
        env: "GROK_MODEL_WEB_SEARCH",
        keywords: &["web", "search", "model", "synthesis", "browse"],
        fallback: SlotFallback::Compiled,
    },
    ModelSlot {
        id: "image_description",
        label: "Image description model",
        description: "Vision model that transcribes images you paste or attach.",
        env: "GROK_MODEL_IMAGE_DESCRIPTION",
        keywords: &[
            "image",
            "vision",
            "describe",
            "picture",
            "screenshot",
            "model",
        ],
        fallback: SlotFallback::Compiled,
    },
    ModelSlot {
        id: "session_summary",
        label: "Session title model",
        description: "Model that names the session in the session list.",
        env: "GROK_MODEL_SESSION_SUMMARY",
        keywords: &["session", "summary", "title", "name", "model"],
        fallback: SlotFallback::Compiled,
    },
    ModelSlot {
        id: "prompt_suggestion",
        label: "Prompt suggestion model",
        description: "Model behind the tab-autocomplete ghost text. Keep it small and fast.",
        env: "GROK_PROMPT_SUGGESTIONS_MODEL",
        keywords: &[
            "prompt",
            "suggestion",
            "autocomplete",
            "ghost",
            "tab",
            "model",
        ],
        fallback: SlotFallback::ConsumerDefault,
    },
    ModelSlot {
        id: "permission_classifier",
        label: "Permission classifier model",
        description: "Model that approves or blocks tool calls in Auto permission mode.",
        env: "GROK_MODEL_PERMISSION_CLASSIFIER",
        keywords: &[
            "permission",
            "classifier",
            "auto",
            "approve",
            "block",
            "model",
        ],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "laziness_classifier",
        label: "Laziness classifier model",
        description: "Model that judges whether an idle turn stopped short of the task.",
        env: "GROK_MODEL_LAZINESS_CLASSIFIER",
        keywords: &["laziness", "classifier", "idle", "stop", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "compaction",
        label: "Compaction model",
        description: "Model that summarizes the conversation when the context window fills.",
        env: "GROK_MODEL_COMPACTION",
        keywords: &[
            "compaction",
            "compact",
            "summarize",
            "context",
            "window",
            "model",
        ],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "recap",
        label: "Recap model",
        description: "Model behind the \"where was I\" session recap.",
        env: "GROK_MODEL_RECAP",
        keywords: &["recap", "resume", "summary", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "turn_summary",
        label: "Turn summary model",
        description: "Model that writes the one-line summary of each finished turn.",
        env: "GROK_MODEL_TURN_SUMMARY",
        keywords: &["turn", "summary", "one-line", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "thinking_summary",
        label: "Thinking summary model",
        description: "Model that writes the short summary under a long thinking block.",
        env: "GROK_MODEL_THINKING_SUMMARY",
        keywords: &["thinking", "reasoning", "thought", "summary", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "model_input_summary",
        label: "Sent-to-the-model summary model",
        description: "Model that writes the one-line summary on a collapsed \"Sent to the model\" row.",
        env: "GROK_MODEL_MODEL_INPUT_SUMMARY",
        keywords: &["sent", "model", "input", "reminder", "summary"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "side_note",
        label: "Side note model (/btw)",
        description: "Model that handles a `/btw` side note without interrupting the turn.",
        env: "GROK_MODEL_SIDE_NOTE",
        keywords: &["btw", "side", "note", "aside", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "todo_capture",
        label: "Todo capture model (/todo)",
        description: "Model that turns a `/todo` request into todo-list items.",
        env: "GROK_MODEL_TODO_CAPTURE",
        keywords: &["todo", "capture", "task", "list", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "memory_flush",
        label: "Memory flush model",
        description: "Model that writes the session's long-term memory entries.",
        env: "GROK_MODEL_MEMORY_FLUSH",
        keywords: &["memory", "flush", "remember", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "memory_recall",
        label: "Memory recall model",
        description: "Model that decides which stored notes a prompt gets to see. \
		              Keep it small and fast: it runs before the turn.",
        env: "GROK_MODEL_MEMORY_RECALL",
        keywords: &["memory", "recall", "note", "judge", "classifier", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "goal_planner",
        label: "Goal planner model",
        description: "Model that writes the plan for a `/goal`.",
        env: "GROK_MODEL_GOAL_PLANNER",
        keywords: &["goal", "planner", "plan", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "goal_strategist",
        label: "Goal strategist model",
        description: "Model that re-reads a stalled goal and proposes a new angle.",
        env: "GROK_MODEL_GOAL_STRATEGIST",
        keywords: &["goal", "strategist", "strategy", "model"],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "goal_skeptic",
        label: "Goal skeptic model",
        description: "Model for every adversarial skeptic that verifies a goal. \
		              A slow model here slows every goal check.",
        env: "GROK_MODEL_GOAL_SKEPTIC",
        keywords: &[
            "goal",
            "skeptic",
            "verifier",
            "classifier",
            "achievement",
            "panel",
            "model",
        ],
        fallback: SlotFallback::SessionModel,
    },
    ModelSlot {
        id: "goal_summarizer",
        label: "Goal summary model",
        description: "Model that writes the closing summary when a goal completes.",
        env: "GROK_MODEL_GOAL_SUMMARIZER",
        keywords: &["goal", "summarizer", "summary", "model"],
        fallback: SlotFallback::SessionModel,
    },
];

/// The settings-modal key for each slot, as `(slot id, setting key)`. The
/// settings registry stores `&'static str` keys, so each is spelled out here
/// rather than built at run time.
pub fn slot_setting_keys() -> &'static [(&'static str, &'static str)] {
    &[
        ("web_search", "models.web_search"),
        ("image_description", "models.image_description"),
        ("session_summary", "models.session_summary"),
        ("prompt_suggestion", "models.prompt_suggestion"),
        ("permission_classifier", "models.permission_classifier"),
        ("laziness_classifier", "models.laziness_classifier"),
        ("compaction", "models.compaction"),
        ("recap", "models.recap"),
        ("turn_summary", "models.turn_summary"),
        ("thinking_summary", "models.thinking_summary"),
        ("model_input_summary", "models.model_input_summary"),
        ("side_note", "models.side_note"),
        ("todo_capture", "models.todo_capture"),
        ("memory_flush", "models.memory_flush"),
        ("memory_recall", "models.memory_recall"),
        ("goal_planner", "models.goal_planner"),
        ("goal_strategist", "models.goal_strategist"),
        ("goal_skeptic", "models.goal_skeptic"),
        ("goal_summarizer", "models.goal_summarizer"),
    ]
}

/// The slot a settings-modal key names, or `None` for any other key.
pub fn slot_for_setting_key(key: &str) -> Option<&'static ModelSlot> {
    let id = slot_setting_keys()
        .iter()
        .find(|(_, k)| *k == key)
        .map(|(id, _)| *id)?;
    slot_by_id(id)
}

/// The slot with this id.
pub fn slot_by_id(id: &str) -> Option<&'static ModelSlot> {
    HARNESS_MODEL_SLOTS.iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slot_has_a_setting_key_and_back() {
        for slot in HARNESS_MODEL_SLOTS {
            let key = slot.setting_key();
            assert_eq!(
                slot_for_setting_key(key).map(|s| s.id),
                Some(slot.id),
                "setting key {key} must round-trip to slot {}",
                slot.id
            );
        }
        assert_eq!(
            slot_setting_keys().len(),
            HARNESS_MODEL_SLOTS.len(),
            "slot_setting_keys and HARNESS_MODEL_SLOTS drifted"
        );
    }

    /// A new slot fails here until somebody says whether a turn waits for it.
    #[test]
    fn every_slot_is_named_as_awaited_or_background() {
        let ids = |background: bool| {
            HARNESS_MODEL_SLOTS
                .iter()
                .filter(|slot| slot.runs_in_background() == background)
                .map(|slot| slot.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(true),
            [
                "session_summary",
                "prompt_suggestion",
                "laziness_classifier",
                "recap",
                "turn_summary",
                "thinking_summary",
                "model_input_summary",
                "memory_flush",
            ]
        );
        assert_eq!(
            ids(false),
            [
                "web_search",
                "image_description",
                "permission_classifier",
                "compaction",
                "side_note",
                "todo_capture",
                "memory_recall",
                "goal_planner",
                "goal_strategist",
                "goal_skeptic",
                "goal_summarizer",
            ]
        );
    }

    #[test]
    fn slot_ids_and_env_vars_are_unique() {
        let mut ids: Vec<&str> = HARNESS_MODEL_SLOTS.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate slot id");

        let mut envs: Vec<&str> = HARNESS_MODEL_SLOTS.iter().map(|s| s.env).collect();
        envs.sort_unstable();
        let before = envs.len();
        envs.dedup();
        assert_eq!(before, envs.len(), "duplicate slot env var");
    }

    #[test]
    fn keywords_are_lowercase_and_non_empty() {
        for slot in HARNESS_MODEL_SLOTS {
            assert!(!slot.keywords.is_empty(), "{} has no keywords", slot.id);
            for kw in slot.keywords {
                assert!(!kw.is_empty(), "{} has an empty keyword", slot.id);
                assert_eq!(
                    *kw,
                    kw.to_lowercase(),
                    "{} keyword {kw} must be lowercase",
                    slot.id
                );
            }
        }
    }

    #[test]
    fn a_subagent_model_comes_from_its_agent_type_not_a_shared_slot() {
        assert!(slot_by_id("subagent_default").is_none());
        assert!(slot_for_setting_key("models.subagent_default").is_none());
        assert!(
            HARNESS_MODEL_SLOTS
                .iter()
                .all(|slot| slot.env != "GROK_MODEL_SUBAGENT_DEFAULT")
        );
    }

    #[test]
    fn compiled_fallback_slots_name_a_model_and_inherit_slots_do_not() {
        for slot in HARNESS_MODEL_SLOTS {
            match slot.fallback {
                SlotFallback::Compiled => assert!(
                    slot.compiled_default().is_some_and(|m| !m.is_empty()),
                    "{} claims a compiled default and has none",
                    slot.id
                ),
                SlotFallback::SessionModel | SlotFallback::ConsumerDefault => assert!(
                    slot.compiled_default().is_none(),
                    "{} falls back at the consumer and must name no compiled default",
                    slot.id
                ),
            }
        }
    }
}
