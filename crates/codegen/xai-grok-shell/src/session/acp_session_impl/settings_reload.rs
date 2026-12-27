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
        let mut rebuild = settings.rebuild_config;
        if spec.reads_ui_config {
            spec.reminder_policy.update(|policy| {
                policy.stop_gate_unfinished_todos = settings.stop_gate_unfinished_todos;
                policy.stop_gate_ci_failing = settings.stop_gate_ci_failing;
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
        if !spec.web_search_allowed {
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
                let domains = spec.web_search_domains.as_ref();
                *config = WebSearchConfig::Enabled {
                    api_key: new_key,
                    base_url: new.base_url.clone(),
                    model: new.model.clone(),
                    extra_headers: new.extra_headers.clone(),
                    alpha_test_key,
                    allowed_domains: domains.and_then(|d| d.allowed_domains.clone()),
                    excluded_domains: domains.and_then(|d| d.excluded_domains.clone()),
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
