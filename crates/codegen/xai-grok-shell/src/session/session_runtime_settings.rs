//! Config-file settings that a running session reads directly from its own
//! fields rather than from the built agent. A config reload applies these.

use std::collections::HashMap;

use crate::session::long_reasoning_reminder::LongReasoningReminder;
use crate::util::config::CompactionToolChoice;
use xai_chat_state::CompactionMode;
use xai_grok_sampling_types::DoomLoopRecoveryPolicy;

/// Session-level values resolved from the config on reload.
#[derive(Clone, Debug)]
pub(crate) struct SessionRuntimeSettings {
    /// Per-model auto-compact thresholds from the user config, keyed by model id.
    pub auto_compact_threshold_user_per_model: HashMap<String, u8>,
    /// The user `session.auto_compact_threshold_percent`.
    pub auto_compact_threshold_user_global: Option<u8>,
    /// The remote settings global auto-compact threshold.
    pub auto_compact_threshold_remote_global: Option<u8>,
    pub goal_enabled: bool,
    pub goal_classifier_enabled: bool,
    pub goal_planner_enabled: bool,
    pub goal_summary_enabled: bool,
    pub goal_use_current_model_only: bool,
    pub goal_verifier_skeptic_count: u32,
    pub goal_classifier_max_runs: u32,
    pub goal_strategist_every: u32,
    pub goal_reverify_after: u32,
    pub background_workflows_enabled: bool,
    pub turn_summary_enabled: bool,
    pub title_refresh_enabled: bool,
    pub compaction_mode: CompactionMode,
    pub compaction_verbatim_input: bool,
    pub compaction_tool_choice: CompactionToolChoice,
    pub long_reasoning_reminder: LongReasoningReminder,
    pub doom_loop_recovery: Option<DoomLoopRecoveryPolicy>,
    pub transient_retry_enabled: bool,
}
