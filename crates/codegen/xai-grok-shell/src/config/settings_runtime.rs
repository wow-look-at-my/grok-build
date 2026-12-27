//! How a running agent takes a change to each row of the Settings sheet.

use super::reloader::ConfigUpdate;

/// An update the config watcher sends to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchedUpdate {
    SessionSettings,
    CompactionFeatures,
    Models,
    Memory,
    ThinkingSummaries,
    OutputRateFloor,
}

impl WatchedUpdate {
    /// Whether `update` is this update.
    pub fn matches(self, update: &ConfigUpdate) -> bool {
        matches!(
            (self, update),
            (Self::SessionSettings, ConfigUpdate::SessionSettingsChanged)
                | (
                    Self::CompactionFeatures,
                    ConfigUpdate::CompactionFeaturesChanged
                )
                | (Self::Models, ConfigUpdate::ModelsChanged)
                | (Self::Memory, ConfigUpdate::Memory(_))
                | (
                    Self::ThinkingSummaries,
                    ConfigUpdate::ThinkingSummariesChanged
                )
                | (Self::OutputRateFloor, ConfigUpdate::OutputRateFloorChanged)
        )
    }
}

/// How a running agent takes a change to one Settings row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowRuntime {
    /// The agent reads no value of the row. The pager holds the value and applies it.
    Pager,
    /// The config watcher sends each update of `updates` when the key
    /// changes.
    Watched {
        updates: &'static [WatchedUpdate],
        config: String,
    },
    /// The agent reads the key from the config on disk at each use, through
    /// `reader`.
    ReadAtUse {
        reader: &'static str,
        config: String,
    },
    /// The pager sends the value to the agent in the `method` request.
    Sent { method: &'static str },
}

/// The key prefix of a model group row. The group id follows it.
pub const MODEL_GROUP_ROW_PREFIX: &str = "models.group.";
/// The key prefix of a subagent model row. The subagent type follows it.
pub const SUBAGENT_MODEL_ROW_PREFIX: &str = "subagents.models.";

