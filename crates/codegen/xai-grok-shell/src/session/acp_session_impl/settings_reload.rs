// Handle [`SessionCommand::ReloadSessionSettings`].
use super::*;
use crate::session::commands::ReloadedSessionSettings;
use std::sync::atomic::Ordering;

const CAPTURE_PIPELINE_STAGES: &str = "capture_pipeline_stages";

impl SessionActor {
    /// Take the settings that the session read from config.json when it started.
    /// The reminder policy and the approval gate change at once. A tool parameter is part of
    /// the built agent, so a change to one rebuilds the agent when no turn runs.
    pub(crate) async fn handle_reload_session_settings(
        self: &Arc<Self>,
        settings: ReloadedSessionSettings,
    ) {
        let spec = &self.rebuild_spec;
        self.permissions
            .set_remember_tool_approvals(settings.remember_tool_approvals);
        let mut rebuild = false;
        if let Some(build) = settings.build_settings.as_ref() {
            if spec.build_settings.get() != *build {
                spec.build_settings
                    .update(|current| *current = build.clone());
                if build.lsp_tools_enabled && spec.lsp.get().is_none() {
                    if let Some(backend) = crate::session::lsp_setup::build_lsp_backend(
                        &spec.working_directory,
                        self.tool_context.process_scope.clone(),
                        spec.plugin_registry.as_ref(),
                    ) {
                        spec.lsp.update(|slot| *slot = Some(backend));
                    }
                }
                rebuild = true;
            }
        }
        if let Some(runtime) = settings.runtime_settings.as_ref() {
            self.apply_runtime_settings(runtime).await;
        }
        if spec.reads_ui_config {
            spec.reminder_policy.update(|policy| {
                policy.stop_gate_unfinished_todos = settings.stop_gate_unfinished_todos;
                policy.stop_gate_ci_failing = settings.stop_gate_ci_failing;
                policy.todo_structure = settings.todo_structure;
                policy.split_joined_commands = settings.split_and_tee_commands;
            });
            self.apply_reminder_policy_when_free();
        }
        spec.tool_params_json.update(|params| {
            if let Some(mut bash) = settings.bash.clone() {
                bash.insert(
                    CAPTURE_PIPELINE_STAGES.to_owned(),
                    serde_json::Value::Bool(settings.split_and_tee_commands),
                );
                if params.bash.as_ref() != Some(&bash) {
                    params.bash = Some(bash);
                    rebuild = true;
                }
            } else if spec.reads_ui_config
                && let Some(bash) = params.bash.as_mut()
            {
                let capture = serde_json::Value::Bool(settings.split_and_tee_commands);
                if bash.get(CAPTURE_PIPELINE_STAGES) != Some(&capture) {
                    bash.insert(CAPTURE_PIPELINE_STAGES.to_owned(), capture);
                    rebuild = true;
                }
            }
            // A session that started with no timeout policy is one that cannot ask.
            if params.ask_user_question.is_some()
                && settings.ask_user_question.is_some()
                && params.ask_user_question != settings.ask_user_question
            {
                params.ask_user_question = settings.ask_user_question.clone();
                rebuild = true;
            }
        });
        spec.task_model_policy.update(|policy| {
            if policy.inheritance.value != settings.subagent_model_inheritance.value {
                rebuild = true;
            }
            policy.inheritance = settings.subagent_model_inheritance.clone();
        });
        tracing::info!(
            session_id = %self.session_info.id.0,
            rebuild,
            ?settings,
            "session settings reloaded from config"
        );
        if rebuild {
            self.settings_rebuild_pending.store(true, Ordering::Relaxed);
            self.apply_pending_settings_rebuild().await;
        }
    }

    /// The reloaded web search sampler when it serves this session's endpoint. A sampler for
    /// the first-party endpoint only serves a session that sends its own model there.
    pub(crate) async fn web_search_for_this_endpoint(
        &self,
        web_search: Option<xai_grok_sampler::SamplerConfig>,
        first_party_only: bool,
    ) -> Option<xai_grok_sampler::SamplerConfig> {
        let web_search = web_search?;
        if !first_party_only {
            return Some(web_search);
        }
        let session_base_url = self.chat_state_handle.get_sampling_config().await?.base_url;
        if web_search.base_url == session_base_url {
            return Some(web_search);
        }
        tracing::warn!(
            session_id = %self.session_info.id.0,
            session_base_url,
            "web search reload skipped: the default web search model is not on this session's endpoint; set `models.web_search` to enable it"
        );
        None
    }

