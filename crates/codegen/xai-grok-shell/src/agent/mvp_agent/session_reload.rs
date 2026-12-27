//! Session settings resolved from the agent's config after a config reload.

use super::MvpAgent;
use crate::agent::config::Feature;
use crate::session::agent_build_settings::AgentBuildSettings;
use crate::session::session_runtime_settings::SessionRuntimeSettings;

impl MvpAgent {
    /// The config-file values a built agent takes, as the agent's config resolves them now.
    pub(crate) fn session_agent_build_settings(&self) -> AgentBuildSettings {
        let web_fetch_config = self.prepare_web_fetch_config();
        let image_gen_config = self.prepare_image_gen_config();
        let video_gen_config = self.prepare_video_gen_config();
        let app_builder_deployer_config = self.prepare_app_builder_deployer_config();
        let cfg = self.cfg.borrow();
        let web_search_domains = if cfg.disable_web_search {
            None
        } else {
            crate::util::config::resolve_web_search_domains_from_disk()
        };
        AgentBuildSettings {
            file_toolset: cfg
                .toolset
                .resolve_file_toolset(cfg.remote_settings.as_ref()),
            hashline: cfg.toolset.hashline.clone(),
            web_fetch_config,
            image_gen_config,
            video_gen_config,
            app_builder_deployer_config,
            media_gen_batch_limits: cfg.media_gen_batch_limits,
            write_file_enabled: cfg.is_feature_enabled(Feature::WriteFile),
            active_agent_messages_enabled: cfg.is_feature_enabled(Feature::ActiveAgentMessages),
            subagents_enabled: cfg.subagents_enabled,
            subagent_usage_frequency: cfg.subagent_usage_frequency,
            subagent_toggle: cfg.subagent_toggle.clone(),
            subagents_max_depth: cfg.subagents_max_depth,
            background_workflows_enabled: cfg.resolve_workflows().value,
            ask_user_question_enabled: cfg.is_feature_enabled(Feature::AskUserQuestion),
            skills_config: cfg.skills.clone(),
            compat: cfg.compat_resolved,
            paths_config: cfg.paths.clone(),
            respect_gitignore: cfg.respect_gitignore,
            path_not_found_hints: cfg.path_not_found_hints,
            backend_search: cfg.is_feature_enabled(Feature::BackendTools),
            web_search_domains,
            disable_web_search: cfg.disable_web_search,
            lsp_tools_enabled: cfg.is_feature_enabled(Feature::LspTools),
        }
    }

    /// The config-file values a running session holds directly, as the agent's config resolves them now.
    pub(crate) fn session_runtime_settings(&self) -> SessionRuntimeSettings {
        let cfg = self.cfg.borrow();
        let auto_compact_threshold_user_per_model = cfg
            .config_models
            .iter()
            .filter_map(|(id, model)| {
                model
                    .auto_compact_threshold_percent
                    .map(|percent| (id.clone(), percent))
            })
            .collect();
        let auto_compact_threshold_user_global = cfg.session.auto_compact_threshold_percent;
        let auto_compact_threshold_remote_global = cfg
            .remote_settings
            .as_ref()
            .and_then(|remote| remote.auto_compact_threshold_percent);
        let goal_enabled = cfg.resolve_goal().value;
        let goal_classifier_max_runs = cfg.resolve_goal_classifier_max_runs().value;
        let goal_strategist_every = cfg
            .resolve_goal_strategist_every(goal_classifier_max_runs)
            .value;
        SessionRuntimeSettings {
            auto_compact_threshold_user_per_model,
            auto_compact_threshold_user_global,
            auto_compact_threshold_remote_global,
            goal_enabled,
            goal_classifier_enabled: cfg.resolve_goal_classifier_enabled(goal_enabled).value,
            goal_planner_enabled: cfg.resolve_goal_planner_enabled(goal_enabled).value,
            goal_summary_enabled: cfg.resolve_goal_summary_enabled(goal_enabled).value,
            goal_use_current_model_only: cfg.resolve_goal_use_current_model_only().value,
            goal_verifier_skeptic_count: cfg.resolve_goal_verifier_count().value,
            goal_classifier_max_runs,
            goal_strategist_every,
            goal_reverify_after: cfg.resolve_goal_reverify_after().value,
            background_workflows_enabled: cfg.resolve_workflows().value,
            turn_summary_enabled: cfg.is_turn_summary_enabled(),
            title_refresh_enabled: cfg.is_title_refresh_enabled(),
            compaction_mode: cfg.resolve_compaction_mode(),
            compaction_verbatim_input: cfg.is_feature_enabled(Feature::CompactionVerbatimInput),
            compaction_tool_choice: cfg.resolve_compaction_tool_choice(),
            long_reasoning_reminder: cfg.resolve_long_reasoning_reminder(),
            doom_loop_recovery: cfg.resolve_doom_loop_recovery(),
            transient_retry_enabled: crate::util::config::resolve_turn_transient_retry(
                cfg.remote_settings
                    .as_ref()
                    .and_then(|r| r.turn_transient_retry),
            ),
        }
    }
}
