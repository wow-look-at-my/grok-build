#[derive(Debug, Clone)]
pub struct CompactionPolicy {
    /// Auto-compaction triggers when this percentage of the context window is used.
    pub auto_compact_threshold_percent: u32,

    /// Whether to run a memory flush turn before each compaction.
    /// When enabled, the session actor asks the model to summarize important information from the conversation before it's compacted.
    /// Requires the memory system to be enabled.
    pub memory_flush_enabled: bool,

    /// Per-compaction wall-clock budget (seconds); a generation exceeding it is cut and retried.
    /// This is the backstop for runaway reasoning that token limits miss.
    pub wall_clock_budget_secs: u64,

    /// Two-pass compaction: when usage approaches the threshold, the earlier history is speculatively summarized in the background (pass 1).
    /// At compaction, that note and the recent tail are summarized together (pass 2).
    /// Resolved from the `two_pass_compaction` config flag at session build and at each config reload;`false` keeps the legacy single-pass path.
    pub two_pass_enabled: bool,

    /// Compact at the first turn after a model change that strands thinking, whatever the context use.
    pub compact_on_model_switch: bool,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            auto_compact_threshold_percent: 85,
            memory_flush_enabled: false,
            wall_clock_budget_secs: 300,
            two_pass_enabled: false,
            compact_on_model_switch: false,
        }
    }
}
