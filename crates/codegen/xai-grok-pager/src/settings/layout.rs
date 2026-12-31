//! Where each row of the Settings sheet sits. This file alone sets the section of a row,
//! its order, and the sub-sheet that holds it.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::registry::{SettingCategory, SettingKey, SettingKind, SettingMeta, SettingOwner};

/// One section of the sheet: its top-level rows, in order.
#[derive(Debug)]
pub struct Section {
    pub category: SettingCategory,
    pub rows: &'static [SettingKey],
}

/// The rows of a sub-sheet.
#[derive(Debug, Clone, Copy)]
pub enum GroupRows {
    Fixed(&'static [SettingKey]),
    /// One row for each harness model slot or model group.
    HelperModels,
    /// One row for each subagent type the session can spawn.
    SubagentModels,
    /// The embedding model, then each memory slot that is in no model group.
    MemoryModels,
}

/// One sub-sheet.
#[derive(Debug)]
pub struct Group {
    pub key: SettingKey,
    pub label: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
    pub rows: GroupRows,
}

/// Every section, in the order the sheet draws them.
pub const SECTIONS: &[Section] = &[
    Section {
        category: SettingCategory::Appearance,
        rows: &[
            "theme",
            "auto_dark_theme",
            "auto_light_theme",
            "features.terminal_theme",
            "compact_mode",
            "cursor_blink",
            "status_line",
            "features.dock",
            "show_tips",
            "contextual_hints",
            "display_refresh_auto_cadence",
            "display_refresh_tuning",
        ],
    },
    Section {
        category: SettingCategory::Conversation,
        rows: &[
            "show_timestamps",
            "show_timeline",
            "show_thinking_blocks",
            "max_thoughts_width",
            "thinking_summaries",
            "thinking_summary_tuning",
            "group_tool_verbs",
            "collapsed_edit_blocks",
            "respect_manual_folds",
            "model_input_display",
            "render_mermaid",
            "page_flip_on_send",
        ],
    },
    Section {
        category: SettingCategory::Models,
        rows: &[
            "default_model",
            "models.default_reasoning_effort",
            "model_context_window",
            "subagent_models",
            "subagent_model_inheritance",
            "helper_models",
            "models.pricing.lookup_enabled",
        ],
    },
    Section {
        category: SettingCategory::Permissions,
        rows: &[
            "permission_mode",
            "features.remember_mode",
            "auto_mode",
            "remember_tool_approvals",
            "default_selected_permission",
            "sandbox.profile",
            "sandbox.auto_allow_bash",
            "features.zdr_access_enabled",
            "tools.disable_zdr_incompatible_tools",
        ],
    },
    Section {
        category: SettingCategory::Editor,
        rows: &[
            "multiline_mode",
            "follow_up_behavior",
            "combine_queued_prompts",
            "features.cancel_rewind",
            "prompt_suggestions",
            "prompt_suggestion_tuning",
        ],
    },
    Section {
        category: SettingCategory::Mouse,
        rows: &[
            "scroll_speed",
            "scroll_lines",
            "invert_scroll",
            "scroll_mode",
            "keep_text_selection",
            "copy_format",
            "mouse_reporting_toggle",
        ],
    },
    Section {
        category: SettingCategory::Voice,
        rows: &[
            "features.voice_mode",
            "voice_keybind_enabled",
            "voice_capture_mode",
            "voice_stt_language",
            "voice_details",
        ],
    },
    Section {
        category: SettingCategory::Agent,
        rows: &[
            "required_answer",
            "features.ask_user_question",
            "toolset.ask_user_question.timeout_enabled",
            "tools.ask_user_question.timeout_secs",
            "todo_structure",
            "stop_gate_unfinished_todos",
            "stop_gate_ci_failing",
            "agents.goal.enabled",
            "goal_tuning",
            "agents.workflows.enabled",
            "peer_messaging",
            "agent_profile",
        ],
    },
    Section {
        category: SettingCategory::Subagents,
        rows: &[
            "agents.subagents.enabled",
            "agents.subagents.usage_frequency",
            "cancel_subagents_on_turn_cancel",
            "subagent_limits",
            "features.active_agent_messages",
            "features.subagent_worktree_snapshot",
        ],
    },
    Section {
        category: SettingCategory::Tools,
        rows: &[
            "tools.disable_web_search",
            "features.backend_tools",
            "features.web_fetch",
            "tools.web_fetch.allow_local",
            "shell_commands",
            "split_and_tee_commands",
            "file_tools",
            "tools.respect_gitignore",
            "features.lsp_tools",
            "media_generation",
        ],
    },
    Section {
        category: SettingCategory::Integrations,
        rows: &[
            "features.mcp_auto_restart",
            "mcp.startup_timeout_sec",
            "mcp.max_output_bytes",
            "features.mcp_recursive_config_watch",
            "mcp.managed.enabled",
            "mcp.managed.gateway_tools_enabled",
            "features.mcp_liveness_watchers",
            "features.mcp_push_server_status",
            "claude_compat",
            "cursor_compat",
            "cursor_worker",
        ],
    },
    Section {
        category: SettingCategory::Context,
        rows: &[
            "session.auto_compact_threshold_percent",
            "two_pass_compaction",
            "compact_on_model_switch",
            "compaction_details",
            "memory",
        ],
    },
    Section {
        category: SettingCategory::Session,
        rows: &[
            "session_recap",
            "confirm_before_rewind",
            "keep_awake",
            "dashboard.enabled",
            "dashboard.grouping",
            "dashboard_preview",
            "features.turn_summary",
            "cli.session_picker_grouped",
            "features.session_search",
            "features.title_refresh",
            "session.storage.cleanup_ttl_days",
        ],
    },
    Section {
        category: SettingCategory::Git,
        rows: &[
            "hunk_tracker_mode",
            "features.non_git_warning",
            "cli.worktree_type",
            "worktree_cleanup",
            "grove",
        ],
    },
    Section {
        category: SettingCategory::Reliability,
        rows: &[
            "request_priority",
            "background_request_priority",
            "max_parallel_requests",
            "features.turn_transient_retry",
            "output_rate_floor",
            "doom_loop",
            "long_reasoning",
        ],
    },
    Section {
        category: SettingCategory::Advanced,
        rows: &[
            "features.feedback",
            "features.feedback_trace_card",
            "remote_config",
            "turn_uploads",
        ],
    },
];

/// Every sub-sheet. [`SECTIONS`] places each by its key.
pub const GROUPS: &[Group] = &[
    Group {
        key: "status_line",
        label: "Status line",
        description: "The optional status-line row above the shortcuts bar: mode, command script, padding and refresh interval.",
        keywords: &["status", "line", "bar", "command", "padding"],
        rows: GroupRows::Fixed(&[
            "status_line.type",
            "status_line.command",
            "status_line.refresh_interval",
            "status_line.padding",
        ]),
    },
    Group {
        key: "contextual_hints",
        label: "Show contextual hints",
        description: "Show brief, in-context keyboard hints as you work; toggle each one individually.",
        keywords: &["contextual", "hints", "tips", "nudge", "ephemeral"],
        rows: GroupRows::Fixed(&[
            "contextual_hints.undo",
            "contextual_hints.plan_mode",
            "contextual_hints.image_input",
            "contextual_hints.send_now",
            "contextual_hints.small_screen",
            "contextual_hints.word_select",
            "contextual_hints.export_copy",
            "contextual_hints.ssh_wrap",
        ]),
    },
    Group {
        key: "display_refresh_tuning",
        label: "Display refresh tuning",
        description: "How the display refresh rate is read, and the frame cadence it may select.",
        keywords: &["display", "refresh", "cadence", "hz", "frame"],
        rows: GroupRows::Fixed(&[
            "display_refresh.probe_enabled",
            "display_refresh.floor_ms",
            "display_refresh.ceiling_ms",
            "display_refresh.min_hz",
            "display_refresh.max_hz",
        ]),
    },
    Group {
        key: "thinking_summary_tuning",
        label: "Thinking-summary history",
        description: "How many earlier summaries a new thinking summary looks at.",
        keywords: &["thinking", "summary", "history", "lookback"],
        rows: GroupRows::Fixed(&[
            "thinking_summary_history_window_secs",
            "thinking_summary_history_min_count",
        ]),
    },
    Group {
        key: "subagent_models",
        label: "Subagent models",
        description: "The model each subagent type runs on. A type with no model of its own uses the session model.",
        keywords: &["subagent", "agent", "type", "model"],
        rows: GroupRows::SubagentModels,
    },
    Group {
        key: "helper_models",
        label: "Helper models",
        description: "The models for work beside the main conversation: summaries, compaction, web search, goal roles and side questions.",
        keywords: &["helper", "model", "background", "auxiliary"],
        rows: GroupRows::HelperModels,
    },
    Group {
        key: "auto_mode",
        label: "Auto permission mode",
        description: "Auto mode asks a classifier model whether a tool call is safe to run without a prompt.",
        keywords: &["auto", "mode", "permission", "classifier"],
        rows: GroupRows::Fixed(&[
            "agents.auto_mode.enabled",
            "agents.default_auto_mode",
            "agents.auto_mode.classifier_model",
            "agents.auto_mode.reasoning_effort",
            "agents.auto_mode.classify_timeout_ms",
            "agents.auto_mode.prompt_type",
        ]),
    },
    Group {
        key: "prompt_suggestion_tuning",
        label: "Prompt suggestion tuning",
        description: "The length, temperature and reasoning effort of the call that suggests your next prompt.",
        keywords: &["prompt", "suggestion", "ghost", "tokens", "temperature"],
        rows: GroupRows::Fixed(&[
            "agents.prompt_suggestions.max_output_tokens",
            "agents.prompt_suggestions.temperature",
            "agents.prompt_suggestions.reasoning_effort",
        ]),
    },
    Group {
        key: "voice_details",
        label: "Voice capture details",
        description: "Interim results, endpoint silence and the capture rate of voice dictation.",
        keywords: &["voice", "stt", "capture", "sample"],
        rows: GroupRows::Fixed(&[
            "voice.stt_interim_results",
            "voice.stt_endpointing_ms",
            "voice.sample_rate",
        ]),
    },
    Group {
        key: "goal_tuning",
        label: "Goal planning and checks",
        description: "How /goal plans its work, and how it checks that the work is complete.",
        keywords: &["goal", "planner", "classifier", "skeptic", "verifier"],
        rows: GroupRows::Fixed(&[
            "agents.goal.planner_enabled",
            "agents.goal.classifier_enabled",
            "agents.goal.verifier_count",
            "agents.goal.summary_enabled",
            "agents.goal.use_current_model_only",
            "agents.goal.follow_remote_role_models",
            "agents.goal.classifier_max_runs",
            "agents.goal.strategist_every",
            "agents.goal.reverify_after",
        ]),
    },
    Group {
        key: "agent_profile",
        label: "Agent profile",
        description: "The agent definition that new sessions run, and its system-prompt label.",
        keywords: &["agent", "profile", "definition", "system", "prompt"],
        rows: GroupRows::Fixed(&[
            "agents.selection.name",
            "agents.selection.definition",
            "agents.selection.system_prompt_label",
            "models.agent_type",
        ]),
    },
    Group {
        key: "subagent_limits",
        label: "Subagent limits",
        description: "How many subagents and workflow agents run at once, and how deep they nest.",
        keywords: &["subagent", "workflow", "limit", "concurrent", "depth"],
        rows: GroupRows::Fixed(&[
            "agents.subagents.max_concurrent",
            "agents.subagents.limit_behavior",
            "agents.subagents.max_depth",
            "agents.subagents.sampling_limit",
            "agents.subagents.workflow_max_concurrent",
        ]),
    },
    Group {
        key: "shell_commands",
        label: "Shell commands",
        description: "Timeouts, background rules, output size and environment of the bash tool.",
        keywords: &["bash", "shell", "command", "timeout", "background"],
        rows: GroupRows::Fixed(&[
            "tools.bash.timeout_secs",
            "tools.bash.max_timeout_secs",
            "tools.bash.auto_background_on_timeout",
            "tools.bash.foreground_block_budget_ms",
            "tools.bash.default_block_until_ms",
            "tools.bash.allow_background_operator",
            "tools.bash.output_byte_limit",
            "tools.bash.cmd_prefix",
            "tools.bash.login_shell_capture",
        ]),
    },
    Group {
        key: "file_tools",
        label: "File tools",
        description: "Which tools read and edit files, and how the hashline tools anchor their edits.",
        keywords: &["file", "edit", "write", "toolset", "hashline"],
        rows: GroupRows::Fixed(&[
            "features.write_file",
            "tools.path_not_found_hints",
            "tools.file_toolset",
            "tools.hashline.scheme",
            "tools.hashline.hash_len",
            "tools.hashline.chunk_size",
        ]),
    },
    Group {
        key: "media_generation",
        label: "Image and video generation",
        description: "Turn image and video generation on or off, select the models, and cap parallel calls.",
        keywords: &["image", "video", "generate", "imagine", "media"],
        rows: GroupRows::Fixed(&[
            "features.image_gen",
            "features.image_gen_model_override",
            "features.image_edit_model_override",
            "tools.media_gen.max_parallel_image_gen_calls",
            "features.video_gen",
            "tools.media_gen.max_parallel_video_gen_calls",
        ]),
    },
    Group {
        key: "claude_compat",
        label: "Claude compatibility",
        description: "Which Claude files Grok also reads.",
        keywords: &["claude", "compat", "import"],
        rows: GroupRows::Fixed(&[
            "compat.claude.skills",
            "compat.claude.rules",
            "compat.claude.agents",
            "compat.claude.mcps",
            "compat.claude.hooks",
            "compat.claude.sessions",
        ]),
    },
    Group {
        key: "cursor_compat",
        label: "Cursor compatibility",
        description: "Which Cursor files Grok also reads.",
        keywords: &["cursor", "compat", "import"],
        rows: GroupRows::Fixed(&[
            "compat.cursor.skills",
            "compat.cursor.rules",
            "compat.cursor.agents",
            "compat.cursor.mcps",
            "compat.cursor.hooks",
            "compat.cursor.sessions",
        ]),
    },
    Group {
        key: "cursor_worker",
        label: "Cursor worker",
        description: "Run this machine as a worker that Cursor agents can claim.",
        keywords: &["cursor", "worker", "remote"],
        rows: GroupRows::Fixed(&[
            "agents.cursor_worker.auto_start",
            "agents.cursor_worker.name",
            "agents.cursor_worker.max_agents",
            "agents.cursor_worker.any_repo",
            "agents.cursor_worker.rewrite_shell_output",
        ]),
    },
    Group {
        key: "compaction_details",
        label: "Compaction details",
        description: "What a compaction keeps of the history it replaces, and how it asks for the summary.",
        keywords: &["compaction", "summary", "segments", "transcript"],
        rows: GroupRows::Fixed(&[
            "features.compaction_mode",
            "features.compaction_detail",
            "features.compaction_verbatim_input",
            "features.compaction_tool_choice",
        ]),
    },
    Group {
        key: "memory",
        label: "Memory",
        description: "The models that write memory notes and find them again.",
        keywords: &["memory", "recall", "embedding", "note"],
        rows: GroupRows::MemoryModels,
    },
    Group {
        key: "worktree_cleanup",
        label: "Worktree cleanup",
        description: "When old worktrees are deleted automatically, and what else the cleanup removes.",
        keywords: &["worktree", "gc", "cleanup", "delete", "age"],
        rows: GroupRows::Fixed(&[
            "worktrees.auto_gc.enabled",
            "worktrees.auto_gc.max_age_secs",
            "worktrees.auto_gc.min_interval_secs",
            "worktrees.auto_gc.dry_run",
            "worktrees.auto_gc.include_orphan_snapshots",
            "worktrees.auto_gc.include_rebuild",
            "worktrees.auto_gc.rebuild_min_interval_secs",
        ]),
    },
    Group {
        key: "grove",
        label: "Grove",
        description: "Use Grove in place of a copy for clones and worktrees.",
        keywords: &["grove", "clone", "worktree"],
        rows: GroupRows::Fixed(&["cli.grove", "cli.grove_worktree"]),
    },
    Group {
        key: "output_rate_floor",
        label: "Slow output",
        description: "Detect a response whose tokens/sec collapses, and race a backup of it.",
        keywords: &[
            "tokens",
            "rate",
            "speed",
            "slow",
            "stall",
            "retry",
            "retries",
            "reissue",
            "throughput",
            "tok/s",
            "floor",
            "window",
            "grace",
        ],
        rows: GroupRows::Fixed(&[
            "min_output_tokens_per_sec",
            "output_rate_sustained_secs",
            "output_rate_window_secs",
            "output_rate_max_retries",
            "ttft_timeout_secs",
        ]),
    },
    Group {
        key: "doom_loop",
        label: "Doom-loop recovery",
        description: "Detect a model that repeats itself, and sample its response again.",
        keywords: &["doom", "loop", "repeat", "recovery"],
        rows: GroupRows::Fixed(&[
            "agents.doom_loop_recovery.enabled",
            "agents.doom_loop_recovery.max_retries",
            "agents.doom_loop_recovery.max_threshold",
            "agents.doom_loop_recovery.window_tokens",
        ]),
    },
    Group {
        key: "long_reasoning",
        label: "Long-reasoning reminder",
        description: "Remind the model to think less after a call with long reasoning.",
        keywords: &["reasoning", "reminder", "long"],
        rows: GroupRows::Fixed(&[
            "agents.long_reasoning_reminder.enabled",
            "agents.long_reasoning_reminder.tokens",
            "agents.long_reasoning_reminder.delay",
        ]),
    },
    Group {
        key: "remote_config",
        label: "Remote configuration",
        description: "What Grok fetches from its deployment: settings, managed config and campaigns.",
        keywords: &["remote", "managed", "fleet", "campaign", "fetch"],
        rows: GroupRows::Fixed(&[
            "features.remote_fetch",
            "features.managed_config",
            "features.campaigns",
        ]),
    },
    Group {
        key: "turn_uploads",
        label: "Turn-end uploads",
        description: "Whether a turn waits for its trace upload, and for how long.",
        keywords: &["upload", "trace", "harness", "flush"],
        rows: GroupRows::Fixed(&[
            "session.harness.wait_for_uploads",
            "session.harness.upload_flush_timeout_secs",
        ]),
    },
];

/// A row's place: its section, its top-level row, and its position in that row's sub-sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    section: usize,
    row: usize,
    child: usize,
}