    /// Handle [`SessionCommand::ReloadAuxModels`]. The title sampler goes to the persistence actor. The image description model is read at each
    /// use. The web search model is part of the built agent, so a change rebuilds the agent.
    pub(crate) async fn handle_reload_aux_models(
        &self,
        image_description: String,
        web_search: Option<xai_grok_sampler::SamplerConfig>,
    ) {
        use xai_grok_tools::implementations::WebSearchConfig;
        *self.image_description_model.lock() = image_description;
        // An unset `session_summary` slot inherits the session model, as the title refresh does.
        let title_sampler = match self.resolve_slot_sampler("session_summary").await {
            Some((_, config)) => config,
            None => self.reconstruct_full_config().await,
        };
        let _ = self.notifications.persistence_tx.send(
            crate::session::persistence::PersistenceMsg::TitleSampler(Box::new(title_sampler)),
        );
        let spec = &self.rebuild_spec;
        let Some(new) = web_search else {
            return;
        };
        let Some(new_key) = new.api_key.clone() else {
            return;
        };
        if spec.build_settings.get().disable_web_search {
            return;
        }
        let alpha_test_key = self
            .chat_state_handle
            .get_credentials()
            .await
            .alpha_test_key;
        let mut rebuild = false;
        spec.web_search_config.update(|config| match config {
            WebSearchConfig::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                ..
            } => {
                if *model != new.model || *base_url != new.base_url {
                    *api_key = new_key;
                    *base_url = new.base_url.clone();
                    *model = new.model.clone();
                    *extra_headers = new.extra_headers.clone();
                    rebuild = true;
                }
            }
            WebSearchConfig::Disabled => {
                let domains = spec.build_settings.get().web_search_domains;
                *config = WebSearchConfig::Enabled {
                    api_key: new_key,
                    base_url: new.base_url.clone(),
                    model: new.model.clone(),
                    extra_headers: new.extra_headers.clone(),
                    alpha_test_key,
                    allowed_domains: domains.as_ref().and_then(|d| d.allowed_domains.clone()),
                    excluded_domains: domains.as_ref().and_then(|d| d.excluded_domains.clone()),
                };
                rebuild = true;
            }
            // A Kagi search uses no model.
            WebSearchConfig::Kagi { .. } => {}
        });
        if rebuild {
            tracing::info!(
                session_id = %self.session_info.id.0,
                model = %new.model,
                "web search model reloaded from config"
            );
            self.settings_rebuild_pending.store(true, Ordering::Relaxed);
            self.apply_pending_settings_rebuild().await;
        }
    }

    /// Apply the config-file values the session actor holds directly.
    async fn apply_runtime_settings(
        &self,
        settings: &crate::session::session_runtime_settings::SessionRuntimeSettings,
    ) {
        self.rebuild_spec
            .runtime_settings
            .update(|slot| *slot = Some(settings.clone()));
        self.sync_goal_harness();
        self.reload_model_slots();
        self.apply_auto_compact_threshold(settings).await;
    }

    async fn apply_auto_compact_threshold(
        &self,
        settings: &crate::session::session_runtime_settings::SessionRuntimeSettings,
    ) {
        let Some(sampling) = self.chat_state_handle.get_sampling_config().await else {
            return;
        };
        let models = self.models_manager.models();
        let model = crate::agent::config::find_model_by_id(&models, &sampling.model);
        let threshold = crate::util::config::resolve_auto_compact_threshold_percent_from_tiers(
            settings
                .auto_compact_threshold_user_per_model
                .get(&sampling.model)
                .copied(),
            settings.auto_compact_threshold_user_global,
            model.and_then(|entry| entry.info().auto_compact_threshold_percent),
            settings.auto_compact_threshold_remote_global,
        );
        let previous = self.compaction.threshold_percent.get();
        if previous != threshold {
            tracing::info!(
                session_id = %self.session_info.id.0,
                model = %sampling.model,
                old_threshold = previous,
                new_threshold = threshold,
                "auto_compact_threshold_percent updated from config"
            );
        }
        self.compaction.threshold_percent.set(threshold);
        self.rebuild_spec.compaction_policy.update(|policy| {
            policy.auto_compact_threshold_percent = u32::from(threshold);
        });
    }

    fn runtime_settings(
        &self,
    ) -> Option<crate::session::session_runtime_settings::SessionRuntimeSettings> {
        self.rebuild_spec.runtime_settings.get()
    }

    pub(crate) fn goal_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.goal_enabled, |settings| settings.goal_enabled)
    }

    pub(crate) fn goal_classifier_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.goal_classifier_enabled, |settings| {
                settings.goal_classifier_enabled
            })
    }

    pub(crate) fn goal_planner_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.goal_planner_enabled, |settings| {
                settings.goal_planner_enabled
            })
    }

    pub(crate) fn goal_summary_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.goal_summary_enabled, |settings| {
                settings.goal_summary_enabled
            })
    }

    pub(crate) fn goal_use_current_model_only_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.goal_use_current_model_only, |settings| {
                settings.goal_use_current_model_only
            })
    }

    pub(crate) fn goal_verifier_skeptic_count_setting(&self) -> u32 {
        self.runtime_settings()
            .map_or(self.goal_verifier_skeptic_count, |settings| {
                settings.goal_verifier_skeptic_count
            })
    }

    pub(crate) fn goal_classifier_max_runs_setting(&self) -> u32 {
        self.runtime_settings()
            .map_or(self.goal_classifier_max_runs, |settings| {
                settings.goal_classifier_max_runs
            })
    }

    pub(crate) fn goal_strategist_every_setting(&self) -> u32 {
        self.runtime_settings()
            .map_or(self.goal_strategist_every, |settings| {
                settings.goal_strategist_every
            })
    }

    pub(crate) fn goal_reverify_after_setting(&self) -> u32 {
        self.runtime_settings()
            .map_or(self.goal_reverify_after, |settings| {
                settings.goal_reverify_after
            })
    }

    pub(crate) fn background_workflows_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.background_workflows_enabled, |settings| {
                settings.background_workflows_enabled
            })
    }

    pub(crate) fn turn_summary_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.turn_summary_enabled, |settings| {
                settings.turn_summary_enabled
            })
    }

    pub(crate) fn title_refresh_enabled_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.title_refresh_enabled, |settings| {
                settings.title_refresh_enabled
            })
    }

    pub(crate) fn compaction_mode_setting(&self) -> xai_chat_state::CompactionMode {
        self.runtime_settings()
            .map_or(self.compaction.compaction_mode, |settings| {
                settings.compaction_mode
            })
    }

    pub(crate) fn compaction_verbatim_input_setting(&self) -> bool {
        self.runtime_settings()
            .map_or(self.compaction.verbatim_input, |settings| {
                settings.compaction_verbatim_input
            })
    }

    pub(crate) fn compaction_tool_choice_setting(
        &self,
    ) -> crate::util::config::CompactionToolChoice {
        self.runtime_settings()
            .map_or(self.compaction.tool_choice, |settings| {
                settings.compaction_tool_choice
            })
    }

    pub(crate) fn long_reasoning_reminder_setting(
        &self,
    ) -> crate::session::long_reasoning_reminder::LongReasoningReminder {
        self.runtime_settings()
            .map_or(self.long_reasoning_reminder, |settings| {
                settings.long_reasoning_reminder
            })
    }

    pub(crate) fn doom_loop_recovery_setting(
        &self,
    ) -> Option<xai_grok_sampling_types::DoomLoopRecoveryPolicy> {
        self.runtime_settings()
            .map_or(self.doom_loop_recovery, |settings| {
                settings.doom_loop_recovery
            })
    }

    pub(crate) fn transient_retry_enabled_setting(&self) -> bool {
        if self.startup_hints.is_subagent {
            return self.transient_retry_enabled;
        }
        self.runtime_settings()
            .map_or(self.transient_retry_enabled, |settings| {
                settings.transient_retry_enabled
            })
    }

    /// Copy the rebuild slot's gates onto the live agent. A task on this thread can hold the
    /// agent across an await, so retry until it lets go.
    fn apply_reminder_policy_when_free(self: &Arc<Self>) {
        if self.try_apply_reminder_policy() {
            return;
        }
        let session = Arc::clone(self);
        xai_spawn::spawn_local(async move {
            while !session.try_apply_reminder_policy() {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });
    }

    fn try_apply_reminder_policy(&self) -> bool {
        let Ok(mut agent) = self.agent.try_borrow_mut() else {
            return false;
        };
        let latest = self.rebuild_spec.reminder_policy.get();
        let policy = agent.reminder_policy_mut();
        policy.stop_gate_unfinished_todos = latest.stop_gate_unfinished_todos;
        policy.stop_gate_ci_failing = latest.stop_gate_ci_failing;
        policy.todo_structure = latest.todo_structure;
        policy.split_joined_commands = latest.split_joined_commands;
        true
    }

    /// Rebuild the agent from the reloaded spec. A running turn keeps its agent, and the run
    /// loop calls this again when the turn ends.
    pub(crate) async fn apply_pending_settings_rebuild(&self) {
        if !self.settings_rebuild_pending.load(Ordering::Relaxed)
            || self.state.lock().await.running_task.is_some()
        {
            return;
        }
        self.settings_rebuild_pending
            .store(false, Ordering::Relaxed);
        let (definition, label) = {
            let agent = self.agent.borrow();
            (
                agent.definition().clone(),
                agent.prompt_context().system_prompt_label.clone(),
            )
        };
        if let Err(error) = self
            .handle_rebuild_agent_for_definition(definition, false, label)
            .await
        {
            tracing::error!(
                session_id = %self.session_info.id.0,
                ?error,
                "settings reload: the agent rebuild failed; the session keeps its tools from before the change"
            );
        }
    }
}