/// The static part of [`RowRuntime`], for the rows that the registry writes out one by one.
#[derive(Debug, Clone, Copy)]
enum StaticRuntime {
    Pager,
    Watched(&'static [WatchedUpdate], &'static str),
    ReadAtUse(&'static str, &'static str),
    Sent(&'static str),
}

const SESSION: &[WatchedUpdate] = &[WatchedUpdate::SessionSettings];
const COMPACTION: &[WatchedUpdate] = &[
    WatchedUpdate::CompactionFeatures,
    WatchedUpdate::SessionSettings,
];
const MODELS: &[WatchedUpdate] = &[WatchedUpdate::Models];
const MEMORY: &[WatchedUpdate] = &[WatchedUpdate::Memory];
const SUMMARIES: &[WatchedUpdate] = &[WatchedUpdate::ThinkingSummaries];
const RATE_FLOOR: &[WatchedUpdate] = &[WatchedUpdate::OutputRateFloor];

use StaticRuntime::{Pager, ReadAtUse, Sent, Watched};

/// Every value row that the registry writes out one by one. A group row holds no value and has no entry.
const STATIC_ROWS: &[(&str, StaticRuntime)] = &[
    ("compact_mode", Pager),
    ("show_timestamps", Pager),
    ("show_timeline", Pager),
    ("dashboard_preview", Pager),
    ("page_flip_on_send", Pager),
    (
        "combine_queued_prompts",
        ReadAtUse(
            "util::config::load_config",
            "[ui]\ncombine_queued_prompts = true",
        ),
    ),
    (
        "follow_up_behavior",
        ReadAtUse(
            "util::config::follow_up_steer_enabled",
            "[ui]\nfollow_up_behavior = \"steer\"",
        ),
    ),
    ("confirm_before_rewind", Pager),
    ("keep_awake", Pager),
    (
        "stop_gate_unfinished_todos",
        Watched(SESSION, "[ui]\nstop_gate_unfinished_todos = false"),
    ),
    (
        "stop_gate_ci_failing",
        Watched(SESSION, "[ui]\nstop_gate_ci_failing = false"),
    ),
    (
        "required_answer",
        ReadAtUse(
            "util::config::required_answer_enabled",
            "[ui]\nrequired_answer = false",
        ),
    ),
    (
        "peer_messaging",
        ReadAtUse(
            "util::config::peer_messaging_enabled",
            "[ui]\npeer_messaging = false",
        ),
    ),
    (
        "split_and_tee_commands",
        Watched(SESSION, "[ui]\nsplit_and_tee_commands = true"),
    ),
    (
        "min_output_tokens_per_sec",
        Watched(RATE_FLOOR, "[ui]\nmin_output_tokens_per_sec = 7"),
    ),
    (
        "output_rate_sustained_secs",
        Watched(RATE_FLOOR, "[ui]\noutput_rate_sustained_secs = 7"),
    ),
    (
        "output_rate_window_secs",
        Watched(RATE_FLOOR, "[ui]\noutput_rate_window_secs = 7"),
    ),
    (
        "output_rate_max_retries",
        Watched(RATE_FLOOR, "[ui]\noutput_rate_max_retries = 7"),
    ),
    (
        "ttft_timeout_secs",
        Watched(RATE_FLOOR, "[ui]\nttft_timeout_secs = 7"),
    ),
    (
        "request_priority",
        ReadAtUse(
            "xai_grok_sampler::request_priority(Main)",
            "[ui]\nrequest_priority = \"priority\"",
        ),
    ),
    (
        "background_request_priority",
        ReadAtUse(
            "xai_grok_sampler::request_priority(Background)",
            "[ui]\nbackground_request_priority = \"flex\"",
        ),
    ),
    ("theme", Pager),
    ("auto_dark_theme", Pager),
    ("auto_light_theme", Pager),
    ("render_mermaid", Pager),
    ("permission_mode", Sent("session/new")),
    (
        "remember_tool_approvals",
        Watched(SESSION, "[ui]\nremember_tool_approvals = false"),
    ),
    ("multiline_mode", Pager),
    (
        "default_model",
        Watched(MODELS, "[models]\ndefault = \"m\""),
    ),
    (
        "model_context_window",
        Watched(MODELS, "[model.m]\ncontext_window = 50000"),
    ),
    (
        "subagent_model_inheritance",
        Watched(SESSION, "[features]\nsubagent_model_inheritance = true"),
    ),
    ("max_thoughts_width", Pager),
    ("show_thinking_blocks", Pager),
    (
        "prompt_suggestions",
        ReadAtUse(
            "util::config::prompt_suggestions_enabled_from_disk",
            "[ui]\nprompt_suggestions = false",
        ),
    ),
    ("respect_manual_folds", Pager),
    ("group_tool_verbs", Pager),
    ("collapsed_edit_blocks", Pager),
    (
        "thinking_summaries",
        Watched(SUMMARIES, "[ui]\nthinking_summaries = false"),
    ),
    (
        "thinking_summary_history_window_secs",
        Watched(SUMMARIES, "[ui]\nthinking_summary_history_window_secs = 7"),
    ),
    (
        "thinking_summary_history_min_count",
        Watched(SUMMARIES, "[ui]\nthinking_summary_history_min_count = 7"),
    ),
    (
        "model_input_display",
        ReadAtUse(
            "util::config::model_input_summaries_wanted",
            "[ui]\nmodel_input_display = \"hidden\"",
        ),
    ),
    ("display_refresh_auto_cadence", Pager),
    ("scroll_speed", Pager),
    ("scroll_mode", Pager),
    ("scroll_lines", Pager),
    ("invert_scroll", Pager),
    ("keep_text_selection", Pager),
    ("copy_format", Pager),
    ("default_selected_permission", Pager),
    (
        "toolset.ask_user_question.timeout_enabled",
        Watched(
            SESSION,
            "[toolset.ask_user_question]\ntimeout_enabled = false",
        ),
    ),
    (
        "two_pass_compaction",
        Watched(COMPACTION, "[features]\ntwo_pass_compaction = false"),
    ),
    (
        "compact_on_model_switch",
        Watched(COMPACTION, "[features]\ncompact_on_model_switch = true"),
    ),
    (
        "session_recap",
        ReadAtUse(
            "agent::config::Config::feature_from_disk",
            "[features]\nsession_recap = false",
        ),
    ),
    (
        "memory.embedding.model",
        Watched(MEMORY, "[memory.embedding]\nmodel = \"m\""),
    ),
    ("show_tips", Pager),
    (
        "hunk_tracker_mode",
        Sent("example.invalid/hunk-tracker/set-mode"),
    ),
    ("voice_keybind_enabled", Pager),
    ("voice_capture_mode", Pager),
    ("voice_stt_language", Pager),
    ("contextual_hints.undo", Pager),
    ("contextual_hints.plan_mode", Pager),
    ("contextual_hints.image_input", Pager),
    ("contextual_hints.send_now", Pager),
    ("contextual_hints.small_screen", Pager),
    ("contextual_hints.word_select", Pager),
    ("contextual_hints.export_copy", Pager),
    ("contextual_hints.ssh_wrap", Pager),
];

/// The config-file rows the pager builds from its one inventory table.
const CONFIG_ROWS: &[(&str, StaticRuntime)] = &[
    ("cursor_blink", Pager),
    ("max_parallel_requests", Pager),
    ("mouse_reporting_toggle", Pager),
    ("cancel_subagents_on_turn_cancel", Pager),
    ("display_refresh.probe_enabled", Pager),
    ("display_refresh.floor_ms", Pager),
    ("display_refresh.ceiling_ms", Pager),
    ("display_refresh.min_hz", Pager),
    ("display_refresh.max_hz", Pager),
    ("status_line.type", Pager),
    ("status_line.command", Pager),
    ("status_line.padding", Pager),
    ("status_line.refresh_interval", Pager),
    ("dashboard.enabled", Pager),
    ("dashboard.grouping", Pager),
    ("voice.language", Pager),
    ("voice.sample_rate", Pager),
    ("voice.stt_endpointing_ms", Pager),
    ("voice.stt_interim_results", Pager),
    (
        "features.support_permission",
        Watched(SESSION, "[features]\nsupport_permission = true"),
    ),
    (
        "features.non_git_warning",
        Watched(SESSION, "[features]\nnon_git_warning = true"),
    ),
    (
        "features.managed_config",
        Watched(SESSION, "[features]\nmanaged_config = false"),
    ),
    (
        "features.title_refresh",
        Watched(SESSION, "[features]\ntitle_refresh = false"),
    ),
    (
        "features.image_gen",
        Watched(SESSION, "[features]\nimage_gen = false"),
    ),
    (
        "features.video_gen",
        Watched(SESSION, "[features]\nvideo_gen = false"),
    ),
    (
        "features.image_gen_model_override",
        Watched(SESSION, "[features]\nimage_gen_model_override = \"x\""),
    ),
    (
        "features.image_edit_model_override",
        Watched(SESSION, "[features]\nimage_edit_model_override = \"x\""),
    ),
    (
        "features.compaction_mode",
        Watched(SESSION, "[features]\ncompaction_mode = \"summary\""),
    ),
    (
        "features.compaction_detail",
        Watched(SESSION, "[features]\ncompaction_detail = \"none\""),
    ),
    (
        "features.compaction_tool_choice",
        Watched(SESSION, "[features]\ncompaction_tool_choice = \"none\""),
    ),
    (
        "features.mcp_liveness_watchers",
        Watched(SESSION, "[features]\nmcp_liveness_watchers = false"),
    ),
    (
        "features.mcp_auto_restart",
        Watched(SESSION, "[features]\nmcp_auto_restart = false"),
    ),
    (
        "features.turn_transient_retry",
        Watched(SESSION, "[features]\nturn_transient_retry = false"),
    ),
    (
        "features.mcp_push_server_status",
        Watched(SESSION, "[features]\nmcp_push_server_status = false"),
    ),
    (
        "features.mcp_recursive_config_watch",
        Watched(SESSION, "[features]\nmcp_recursive_config_watch = false"),
    ),
    (
        "features.campaigns",
        Watched(SESSION, "[features]\ncampaigns = false"),
    ),
    (
        "features.remember_mode",
        Watched(SESSION, "[features]\nremember_mode = true"),
    ),
    (
        "features.remote_fetch",
        Watched(SESSION, "[features]\nremote_fetch = false"),
    ),
    (
        "features.zdr_access_enabled",
        Watched(SESSION, "[features]\nzdr_access_enabled = true"),
    ),
    (
        "features.session_search",
        Watched(SESSION, "[features]\nsession_search = false"),
    ),
    (
        "features.lsp_tools",
        Watched(SESSION, "[features]\nlsp_tools = true"),
    ),
    (
        "features.web_fetch",
        Watched(SESSION, "[features]\nweb_fetch = true"),
    ),
    (
        "features.ask_user_question",
        Watched(SESSION, "[features]\nask_user_question = false"),
    ),
    (
        "features.voice_mode",
        Watched(SESSION, "[features]\nvoice_mode = false"),
    ),
    (
        "features.write_file",
        Watched(SESSION, "[features]\nwrite_file = false"),
    ),
    (
        "features.feedback",
        Watched(SESSION, "[features]\nfeedback = false"),
    ),
    (
        "features.feedback_trace_card",
        Watched(SESSION, "[features]\nfeedback_trace_card = true"),
    ),
    (
        "features.turn_summary",
        Watched(SESSION, "[features]\nturn_summary = false"),
    ),
    (
        "features.cancel_rewind",
        Watched(SESSION, "[features]\ncancel_rewind = false"),
    ),
    (
        "features.compaction_verbatim_input",
        Watched(SESSION, "[features]\ncompaction_verbatim_input = false"),
    ),
    (
        "features.backend_tools",
        Watched(SESSION, "[features]\nbackend_tools = false"),
    ),
    (
        "features.auto_wake",
        Watched(SESSION, "[features]\nauto_wake = false"),
    ),
    (
        "features.subagent_worktree_snapshot",
        Watched(SESSION, "[features]\nsubagent_worktree_snapshot = true"),
    ),
    (
        "features.active_agent_messages",
        Watched(SESSION, "[features]\nactive_agent_messages = true"),
    ),
    ("features.dock", Watched(SESSION, "[features]\ndock = true")),
    (
        "features.terminal_theme",
        Watched(SESSION, "[features]\nterminal_theme = true"),
    ),
    (
        "features.file_acceleration",
        Watched(SESSION, "[features]\nfile_acceleration = true"),
    ),
    (
        "file_acceleration.routes",
        Watched(SESSION, "[file_acceleration]\nroutes = \"x\""),
    ),
    (
        "tools.respect_gitignore",
        Watched(SESSION, "[tools]\nrespect_gitignore = true"),
    ),
    (
        "tools.disable_zdr_incompatible_tools",
        Watched(SESSION, "[tools]\ndisable_zdr_incompatible_tools = true"),
    ),
    (
        "tools.media_gen.max_parallel_image_gen_calls",
        Watched(
            SESSION,
            "[tools.media_gen]\nmax_parallel_image_gen_calls = 9",
        ),
    ),
    (
        "tools.media_gen.max_parallel_video_gen_calls",
        Watched(
            SESSION,
            "[tools.media_gen]\nmax_parallel_video_gen_calls = 5",
        ),
    ),
    (
        "tools.bash.timeout_secs",
        Watched(SESSION, "[toolset.bash]\ntimeout_secs = 121.5"),
    ),
    (
        "tools.bash.max_timeout_secs",
        Watched(SESSION, "[toolset.bash]\nmax_timeout_secs = 36001.5"),
    ),
    (
        "tools.bash.output_byte_limit",
        Watched(SESSION, "[toolset.bash]\noutput_byte_limit = 20001"),
    ),
    (
        "tools.bash.cmd_prefix",
        Watched(SESSION, "[toolset.bash]\ncmd_prefix = \"x\""),
    ),
    (
        "tools.bash.auto_background_on_timeout",
        Watched(
            SESSION,
            "[toolset.bash]\nauto_background_on_timeout = false",
        ),
    ),
    (
        "tools.bash.foreground_block_budget_ms",
        Watched(
            SESSION,
            "[toolset.bash]\nforeground_block_budget_ms = 15001",
        ),
    ),
    (
        "tools.bash.default_block_until_ms",
        Watched(SESSION, "[toolset.bash]\ndefault_block_until_ms = 30001"),
    ),
    (
        "tools.bash.allow_background_operator",
        Watched(SESSION, "[toolset.bash]\nallow_background_operator = false"),
    ),
    (
        "tools.bash.login_shell_capture",
        Watched(SESSION, "[toolset.bash]\nlogin_shell_capture = true"),
    ),
    (
        "tools.web_fetch.allow_local",
        Watched(SESSION, "[toolset.web_fetch]\nallow_local = true"),
    ),
    (
        "tools.ask_user_question.timeout_secs",
        Watched(SESSION, "[toolset.ask_user_question]\ntimeout_secs = 1801"),
    ),
    (
        "tools.file_toolset",
        Watched(SESSION, "[toolset]\nfile_toolset = \"hashline\""),
    ),
    (
        "tools.hashline.scheme",
        Watched(SESSION, "[toolset.hashline]\nscheme = \"content_only\""),
    ),
    (
        "tools.hashline.hash_len",
        Watched(SESSION, "[toolset.hashline]\nhash_len = 4"),
    ),
    (
        "tools.hashline.chunk_size",
        Watched(SESSION, "[toolset.hashline]\nchunk_size = 9"),
    ),
    (
        "tools.disable_web_search",
        Watched(SESSION, "disable_web_search = true"),
    ),
    (
        "tools.path_not_found_hints",
        Watched(SESSION, "path_not_found_hints = true"),
    ),
    (
        "tools.shell_environment_policy.inherit",
        Watched(SESSION, "[shell_environment_policy]\ninherit = \"core\""),
    ),
    (
        "tools.shell_environment_policy.ignore_default_excludes",
        Watched(
            SESSION,
            "[shell_environment_policy]\nignore_default_excludes = false",
        ),
    ),
    (
        "agents.selection.name",
        Watched(SESSION, "[agent]\nname = \"x\""),
    ),
    (
        "agents.selection.definition",
        Watched(SESSION, "[agent]\ndefinition = \"x\""),
    ),
    (
        "agents.selection.system_prompt_label",
        Watched(SESSION, "[agent]\nsystem_prompt_label = \"x\""),
    ),
    (
        "agents.subagents.enabled",
        Watched(SESSION, "[subagents]\nenabled = false"),
    ),
    (
        "agents.subagents.max_depth",
        Watched(SESSION, "[subagents]\nmax_depth = 2"),
    ),
    (
        "agents.subagents.max_concurrent",
        Watched(SESSION, "[subagents]\nmax_concurrent = 33"),
    ),
    (
        "agents.subagents.sampling_limit",
        Watched(SESSION, "[subagents]\nsampling_limit = 33"),
    ),
    (
        "agents.subagents.limit_behavior",
        Watched(SESSION, "[subagents]\nlimit_behavior = \"fail\""),
    ),
    (
        "agents.subagents.workflow_max_concurrent",
        Watched(SESSION, "[subagents]\nworkflow_max_concurrent = 33"),
    ),
    (
        "agents.subagents.usage_frequency",
        Watched(SESSION, "[subagents]\nusage_frequency = \"explicit-only\""),
    ),
    (
        "agents.goal.enabled",
        Watched(SESSION, "[goal]\nenabled = false"),
    ),
    (
        "agents.goal.classifier_enabled",
        Watched(SESSION, "[goal]\nclassifier_enabled = false"),
    ),
    (
        "agents.goal.planner_enabled",
        Watched(SESSION, "[goal]\nplanner_enabled = false"),
    ),
    (
        "agents.goal.summary_enabled",
        Watched(SESSION, "[goal]\nsummary_enabled = false"),
    ),
    (
        "agents.goal.use_current_model_only",
        Watched(SESSION, "[goal]\nuse_current_model_only = true"),
    ),
    (
        "agents.goal.follow_remote_role_models",
        Watched(SESSION, "[goal]\nfollow_remote_role_models = true"),
    ),
    (
        "agents.goal.verifier_count",
        Watched(SESSION, "[goal]\nverifier_count = 4"),
    ),
    (
        "agents.goal.classifier_max_runs",
        Watched(SESSION, "[goal]\nclassifier_max_runs = 11"),
    ),
    (
        "agents.goal.strategist_every",
        Watched(SESSION, "[goal]\nstrategist_every = 6"),
    ),
    (
        "agents.goal.reverify_after",
        Watched(SESSION, "[goal]\nreverify_after = 3"),
    ),
    (
        "agents.auto_mode.enabled",
        Watched(SESSION, "[auto_mode]\nenabled = false"),
    ),
    (
        "agents.auto_mode.prompt_type",
        Watched(SESSION, "[auto_mode]\nprompt_type = \"full\""),
    ),
    (
        "agents.auto_mode.classifier_model",
        Watched(SESSION, "[auto_mode]\nclassifier_model = \"x\""),
    ),
    (
        "agents.auto_mode.classify_timeout_ms",
        Watched(SESSION, "[auto_mode]\nclassify_timeout_ms = 30001"),
    ),
    (
        "agents.auto_mode.reasoning_effort",
        Watched(SESSION, "[auto_mode]\nreasoning_effort = \"none\""),
    ),
    (
        "agents.default_auto_mode",
        Watched(SESSION, "default_auto_mode = true"),
    ),
    (
        "agents.workflows.enabled",
        Watched(SESSION, "[workflows]\nenabled = false"),
    ),
    (
        "agents.prompt_suggestions.enabled",
        Watched(SESSION, "[prompt_suggestions]\nenabled = false"),
    ),
    (
        "agents.prompt_suggestions.max_output_tokens",
        Watched(SESSION, "[prompt_suggestions]\nmax_output_tokens = 65"),
    ),
    (
        "agents.prompt_suggestions.temperature",
        Watched(SESSION, "[prompt_suggestions]\ntemperature = 1.7"),
    ),
    (
        "agents.prompt_suggestions.reasoning_effort",
        Watched(SESSION, "[prompt_suggestions]\nreasoning_effort = \"none\""),
    ),
    (
        "agents.doom_loop_recovery.enabled",
        Watched(SESSION, "[doom_loop_recovery]\nenabled = false"),
    ),
    (
        "agents.doom_loop_recovery.max_threshold",
        Watched(SESSION, "[doom_loop_recovery]\nmax_threshold = 65"),
    ),
    (
        "agents.doom_loop_recovery.max_retries",
        Watched(SESSION, "[doom_loop_recovery]\nmax_retries = 3"),
    ),
    (
        "agents.doom_loop_recovery.window_tokens",
        Watched(SESSION, "[doom_loop_recovery]\nwindow_tokens = 1025"),
    ),
    (
        "agents.long_reasoning_reminder.enabled",
        Watched(SESSION, "[long_reasoning_reminder]\nenabled = true"),
    ),
    (
        "agents.long_reasoning_reminder.tokens",
        Watched(SESSION, "[long_reasoning_reminder]\ntokens = 1001"),
    ),
    (
        "agents.long_reasoning_reminder.delay",
        Watched(SESSION, "[long_reasoning_reminder]\ndelay = 2"),
    ),
    (
        "agents.output_rate_floor.window_secs",
        Watched(SESSION, "[output_rate_floor]\nwindow_secs = 11"),
    ),
    (
        "agents.output_rate_floor.max_retries",
        Watched(SESSION, "[output_rate_floor]\nmax_retries = 3"),
    ),
    (
        "agents.cursor_worker.auto_start",
        Watched(SESSION, "[cursor_worker]\nauto_start = true"),
    ),
    (
        "agents.cursor_worker.name",
        Watched(SESSION, "[cursor_worker]\nname = \"x\""),
    ),
    (
        "agents.cursor_worker.max_agents",
        Watched(SESSION, "[cursor_worker]\nmax_agents = 3"),
    ),
    (
        "agents.cursor_worker.any_repo",
        Watched(SESSION, "[cursor_worker]\nany_repo = true"),
    ),
    (
        "agents.cursor_worker.rewrite_shell_output",
        Watched(SESSION, "[cursor_worker]\nrewrite_shell_output = false"),
    ),
    (
        "models.default_reasoning_effort",
        Watched(SESSION, "[models]\ndefault_reasoning_effort = \"none\""),
    ),
    (
        "models.agent_type",
        Watched(SESSION, "[models]\nagent_type = \"x\""),
    ),
    (
        "models.temperature",
        Watched(SESSION, "[models]\ntemperature = 1.5"),
    ),
    ("models.top_p", Watched(SESSION, "[models]\ntop_p = 1.5")),
    (
        "models.max_completion_tokens",
        Watched(SESSION, "[models]\nmax_completion_tokens = 3"),
    ),
    (
        "models.max_retries",
        Watched(SESSION, "[models]\nmax_retries = 3"),
    ),
    (
        "models.rate_limit_retry_threshold",
        Watched(SESSION, "[models]\nrate_limit_retry_threshold = 3"),
    ),
    (
        "models.inference_idle_timeout_secs",
        Watched(SESSION, "[models]\ninference_idle_timeout_secs = 3"),
    ),
    (
        "models.subagent_rate_limit_max_attempts",
        Watched(SESSION, "[models]\nsubagent_rate_limit_max_attempts = 9"),
    ),
    (
        "models.stream_tool_calls",
        Watched(SESSION, "[models]\nstream_tool_calls = true"),
    ),
    (
        "models.pricing.lookup_enabled",
        Watched(SESSION, "[pricing]\nlookup_enabled = false"),
    ),
    (
        "session.auto_compact_threshold_percent",
        Watched(SESSION, "[session]\nauto_compact_threshold_percent = 86"),
    ),
    (
        "session.load_envrc",
        Watched(SESSION, "[session]\nload_envrc = false"),
    ),
    (
        "session.compaction.pruning.enabled",
        Watched(SESSION, "[compaction.pruning]\nenabled = false"),
    ),
    (
        "session.compaction.pruning.keep_last_n_turns",
        Watched(SESSION, "[compaction.pruning]\nkeep_last_n_turns = 4"),
    ),
    (
        "session.compaction.pruning.soft_trim_threshold",
        Watched(SESSION, "[compaction.pruning]\nsoft_trim_threshold = 4001"),
    ),
    (
        "session.compaction.pruning.soft_trim_head",
        Watched(SESSION, "[compaction.pruning]\nsoft_trim_head = 1501"),
    ),
    (
        "session.compaction.pruning.soft_trim_tail",
        Watched(SESSION, "[compaction.pruning]\nsoft_trim_tail = 1501"),
    ),
    (
        "session.compaction.pruning.hard_clear_age_turns",
        Watched(SESSION, "[compaction.pruning]\nhard_clear_age_turns = 11"),
    ),
    (
        "session.repo_changes_dedup.enabled",
        Watched(SESSION, "[repo_changes_dedup]\nenabled = false"),
    ),
    (
        "session.repo_changes_dedup.include_inline_fallback",
        Watched(
            SESSION,
            "[repo_changes_dedup]\ninclude_inline_fallback = true",
        ),
    ),
    (
        "session.repo_changes_dedup.max_inline_bytes",
        Watched(SESSION, "[repo_changes_dedup]\nmax_inline_bytes = 1"),
    ),
    (
        "session.repo_changes_dedup.dedup_untracked",
        Watched(SESSION, "[repo_changes_dedup]\ndedup_untracked = false"),
    ),
    (
        "session.repo_changes_dedup.dedup_binary",
        Watched(SESSION, "[repo_changes_dedup]\ndedup_binary = false"),
    ),
    (
        "session.repo_changes_dedup.untracked_max_bytes",
        Watched(SESSION, "[repo_changes_dedup]\nuntracked_max_bytes = 1"),
    ),
    (
        "session.storage.cleanup_ttl_days",
        Watched(SESSION, "[storage]\ncleanup_ttl_days = 1"),
    ),
    (
        "session.harness.wait_for_uploads",
        Watched(SESSION, "[harness]\nwait_for_uploads = true"),
    ),
    (
        "session.harness.upload_flush_timeout_secs",
        Watched(SESSION, "[harness]\nupload_flush_timeout_secs = 61"),
    ),
    (
        "session.relay.enabled",
        Watched(SESSION, "[relay]\nenabled = true"),
    ),
    (
        "cli.use_leader",
        Watched(SESSION, "[cli]\nuse_leader = false"),
    ),
    (
        "cli.worktree_type",
        Watched(SESSION, "[cli]\nworktree_type = \"standalone\""),
    ),
    (
        "cli.session_registry",
        Watched(SESSION, "[cli]\nsession_registry = false"),
    ),
    (
        "cli.session_picker_grouped",
        Watched(SESSION, "[cli]\nsession_picker_grouped = true"),
    ),
    ("cli.grove", Watched(SESSION, "[cli]\ngrove = \"all\"")),
    (
        "cli.grove_worktree",
        Watched(SESSION, "[cli]\ngrove_worktree = \"grove\""),
    ),
    (
        "memory.embedding.provider",
        Watched(SESSION, "[memory.embedding]\nprovider = \"x\""),
    ),
    (
        "memory.embedding.dimensions",
        Watched(SESSION, "[memory.embedding]\ndimensions = 3"),
    ),
    (
        "memory.v2.capture_status_enabled",
        Watched(SESSION, "[memory_v2]\ncapture_status_enabled = true"),
    ),
    (
        "mcp.max_output_bytes",
        Watched(SESSION, "[mcp]\nmax_output_bytes = 20001"),
    ),
    (
        "mcp.startup_timeout_sec",
        Watched(SESSION, "[mcp]\nstartup_timeout_sec = 31"),
    ),
    (
        "mcp.managed.enabled",
        Watched(SESSION, "[managed_mcps]\nenabled = false"),
    ),
    (
        "mcp.managed.gateway_tools_enabled",
        Watched(SESSION, "[managed_mcps]\ngateway_tools_enabled = true"),
    ),
    (
        "sandbox.profile",
        Watched(SESSION, "[sandbox]\nprofile = \"x\""),
    ),
    (
        "sandbox.auto_allow_bash",
        Watched(SESSION, "[sandbox]\nauto_allow_bash = true"),
    ),
    (
        "worktrees.auto_gc.enabled",
        Watched(SESSION, "[worktree.auto_gc]\nenabled = false"),
    ),
    (
        "worktrees.auto_gc.max_age_secs",
        Watched(SESSION, "[worktree.auto_gc]\nmax_age_secs = 604801"),
    ),
    (
        "worktrees.auto_gc.min_interval_secs",
        Watched(SESSION, "[worktree.auto_gc]\nmin_interval_secs = 21601"),
    ),
    (
        "worktrees.auto_gc.dry_run",
        Watched(SESSION, "[worktree.auto_gc]\ndry_run = true"),
    ),
    (
        "worktrees.auto_gc.include_orphan_snapshots",
        Watched(
            SESSION,
            "[worktree.auto_gc]\ninclude_orphan_snapshots = true",
        ),
    ),
    (
        "worktrees.auto_gc.include_rebuild",
        Watched(SESSION, "[worktree.auto_gc]\ninclude_rebuild = true"),
    ),
    (
        "worktrees.auto_gc.rebuild_min_interval_secs",
        Watched(
            SESSION,
            "[worktree.auto_gc]\nrebuild_min_interval_secs = 86401",
        ),
    ),
    (
        "compat.cursor.skills",
        Watched(SESSION, "[compat.cursor]\nskills = false"),
    ),
    (
        "compat.cursor.rules",
        Watched(SESSION, "[compat.cursor]\nrules = false"),
    ),
    (
        "compat.cursor.agents",
        Watched(SESSION, "[compat.cursor]\nagents = false"),
    ),
    (
        "compat.cursor.mcps",
        Watched(SESSION, "[compat.cursor]\nmcps = false"),
    ),
    (
        "compat.cursor.hooks",
        Watched(SESSION, "[compat.cursor]\nhooks = false"),
    ),
    (
        "compat.cursor.sessions",
        Watched(SESSION, "[compat.cursor]\nsessions = false"),
    ),
    (
        "compat.claude.skills",
        Watched(SESSION, "[compat.claude]\nskills = false"),
    ),
    (
        "compat.claude.rules",
        Watched(SESSION, "[compat.claude]\nrules = false"),
    ),
    (
        "compat.claude.agents",
        Watched(SESSION, "[compat.claude]\nagents = false"),
    ),
    (
        "compat.claude.mcps",
        Watched(SESSION, "[compat.claude]\nmcps = false"),
    ),
    (
        "compat.claude.hooks",
        Watched(SESSION, "[compat.claude]\nhooks = false"),
    ),
    (
        "compat.claude.sessions",
        Watched(SESSION, "[compat.claude]\nsessions = false"),
    ),
];

/// The keys of the rows that the registry writes out one by one.
pub fn static_row_keys() -> impl Iterator<Item = &'static str> {
    STATIC_ROWS
        .iter()
        .chain(CONFIG_ROWS.iter())
        .map(|(key, _)| *key)
}