fn fixed_places() -> &'static HashMap<SettingKey, Place> {
    static PLACES: OnceLock<HashMap<SettingKey, Place>> = OnceLock::new();
    PLACES.get_or_init(|| {
        let mut places = HashMap::new();
        let mut put = |key: SettingKey, place: Place| {
            assert!(
                places.insert(key, place).is_none(),
                "setting `{key}` has two places in settings/layout.rs"
            );
        };
        for (section, def) in SECTIONS.iter().enumerate() {
            for (row, key) in def.rows.iter().enumerate() {
                put(
                    key,
                    Place {
                        section,
                        row,
                        child: 0,
                    },
                );
                let Some(group) = GROUPS.iter().find(|group| group.key == *key) else {
                    continue;
                };
                if let GroupRows::Fixed(children) = group.rows {
                    for (child, key) in children.iter().enumerate() {
                        put(
                            key,
                            Place {
                                section,
                                row,
                                child: child + 1,
                            },
                        );
                    }
                }
            }
        }
        places
    })
}

fn is_memory_model(key: &str) -> bool {
    matches!(
        key,
        "memory.embedding.model" | "models.memory_flush" | "models.memory_recall"
    )
}

fn is_helper_model(key: &str) -> bool {
    !is_memory_model(key)
        && (key.starts_with(super::model_groups::GROUP_KEY_PREFIX)
            || xai_grok_models::slot_for_setting_key(key).is_some())
}

fn place_of(key: &str) -> Option<Place> {
    if let Some(place) = fixed_places().get(key) {
        return Some(*place);
    }
    let group = if is_memory_model(key) {
        "memory"
    } else if is_helper_model(key) {
        "helper_models"
    } else if super::subagent_models::is_setting_key(key) {
        "subagent_models"
    } else {
        return None;
    };
    // These rows share one place. A stable sort keeps the order of their own table.
    fixed_places()
        .get(group)
        .map(|place| Place { child: 1, ..*place })
}

/// The section that holds `key`. Panics on a key with no place, so a new row cannot ship unplaced.
pub fn section_of(key: &str) -> SettingCategory {
    place_of(key)
        .and_then(|place| SECTIONS.get(place.section))
        .map(|section| section.category)
        .unwrap_or_else(|| panic!("setting `{key}` has no place in settings/layout.rs"))
}

/// Add the sub-sheet rows to `rows`, and put every row in the order of the sheet.
pub fn arrange(mut rows: Vec<SettingMeta>) -> Vec<SettingMeta> {
    let keys_where = |wanted: fn(&str) -> bool| -> &'static [SettingKey] {
        let keys: Vec<SettingKey> = rows.iter().map(|m| m.key).filter(|k| wanted(k)).collect();
        Box::leak(keys.into_boxed_slice())
    };
    let groups: Vec<SettingMeta> = GROUPS
        .iter()
        .map(|group| SettingMeta {
            key: group.key,
            category: section_of(group.key),
            owner: SettingOwner::Shell,
            label: group.label,
            description: group.description,
            keywords: group.keywords,
            kind: SettingKind::Group {
                children: match group.rows {
                    GroupRows::Fixed(children) => children,
                    GroupRows::HelperModels => keys_where(is_helper_model),
                    GroupRows::MemoryModels => keys_where(is_memory_model),
                    GroupRows::SubagentModels => keys_where(super::subagent_models::is_setting_key),
                },
            },
        })
        .collect();
    rows.extend(groups);
    rows.sort_by_key(|meta| place_of(meta.key));
    rows
}