/// How a running agent takes a change to the row `row_key`, or `None` for a row this table does not know.
/// A model slot, a model group and a subagent type each write a model table, which the watcher reloads.
pub fn row_runtime(row_key: &str) -> Option<RowRuntime> {
    if let Some((_, runtime)) = STATIC_ROWS
        .iter()
        .chain(CONFIG_ROWS.iter())
        .find(|(key, _)| *key == row_key)
    {
        return Some(match *runtime {
            Pager => RowRuntime::Pager,
            Watched(updates, config) => RowRuntime::Watched {
                updates,
                config: config.to_owned(),
            },
            ReadAtUse(reader, config) => RowRuntime::ReadAtUse {
                reader,
                config: config.to_owned(),
            },
            Sent(method) => RowRuntime::Sent { method },
        });
    }
    let models = |config: String| {
        Some(RowRuntime::Watched {
            updates: MODELS,
            config,
        })
    };
    if let Some(slot) = xai_grok_models::slot_for_setting_key(row_key) {
        return models(format!("[models]\n{} = \"m\"", slot.id));
    }
    if let Some(group) = row_key.strip_prefix(MODEL_GROUP_ROW_PREFIX)
        && !group.is_empty()
    {
        return models(format!(
            "[model_groups.{}]\nmodel = \"m\"",
            toml::Value::String(group.to_owned())
        ));
    }
    if let Some(agent_type) = row_key.strip_prefix(SUBAGENT_MODEL_ROW_PREFIX)
        && !agent_type.is_empty()
    {
        return models(format!(
            "[subagents.models]\n{} = \"m\"",
            toml::Value::String(agent_type.to_owned())
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::reloader::global_config_updates;

    /// Set, to the scratch home, in the process that runs the walk over the config on disk.
    const WALK_HOME: &str = "GROK_TEST_SETTINGS_RUNTIME_WALK_HOME";

    /// Every row key the agent side knows: the static rows, each model slot, each compiled model group, each built-in subagent type.
    fn known_row_keys() -> Vec<String> {
        let mut keys: Vec<String> = static_row_keys().map(str::to_owned).collect();
        keys.extend(
            xai_grok_models::HARNESS_MODEL_SLOTS
                .iter()
                .map(|slot| slot.setting_key().to_owned()),
        );
        let groups = xai_grok_models::resolve_model_groups(&std::collections::BTreeMap::new())
            .expect("the compiled groups are valid");
        keys.extend(
            groups
                .iter()
                .map(|group| format!("{MODEL_GROUP_ROW_PREFIX}{}", group.id)),
        );
        keys.extend(
            xai_grok_agent::config::BuiltinAgentName::subagent_variants()
                .iter()
                .map(|builtin| format!("{SUBAGENT_MODEL_ROW_PREFIX}{}", builtin.definition().name)),
        );
        // A type that discovery finds has a name with characters a bare key cannot hold.
        keys.push(format!("{SUBAGENT_MODEL_ROW_PREFIX}my plugin:reviewer"));
        keys
    }

    /// Write `config` (internal layout) as the user `config.json` and move its mtime to `tick` seconds past the epoch start of the test.
    fn write_user_config(home: &std::path::Path, config: &str, tick: i64) {
        let tree: toml::Value = toml::from_str(config).expect("row config parses");
        let path = home.join("config.json");
        let text = xai_grok_config::format::render_config(&path, &tree).expect("config renders");
        std::fs::write(&path, text).expect("config written");
        // The readers key their cache on the mtime, so each write gets its own.
        filetime::set_file_mtime(
            &path,
            filetime::FileTime::from_unix_time(1_700_000_000 + tick, 0),
        )
        .expect("mtime set");
    }

    /// The value the reader `reader` answers from the config on disk now.
    async fn read_at_use(reader: &str) -> String {
        use xai_grok_sampling_types::RequestLane;
        // The watcher loads the config after a change, and the load sets the priority.
        let priority = |lane| {
            crate::config::load_effective_config().expect("the config loads");
            xai_grok_sampler::request_priority(lane)
                .as_canonical()
                .to_owned()
        };
        match reader {
            "xai_grok_sampler::request_priority(Main)" => priority(RequestLane::Main),
            "xai_grok_sampler::request_priority(Background)" => priority(RequestLane::Background),
            "util::config::required_answer_enabled" => {
                crate::util::config::required_answer_enabled().to_string()
            }
            "util::config::peer_messaging_enabled" => {
                crate::util::config::peer_messaging_enabled().to_string()
            }
            "util::config::follow_up_steer_enabled" => {
                crate::util::config::follow_up_steer_enabled()
                    .await
                    .to_string()
            }
            "util::config::model_input_summaries_wanted" => {
                crate::util::config::model_input_summaries_wanted().to_string()
            }
            "util::config::prompt_suggestions_enabled_from_disk" => {
                crate::util::config::prompt_suggestions_enabled_from_disk().to_string()
            }
            "util::config::load_config" => format!(
                "{:?}",
                crate::util::config::load_config()
                    .await
                    .ui
                    .combine_queued_prompts
            ),
            "agent::config::Config::feature_from_disk" => {
                crate::agent::config::Config::new_from_toml_cfg(&toml::Value::Table(
                    Default::default(),
                ))
                .expect("an empty config parses")
                .feature_from_disk(crate::agent::config::Feature::SessionRecap)
                .value
                .to_string()
            }
            other => panic!(
                "no probe for the reader `{other}`. Add an arm that calls it, so the row is run."
            ),
        }
    }

    /// Each row that the agent reads reaches a running agent when its key changes on disk.
    /// A watched key makes the watcher's diff send its update. A key read at use changes what its reader answers on the next call.
    #[tokio::test]
    async fn a_change_on_disk_of_each_agent_row_reaches_the_running_agent() {
        // The loaders and the readers take the config from the process-wide `GROK_HOME`.
        // The walk runs in a process of its own, so no other test sees its home.
        let Some(home) = std::env::var_os(WALK_HOME) else {
            let home = tempfile::TempDir::new().unwrap();
            let test = format!(
                "{}::a_change_on_disk_of_each_agent_row_reaches_the_running_agent",
                module_path!()
                    .split_once("::")
                    .map_or("", |(_, module)| module)
            );
            #[allow(clippy::disallowed_methods)]
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env("GROK_HOME", home.path())
                .env(WALK_HOME, home.path())
                .args(["--exact", "--nocapture", test.as_str()])
                .output()
                .expect("the test binary starts again");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.status.success() && text.contains("1 passed"),
                "the walk failed in its own process:\n{text}"
            );
            return;
        };
        let home = std::path::PathBuf::from(home);
        let home = home.as_path();
        let mut tick = 0;
        let mut watched = 0;
        let mut read_at_use_rows = 0;
        for key in known_row_keys() {
            let runtime =
                row_runtime(&key).unwrap_or_else(|| panic!("`{key}` has no runtime entry"));
            match runtime {
                RowRuntime::Pager | RowRuntime::Sent { .. } => {}
                RowRuntime::Watched { updates, config } => {
                    tick += 1;
                    write_user_config(home, "", tick);
                    let old = crate::config::load_from_disk().unwrap();
                    let old_effective = crate::config::load_effective_config().unwrap();
                    tick += 1;
                    write_user_config(home, &config, tick);
                    let new = crate::config::load_from_disk().unwrap();
                    let new_effective = crate::config::load_effective_config().unwrap();
                    assert_ne!(
                        old, new,
                        "`{key}`: `{config}` must change the config on disk"
                    );
                    let memory = super::super::reloader::changed_memory_config(
                        &old_effective,
                        &new_effective,
                        None,
                    )
                    .unwrap();
                    let sent = global_config_updates(&old, &new, memory);
                    for update in updates {
                        assert!(
                            sent.iter().any(|sent| update.matches(sent)),
                            "`{key}`: a change of `{config}` on disk must send {update:?} to the running agent, sent {sent:?}"
                        );
                    }
                    watched += 1;
                }
                RowRuntime::ReadAtUse { reader, config } => {
                    tick += 1;
                    write_user_config(home, "", tick);
                    let before = read_at_use(reader).await;
                    tick += 1;
                    write_user_config(home, &config, tick);
                    let after = read_at_use(reader).await;
                    assert_ne!(
                        before, after,
                        "`{key}`: `{reader}` must answer the new value of `{config}` on its next call"
                    );
                    tick += 1;
                    write_user_config(home, "", tick);
                    assert_eq!(
                        before,
                        read_at_use(reader).await,
                        "`{key}`: `{reader}` must follow the key back"
                    );
                    read_at_use_rows += 1;
                }
            }
        }
        assert!(watched > 0 && read_at_use_rows > 0, "the walk ran no row");
    }

    /// A key that no row writes sends none of the row updates, so the assertions above are not vacuous.
    #[test]
    fn an_unrelated_key_sends_no_row_update() {
        let old: toml::Value = toml::from_str("").unwrap();
        let new: toml::Value = toml::from_str("[ui]\nshow_timestamps = false").unwrap();
        let sent = global_config_updates(&old, &new, None);
        assert!(sent.is_empty(), "sent {sent:?}");
    }

    /// The watcher's update for a session setting is not the end of the path: the reload command carries the value.
    /// Each session-settings row must be a field that `ReloadedSessionSettings` or the agent's feature list holds.
    #[test]
    fn each_session_settings_row_is_an_input_of_the_session_reload() {
        for key in static_row_keys() {
            let Some(RowRuntime::Watched { updates, config }) = row_runtime(key) else {
                continue;
            };
            if !updates.contains(&WatchedUpdate::SessionSettings) {
                continue;
            }
            let old: toml::Value = toml::from_str("").unwrap();
            let new: toml::Value = toml::from_str(&config).unwrap();
            assert_ne!(
                crate::config::reloader::session_setting_inputs(&old),
                crate::config::reloader::session_setting_inputs(&new),
                "`{key}`: `session_setting_inputs` must read `{config}`"
            );
        }
    }
}