#[cfg(test)]
mod tests {
    use super::super::registry::SettingsRegistry;
    use super::*;

    /// A longer section is a list nobody reads. Split it, or move its tuning knobs to a sub-sheet.
    const MAX_ROWS_IN_A_SECTION: usize = 12;

    #[test]
    fn every_place_names_a_registered_row() {
        let registry = SettingsRegistry::defaults();
        for key in fixed_places().keys() {
            assert!(
                registry.find(key).is_some(),
                "`{key}` is placed but not registered"
            );
        }
        for group in GROUPS {
            assert!(
                place_of(group.key).is_some(),
                "sub-sheet `{}` has no place",
                group.key
            );
        }
    }

    #[test]
    fn every_category_is_one_section_in_the_same_order() {
        let sections: Vec<SettingCategory> = SECTIONS.iter().map(|s| s.category).collect();
        assert_eq!(sections, SettingCategory::ALL);
    }

    #[test]
    fn no_section_is_a_dumping_ground() {
        for section in SECTIONS {
            assert!(
                section.rows.len() <= MAX_ROWS_IN_A_SECTION,
                "{:?} has {} rows",
                section.category,
                section.rows.len()
            );
        }
    }

    #[test]
    fn a_sub_sheet_holds_more_than_one_row() {
        let registry = SettingsRegistry::defaults();
        for group in GROUPS {
            let Some(SettingKind::Group { children }) =
                registry.find(group.key).map(|meta| &meta.kind)
            else {
                panic!("`{}` must be a sub-sheet", group.key);
            };
            assert!(
                children.len() > 1,
                "`{}` hides one row behind a click",
                group.key
            );
            for child in *children {
                assert_eq!(section_of(child), section_of(group.key), "`{child}`");
            }
        }
    }

    /// A couple of rows with one name leave the user with no way to tell which works.
    #[test]
    fn no_two_rows_of_one_list_share_a_label() {
        let registry = SettingsRegistry::defaults();
        let mut seen: HashMap<&str, SettingKey> = HashMap::new();
        for meta in registry.all() {
            if matches!(meta.kind, SettingKind::Group { .. }) {
                continue;
            }
            if let Some(other) = seen.insert(meta.label, meta.key) {
                panic!(
                    "`{other}` and `{}` are both named `{}`",
                    meta.key, meta.label
                );
            }
        }
    }
}
