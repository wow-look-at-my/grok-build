use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info};

use xai_grok_login::{GrokAuth, read_auth_json};

use super::watcher::ConfigChangeEvent;

/// Typed, `Send`-safe messages for the agent to apply inside its `LocalSet`.
#[derive(Debug)]
pub enum ConfigUpdate {
    /// New auth credentials from disk.
    Auth(Box<GrokAuth>),
    /// Auth scope was removed (user logged out).
    AuthCleared,
    /// A **broadcast** MCP reload; it applies to every active session regardless of cwd. Fires for cases: The global `mcp.servers` object in `~/.grok/config.json` changed. The user's home-level `~/.claude.json` changed.
    /// `load_claude_json_mcp_servers_as_configs` reads this file for every session, so the reload cannot be narrowed by cwd.
    /// to matching cwds. Those are `<cwd>/.grok/config.json`, `<cwd>/.mcp.json`, and the project-level `<cwd>/.claude.json`.
    McpServersChanged,
    /// A **project-scoped** MCP config file changed. The agent should reload MCP only for sessions whose cwd matches `cwd` (or sits beneath it).
    /// Strictly additive to [`Self::McpServersChanged`]: the unit variant continues to fire for global-config edits. The two cases are split so per-project reloads don't thrash unrelated sessions.
    ProjectMcpServersChanged {
        /// The project root whose `.grok/`, `.mcp.json`, or `.claude.json` file was edited.
        /// Sessions whose cwd equals this path, or is a descendant of it, are the reload targets.
        cwd: PathBuf,
    },
    /// Updated memory config (boxed to avoid large enum variant).
    Memory(Box<crate::config::MemoryConfig>),
    /// Updated skills discovery config.
    Skills(xai_grok_agent::prompt::skills::SkillsConfig),
    /// Updated `[compat]` vendor-compatibility config.
    /// It is applied on the next agent (re)build, which re-resolves `compat_resolved`.
    Compat(Box<xai_grok_tools::types::compat::CompatConfigToml>),
    /// The agent should re-resolve its model list (BYOK models added/removed, default or surprise changed).
    ModelsChanged,
    /// `~/.grok/models_cache.json` was rewritten on disk (possibly by another grok process sharing the home dir). The agent should consult the cache via `ModelsManager::reload_from_disk_cache`.
    /// That method content-dedupes self-writes (`persist` / `renew_ttl`) before applying.
    /// The variant carries no payload: validation (TTL, version, auth method) requires `ModelsManager` state the reloader doesn't have.
    ModelsCacheChanged,
    /// A key the output-rate floor resolves from changed. Every resident session re-reads its floor.
    OutputRateFloorChanged,
    /// `[ui].thinking_summaries` or a `[ui].thinking_summary_history_*` key changed. Every resident session re-reads them.
    ThinkingSummariesChanged,
    /// `[features].two_pass_compaction` or `[features].compact_on_model_switch` changed. Every resident session re-reads them.
    CompactionFeaturesChanged,
    /// A setting that a session reads when it starts changed. Every session re-reads them.
    SessionSettingsChanged,
    /// Updated UI settings; the agent broadcasts `example.invalid/config_changed` to IPC clients.
    Ui { theme: Option<String>, yolo: bool },
}

/// Runs on `tokio::spawn` (`Send`).
/// Receives raw [`ConfigChangeEvent`]s from the file watcher and diffs them against last-known state.
/// It then sends [`ConfigUpdate`] messages to the agent via an `mpsc` channel.
pub(crate) struct ConfigReloader {
    last_auth_key_hash: u64,
    last_global_config: toml::Value,
    last_effective_config: toml::Value,
    /// Per-cwd content hash of the project MCP config files.
    /// It drops redundant `ProjectMcpServersChanged` dispatches on mtime-only touches (see `hash_project_mcp_config`).
    last_project_mcp_hashes: HashMap<PathBuf, u64>,
    grok_home: PathBuf,
    auth_scope: String,
    remote_settings: Option<crate::util::config::RemoteSettings>,
    config_update_tx: mpsc::UnboundedSender<ConfigUpdate>,
}

impl ConfigReloader {
    pub(crate) fn new(
        grok_home: PathBuf,
        initial_auth_key_hash: u64,
        initial_config: toml::Value,
        auth_scope: String,
        remote_settings: Option<crate::util::config::RemoteSettings>,
        config_update_tx: mpsc::UnboundedSender<ConfigUpdate>,
    ) -> Self {
        let last_effective_config =
            crate::config::load_effective_config().unwrap_or_else(|_| initial_config.clone());
        Self {
            last_auth_key_hash: initial_auth_key_hash,
            last_global_config: initial_config,
            last_effective_config,
            last_project_mcp_hashes: HashMap::new(),
            grok_home,
            auth_scope,
            remote_settings,
            config_update_tx,
        }
    }

    /// Main loop. Batches all events from each debounce tick before processing.
    pub(crate) async fn run(
        mut self,
        mut events: mpsc::UnboundedReceiver<ConfigChangeEvent>,
        cancel: CancellationToken,
    ) {
        loop {
            let first = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                evt = events.recv() => match evt {
                    Some(e) => e,
                    None => break,
                },
            };

            // Drain additional events that arrived in the same tick
            let mut batch = vec![first];
            while let Ok(evt) = events.try_recv() {
                batch.push(evt);
            }

            let has_auth = batch
                .iter()
                .any(|e| matches!(e, ConfigChangeEvent::AuthChanged));
            let has_global_config = batch
                .iter()
                .any(|e| matches!(e, ConfigChangeEvent::GlobalConfigChanged));
            let has_project_config = batch
                .iter()
                .any(|e| matches!(e, ConfigChangeEvent::ProjectConfigChanged { .. }));
            // `~/.claude.json` is loaded by every session (it does NOT live in a project root)
            // Its reload must broadcast through the legacy unit `McpServersChanged` arm
            // Routing it through the per-cwd variant would silently miss sessions outside `$HOME`
            let has_home_claude_json = batch
                .iter()
                .any(|e| matches!(e, ConfigChangeEvent::HomeClaudeJsonChanged));
            let has_models_cache = batch
                .iter()
                .any(|e| matches!(e, ConfigChangeEvent::ModelsCacheChanged));
            let has_config = has_global_config || has_project_config;

            // Collect the unique cwds whose project files changed to emit one `ConfigUpdate::ProjectMcpServersChanged { cwd }` per project root
            // The legacy unit `McpServersChanged` swept every session instead
            let project_cwds = collect_project_cwds(&batch);

            if has_auth {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reload_auth()));
                match result {
                    Ok(Err(e)) => {
                        error!(error = %e, "auth hot-reload failed, keeping previous credentials");
                        // Whole-file deletion (NotFound) and corrupt JSON land here
                        // The resulting memory/disk divergence must be visible in unified.jsonl
                        let path = self.grok_home.join("auth.json");
                        xai_grok_telemetry::unified_log::error(
                            "auth reload: auth.json unreadable, keeping previous credentials",
                            None,
                            Some(serde_json::json!({
                                "error": e.to_string(),
                                "path": path.display().to_string(),
                                "path_exists": path.exists(),
                            })),
                        );
                    }
                    Err(_) => {
                        error!("panic in auth reload handler, keeping previous credentials");
                    }
                    Ok(Ok(())) => {}
                }
            }

            if has_config {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reload_config()));
                match result {
                    Ok(Err(e)) => {
                        error!(error = %e, "config hot-reload failed, keeping last-known-good");
                    }
                    Err(_) => {
                        error!("panic in config reload handler, keeping last-known-good");
                    }
                    Ok(Ok(())) => {}
                }
            }

            // No unit `McpServersChanged` is emitted here for project `.mcp.json`/`.claude.json` changes
            // `collect_project_cwds` already includes every `McpConfigChanged` path in `project_cwds`, so a separate emit would double-dispatch
            // Global `[mcp_servers]` edits are dispatched inside `reload_config`

            // Home-level `~/.claude.json` must broadcast to every session through the unit variant
            // Sessions outside `$HOME` would otherwise be silently skipped by the per-cwd `cwd_matches` filter
            if has_home_claude_json {
                info!("~/.claude.json change detected — broadcasting MCP reload");
                let _ = self.config_update_tx.send(ConfigUpdate::McpServersChanged);
            }

            // Pass-through (no toml diff is possible here): `ModelsManager::reload_from_disk_cache` dedupes against the in-memory content
            if has_models_cache {
                debug!("models_cache.json change detected — forwarding to agent");
                let _ = self.config_update_tx.send(ConfigUpdate::ModelsCacheChanged);
            }

            // Fan out one `ProjectMcpServersChanged { cwd }` per affected project root
            // The legacy unit `McpServersChanged` above stays for global-config edits; both variants can fire in the same tick (e.g. `~/.grok/config.json` AND `<cwd>/.mcp.json` edited together).
            for cwd in project_cwds {
                // Skip the dispatch when the project config bytes are unchanged (the watcher fires on mtime-only touches)
                // On any uncertainty we dispatch; see `hash_project_mcp_config`
                let new_hash = hash_project_mcp_config(&cwd);
                let unchanged = match (new_hash, self.last_project_mcp_hashes.get(&cwd)) {
                    (Some(new), Some(&prev)) => new == prev,
                    _ => false,
                };
                if unchanged {
                    debug!(
                        cwd = %cwd.display(),
                        "project MCP config event with unchanged content, skipping reload"
                    );
                    continue;
                }
                if let Some(h) = new_hash {
                    self.last_project_mcp_hashes.insert(cwd.clone(), h);
                }
                info!("project MCP config change detected");
                let _ = self
                    .config_update_tx
                    .send(ConfigUpdate::ProjectMcpServersChanged { cwd });
            }
        }
    }

    pub(crate) fn reload_auth(&mut self) -> anyhow::Result<()> {
        let auth_path = self.grok_home.join("auth.json");
        let store = read_auth_json(&auth_path)?;

        match xai_grok_login::lookup_auth(&store, &self.auth_scope) {
            Some(auth) => {
                let new_hash = hash_auth_key(&auth.key);

                if new_hash == self.last_auth_key_hash {
                    debug!("auth.json changed but token key is identical, skipping");
                    return Ok(());
                }

                self.last_auth_key_hash = new_hash;
                let _ = self
                    .config_update_tx
                    .send(ConfigUpdate::Auth(Box::new(auth.clone())));
                info!("auth token change detected, sent update to agent");
            }
            None => {
                if self.last_auth_key_hash != 0 {
                    self.last_auth_key_hash = 0;
                    let _ = self.config_update_tx.send(ConfigUpdate::AuthCleared);
                    info!("auth scope removed from auth.json, sent clear to agent");
                    // AuthCleared makes the agent drop in-memory credentials
                    // Record what the reloader saw so "entry removed" is distinguishable from "file deleted" (the Err path)
                    xai_grok_telemetry::unified_log::warn(
                        "auth reload: scope entry gone, sending AuthCleared",
                        None,
                        Some(serde_json::json!({
                            "scope": &self.auth_scope,
                            "scopes_on_disk": store.keys().collect::<Vec<_>>(),
                        })),
                    );
                }
            }
        }
        Ok(())
    }

    fn reload_config(&mut self) -> anyhow::Result<()> {
        // Project-scoped reloads are dispatched via `ProjectMcpServersChanged { cwd }` in the caller's `collect_project_cwds` fan-out
        // This function only needs to diff the global toml
        let new_global = match crate::config::load_from_disk() {
            Ok(v) => v,
            Err(e) => {
                error!(error = %e, "failed to parse config.json, keeping last-known-good");
                return Ok(());
            }
        };

        let mut accepted_effective = None;
        let mut new_memory = None;
        match crate::config::load_effective_config() {
            Ok(new_effective) => match changed_memory_config(
                &self.last_effective_config,
                &new_effective,
                self.remote_settings.as_ref(),
            ) {
                Ok(new_mem) => {
                    new_memory = new_mem;
                    accepted_effective = Some(new_effective);
                }
                Err(e) => {
                    error!(
                        error = %e,
                        "failed to parse the config, keeping the previous memory config"
                    );
                }
            },
            Err(e) => {
                error!(
                    error = %e,
                    "failed to load effective config, keeping previous memory config"
                );
            }
        }

        // The route table is process-wide, so no session has to be told.
        if self.last_global_config.get("model_providers") != new_global.get("model_providers") {
            info!("model provider change detected; publishing provider routes");
            crate::agent::model_route::publish_from_raw(&new_global);
        }

        for update in global_config_updates(&self.last_global_config, &new_global, new_memory) {
            let _ = self.config_update_tx.send(update);
        }

        self.last_global_config = new_global;
        if let Some(new_effective) = accepted_effective {
            self.last_effective_config = new_effective;
        }
        Ok(())
    }
}

/// Every update that a change of the global config from `old` to `new` sends, in send order.
/// `memory` is the memory config of the effective config when it changed.
pub(crate) fn global_config_updates(
    old: &toml::Value,
    new: &toml::Value,
    memory: Option<crate::config::MemoryConfig>,
) -> Vec<ConfigUpdate> {
    let mut updates = Vec::new();

    // The global `mcp_servers` table. A project file goes out as `ProjectMcpServersChanged`, see `collect_project_cwds`.
    if old.get("mcp_servers") != new.get("mcp_servers") {
        info!("Global MCP server config change detected");
        updates.push(ConfigUpdate::McpServersChanged);
    }

    if let Some(memory) = memory {
        info!("memory config change detected");
        updates.push(ConfigUpdate::Memory(Box::new(memory)));
    }

    let new_skills = parse_skills_config(new);
    if parse_skills_config(old) != new_skills {
        info!("skills config change detected");
        updates.push(ConfigUpdate::Skills(new_skills));
    }

    let new_compat = parse_compat_config(new);
    if parse_compat_config(old) != new_compat {
        info!("compat config change detected");
        updates.push(ConfigUpdate::Compat(Box::new(new_compat)));
    }

    if model_tables_changed(old, new) {
        info!("model config change detected");
        updates.push(ConfigUpdate::ModelsChanged);
    }

    if output_rate_floor_inputs(old) != output_rate_floor_inputs(new) {
        info!("output-rate floor config change detected");
        updates.push(ConfigUpdate::OutputRateFloorChanged);
    }

    if thinking_summary_inputs(old) != thinking_summary_inputs(new) {
        info!("thinking-summary config change detected");
        updates.push(ConfigUpdate::ThinkingSummariesChanged);
    }

    if compaction_feature_inputs(old) != compaction_feature_inputs(new) {
        info!("compaction feature config change detected");
        updates.push(ConfigUpdate::CompactionFeaturesChanged);
    }

    if session_setting_inputs(old) != session_setting_inputs(new) {
        info!("session settings config change detected");
        updates.push(ConfigUpdate::SessionSettingsChanged);
    }

    let new_ui = extract_ui_fields(new);
    if extract_ui_fields(old) != new_ui {
        info!("UI config change detected");
        updates.push(ConfigUpdate::Ui {
            theme: new_ui.0,
            yolo: new_ui.1,
        });
    }

    updates
}

/// True when a table that model resolution reads changed.
fn model_tables_changed(old: &toml::Value, new: &toml::Value) -> bool {
    ["model", "models", "model_groups", "subagents"]
        .iter()
        .any(|key| old.get(key) != new.get(key))
}

/// Every config value `Config::resolve_output_rate_floor` reads. A change to
/// any one of them changes some session's policy.
fn output_rate_floor_inputs(config: &toml::Value) -> [Option<&toml::Value>; 8] {
    let ui = config.get("ui");
    let ui_key = |key: &str| ui.and_then(|ui| ui.get(key));
    [
        ui_key("min_output_tokens_per_sec"),
        ui_key("output_rate_sustained_secs"),
        ui_key("output_rate_window_secs"),
        ui_key("output_rate_max_retries"),
        ui_key("ttft_timeout_secs"),
        config.get("output_rate_floor"),
        config.get("model"),
        config.get("model_providers"),
    ]
}

/// Every config value a session's thinking summaries read.
fn thinking_summary_inputs(config: &toml::Value) -> [Option<&toml::Value>; 3] {
    let ui = config.get("ui");
    let ui_key = |key: &str| ui.and_then(|ui| ui.get(key));
    [
        ui_key("thinking_summaries"),
        ui_key("thinking_summary_history_window_secs"),
        ui_key("thinking_summary_history_min_count"),
    ]
}

/// Every config value a session's compaction policy reloads.
fn compaction_feature_inputs(config: &toml::Value) -> [Option<&toml::Value>; 2] {
    let features = config.get("features");
    let feature_key = |key: &str| features.and_then(|features| features.get(key));
    [
        feature_key("two_pass_compaction"),
        feature_key("compact_on_model_switch"),
    ]
}

/// The internal config paths that `ReloadSessionSettings` resolves again: the
/// session policy keys and every generic config-file row the Settings sheet exposes.
const SESSION_SETTING_PATHS: &[&str] = &[
    "ui.stop_gate_unfinished_todos",
    "ui.stop_gate_ci_failing",
    "ui.split_and_tee_commands",
    "ui.remember_tool_approvals",
    "toolset.ask_user_question.timeout_enabled",
    "features.subagent_model_inheritance",
    "features.two_pass_compaction",
    "features.compact_on_model_switch",
    "features.support_permission",
    "features.non_git_warning",
    "features.managed_config",
    "features.title_refresh",
    "features.image_gen",
    "features.video_gen",
    "features.image_gen_model_override",
    "features.image_edit_model_override",
    "features.compaction_mode",
    "features.compaction_detail",
    "features.compaction_tool_choice",
    "features.mcp_liveness_watchers",
    "features.mcp_auto_restart",
    "features.turn_transient_retry",
    "features.mcp_push_server_status",
    "features.mcp_recursive_config_watch",
    "features.campaigns",
    "features.remember_mode",
    "features.remote_fetch",
    "features.zdr_access_enabled",
    "features.session_search",
    "features.lsp_tools",
    "features.web_fetch",
    "features.ask_user_question",
    "features.voice_mode",
    "features.write_file",
    "features.feedback",
    "features.feedback_trace_card",
    "features.turn_summary",
    "features.cancel_rewind",
    "features.compaction_verbatim_input",
    "features.backend_tools",
    "features.auto_wake",
    "features.subagent_worktree_snapshot",
    "features.active_agent_messages",
    "features.dock",
    "features.terminal_theme",
    "features.file_acceleration",
    "file_acceleration.routes",
    "tools.respect_gitignore",
    "tools.disable_zdr_incompatible_tools",
    "tools.media_gen.max_parallel_image_gen_calls",
    "tools.media_gen.max_parallel_video_gen_calls",
    "toolset.bash.timeout_secs",
    "toolset.bash.max_timeout_secs",
    "toolset.bash.output_byte_limit",
    "toolset.bash.cmd_prefix",
    "toolset.bash.auto_background_on_timeout",
    "toolset.bash.foreground_block_budget_ms",
    "toolset.bash.default_block_until_ms",
    "toolset.bash.allow_background_operator",
    "toolset.bash.login_shell_capture",
    "toolset.web_fetch.allow_local",
    "toolset.ask_user_question.timeout_secs",
    "toolset.file_toolset",
    "toolset.hashline.scheme",
    "toolset.hashline.hash_len",
    "toolset.hashline.chunk_size",
    "disable_web_search",
    "path_not_found_hints",
    "shell_environment_policy.inherit",
    "shell_environment_policy.ignore_default_excludes",
    "agent.name",
    "agent.definition",
    "agent.system_prompt_label",
    "subagents.enabled",
    "subagents.max_depth",
    "subagents.max_concurrent",
    "subagents.sampling_limit",
    "subagents.limit_behavior",
    "subagents.workflow_max_concurrent",
    "subagents.usage_frequency",
    "goal.enabled",
    "goal.classifier_enabled",
    "goal.planner_enabled",
    "goal.summary_enabled",
    "goal.use_current_model_only",
    "goal.follow_remote_role_models",
    "goal.verifier_count",
    "goal.classifier_max_runs",
    "goal.strategist_every",
    "goal.reverify_after",
    "auto_mode.enabled",
    "auto_mode.prompt_type",
    "auto_mode.classifier_model",
    "auto_mode.classify_timeout_ms",
    "auto_mode.reasoning_effort",
    "default_auto_mode",
    "workflows.enabled",
    "prompt_suggestions.enabled",
    "prompt_suggestions.max_output_tokens",
    "prompt_suggestions.temperature",
    "prompt_suggestions.reasoning_effort",
    "doom_loop_recovery.enabled",
    "doom_loop_recovery.max_threshold",
    "doom_loop_recovery.max_retries",
    "doom_loop_recovery.window_tokens",
    "long_reasoning_reminder.enabled",
    "long_reasoning_reminder.tokens",
    "long_reasoning_reminder.delay",
    "output_rate_floor.window_secs",
    "output_rate_floor.max_retries",
    "cursor_worker.auto_start",
    "cursor_worker.name",
    "cursor_worker.max_agents",
    "cursor_worker.any_repo",
    "cursor_worker.rewrite_shell_output",
    "models.default_reasoning_effort",
    "models.agent_type",
    "models.temperature",
    "models.top_p",
    "models.max_completion_tokens",
    "models.max_retries",
    "models.rate_limit_retry_threshold",
    "models.inference_idle_timeout_secs",
    "models.subagent_rate_limit_max_attempts",
    "models.stream_tool_calls",
    "pricing.lookup_enabled",
    "session.auto_compact_threshold_percent",
    "session.load_envrc",
    "compaction.pruning.enabled",
    "compaction.pruning.keep_last_n_turns",
    "compaction.pruning.soft_trim_threshold",
    "compaction.pruning.soft_trim_head",
    "compaction.pruning.soft_trim_tail",
    "compaction.pruning.hard_clear_age_turns",
    "repo_changes_dedup.enabled",
    "repo_changes_dedup.include_inline_fallback",
    "repo_changes_dedup.max_inline_bytes",
    "repo_changes_dedup.dedup_untracked",
    "repo_changes_dedup.dedup_binary",
    "repo_changes_dedup.untracked_max_bytes",
    "storage.cleanup_ttl_days",
    "harness.wait_for_uploads",
    "harness.upload_flush_timeout_secs",
    "relay.enabled",
    "cli.use_leader",
    "cli.worktree_type",
    "cli.session_registry",
    "cli.session_picker_grouped",
    "cli.grove",
    "cli.grove_worktree",
    "memory.embedding.provider",
    "memory.embedding.dimensions",
    "memory_v2.capture_status_enabled",
    "mcp.max_output_bytes",
    "mcp.startup_timeout_sec",
    "managed_mcps.enabled",
    "managed_mcps.gateway_tools_enabled",
    "sandbox.profile",
    "sandbox.auto_allow_bash",
    "worktree.auto_gc.enabled",
    "worktree.auto_gc.max_age_secs",
    "worktree.auto_gc.min_interval_secs",
    "worktree.auto_gc.dry_run",
    "worktree.auto_gc.include_orphan_snapshots",
    "worktree.auto_gc.include_rebuild",
    "worktree.auto_gc.rebuild_min_interval_secs",
    "compat.cursor.skills",
    "compat.cursor.rules",
    "compat.cursor.agents",
    "compat.cursor.mcps",
    "compat.cursor.hooks",
    "compat.cursor.sessions",
    "compat.claude.skills",
    "compat.claude.rules",
    "compat.claude.agents",
    "compat.claude.mcps",
    "compat.claude.hooks",
    "compat.claude.sessions",
];

fn value_at_path<'a>(config: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut cur = config;
    for segment in path.split('.') {
        cur = cur.as_table()?.get(segment)?;
    }
    Some(cur)
}

/// Every config value that `ReloadSessionSettings` resolves again.
pub(crate) fn session_setting_inputs(config: &toml::Value) -> Vec<Option<&toml::Value>> {
    SESSION_SETTING_PATHS
        .iter()
        .map(|path| value_at_path(config, path))
        .collect()
}

pub(crate) fn changed_memory_config(
    old_effective: &toml::Value,
    new_effective: &toml::Value,
    remote_settings: Option<&crate::util::config::RemoteSettings>,
) -> Result<Option<crate::config::MemoryConfig>, String> {
    let old_config = crate::agent::config::Config::new_from_toml_cfg(old_effective)?;
    let new_config = crate::agent::config::Config::new_from_toml_cfg(new_effective)?;
    let old_mem = old_config.resolve_memory(remote_settings);
    let new_mem = new_config.resolve_memory(remote_settings);
    Ok((old_mem != new_mem).then_some(new_mem))
}

/// Derive the unique project cwds whose files were touched in this debounce window. The run loop fans out one [`ConfigUpdate::ProjectMcpServersChanged`] per project root.
/// Emitting one legacy `McpServersChanged` instead would reload every active session. Order-preserving de-dup (a `Vec` rather than a `HashSet`) so the downstream emit order is deterministic in tests.
fn collect_project_cwds(batch: &[ConfigChangeEvent]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for evt in batch {
        let cwd = match evt {
            ConfigChangeEvent::ProjectConfigChanged { path } => {
                // <cwd>/.grok/config.json yields <cwd>
                path.parent()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
            }
            ConfigChangeEvent::McpConfigChanged { path } => {
                // <cwd>/.mcp.json or <cwd>/.claude.json yields <cwd>
                path.parent().map(|p| p.to_path_buf())
            }
            _ => None,
        };
        if let Some(cwd) = cwd
            && !out.contains(&cwd)
        {
            out.push(cwd);
        }
    }
    out
}

/// Content hash of the cwd-dependent MCP config files a `ProjectMcpServersChanged { cwd }` reload re-reads.
/// It walks ancestors up to the git root as the loaders do: `find_project_configs` for `.grok/config.json`, `find_mcp_json_files` for `.mcp.json`.
/// That keeps the hash from drifting from the set the merge actually reads; `<cwd>/.claude.json` (watched at the project root) is hashed too. Returns `None` on a non-`NotFound` read error so the caller dispatches rather than risk suppressing a real edit.
fn hash_project_mcp_config(cwd: &Path) -> Option<u64> {
    let mut paths = crate::config::find_project_configs(cwd);
    paths.extend(crate::util::config::find_mcp_json_files(cwd));
    paths.push(cwd.join(".claude.json"));

    let mut hasher = DefaultHasher::new();
    paths.len().hash(&mut hasher);
    for f in &paths {
        f.to_string_lossy().hash(&mut hasher);
        match std::fs::read(f) {
            Ok(bytes) => {
                1u8.hash(&mut hasher); // present
                bytes.hash(&mut hasher);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                0u8.hash(&mut hasher); // absent
            }
            Err(_) => return None, // can't read confidently, so dispatch
        }
    }
    Some(hasher.finish())
}

pub(crate) fn hash_auth_key(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// Extract the `[skills]` table from an effective config. Consumers: the reload dispatch above (change detection into `ConfigUpdate::Skills`) and `grok inspect` (via the `crate::config` re-export).
/// Both therefore honor the same paths/ignore/disabled as a live session. Session spawn parses the same table separately through the typed `Config.skills` (agent/config.rs).
/// Keep these in sync rather than adding a fourth parse path.
pub(crate) fn parse_skills_config(
    config: &toml::Value,
) -> xai_grok_agent::prompt::skills::SkillsConfig {
    config
        .get("skills")
        .and_then(|v| v.clone().try_into().ok())
        .unwrap_or_default()
}

fn parse_compat_config(config: &toml::Value) -> xai_grok_tools::types::compat::CompatConfigToml {
    config
        .get("compat")
        .and_then(|v| v.clone().try_into().ok())
        .unwrap_or_default()
}

fn extract_ui_fields(config: &toml::Value) -> (Option<String>, bool) {
    let ui = config.get("ui").and_then(|v| v.as_table());
    let theme = ui
        .and_then(|u| u.get("theme"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let yolo = ui
        .and_then(|u| u.get("yolo"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    (theme, yolo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use xai_grok_login::GrokAuth;

    fn make_auth(key: &str) -> GrokAuth {
        GrokAuth {
            key: key.to_string(),
            email: Some("test@test.com".to_string()),
            ..GrokAuth::test_default()
        }
    }

    #[tokio::test]
    async fn reloader_skips_unchanged_auth() {
        let tmp = tempfile::TempDir::new().unwrap();
        let auth = make_auth("same-key");
        let mut store = BTreeMap::new();
        let scope = "https://test.example.com".to_string();
        store.insert(scope.clone(), auth);
        let json = serde_json::to_string_pretty(&store).unwrap();
        std::fs::write(tmp.path().join("auth.json"), &json).unwrap();

        let initial_hash = hash_auth_key("same-key");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let mut reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            initial_hash,
            empty_config,
            scope,
            None,
            tx,
        );

        reloader.reload_auth().unwrap();
        assert!(
            rx.try_recv().is_err(),
            "should not send update when key is unchanged"
        );
    }

    #[tokio::test]
    async fn reloader_detects_new_auth_key() {
        let tmp = tempfile::TempDir::new().unwrap();
        let auth = make_auth("new-key");
        let mut store = BTreeMap::new();
        let scope = "https://test.example.com".to_string();
        store.insert(scope.clone(), auth);
        let json = serde_json::to_string_pretty(&store).unwrap();
        std::fs::write(tmp.path().join("auth.json"), &json).unwrap();

        let old_hash = hash_auth_key("old-key");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let mut reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            old_hash,
            empty_config,
            scope,
            None,
            tx,
        );

        reloader.reload_auth().unwrap();
        let update = rx.try_recv().expect("should send Auth update");
        assert!(
            matches!(update, ConfigUpdate::Auth(a) if a.key == "new-key"), // a is Box<GrokAuth>, Deref coercion
            "should contain new key"
        );
    }

    #[tokio::test]
    async fn reloader_detects_auth_cleared() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Write auth.json with a DIFFERENT scope; our scope is missing
        let auth = make_auth("other-key");
        let mut store = BTreeMap::new();
        store.insert("https://other.example.com".to_string(), auth);
        let json = serde_json::to_string_pretty(&store).unwrap();
        std::fs::write(tmp.path().join("auth.json"), &json).unwrap();

        let old_hash = hash_auth_key("had-a-key");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let mut reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            old_hash,
            empty_config,
            "https://test.example.com".to_string(),
            None,
            tx,
        );

        reloader.reload_auth().unwrap();
        let update = rx.try_recv().expect("should send AuthCleared");
        assert!(matches!(update, ConfigUpdate::AuthCleared));
    }

    #[tokio::test]
    async fn reloader_handles_malformed_auth_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("auth.json"), "not valid json{{{").unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let mut reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            0,
            empty_config,
            "https://test.example.com".to_string(),
            None,
            tx,
        );

        let result = reloader.reload_auth();
        assert!(result.is_err(), "malformed JSON should return error");
        assert!(
            rx.try_recv().is_err(),
            "should not send update on parse failure"
        );
    }

    #[tokio::test]
    async fn reloader_handles_missing_auth_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        // No auth.json written

        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let mut reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            0,
            empty_config,
            "https://test.example.com".to_string(),
            None,
            tx,
        );

        let result = reloader.reload_auth();
        assert!(result.is_err(), "missing file should return error");
        assert!(
            rx.try_recv().is_err(),
            "should not send update on missing file"
        );
    }

    /// `ModelsCacheChanged` is a pure pass-through: the reloader has no toml diff for it.
    /// The event must come through as `ConfigUpdate::ModelsCacheChanged` without touching auth or config state.
    #[tokio::test]
    async fn reloader_forwards_models_cache_changed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            0,
            empty_config,
            "https://test.example.com".to_string(),
            None,
            tx,
        );

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handle = xai_spawn::spawn(reloader.run(event_rx, cancel.clone()));

        event_tx
            .send(ConfigChangeEvent::ModelsCacheChanged)
            .unwrap();

        let update = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("should receive an update within 2s")
            .expect("update channel should remain open");
        assert!(matches!(update, ConfigUpdate::ModelsCacheChanged));

        cancel.cancel();
        let _ = handle.await;
    }

    /// A project event with unchanged bytes must not re-dispatch a reload; the first event and a later real edit must both dispatch.
    #[tokio::test]
    async fn reloader_dedupes_unchanged_project_mcp_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        let cwd = tmp.path().to_path_buf();
        let mcp_json = cwd.join(".mcp.json");
        std::fs::write(&mcp_json, r#"{"mcpServers":{}}"#).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let empty_config = toml::Value::Table(toml::map::Map::new());
        let reloader = ConfigReloader::new(
            tmp.path().to_path_buf(),
            0,
            empty_config,
            "https://test.example.com".to_string(),
            None,
            tx,
        );

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handle = xai_spawn::spawn(reloader.run(event_rx, cancel.clone()));

        let evt = || ConfigChangeEvent::McpConfigChanged {
            path: mcp_json.clone(),
        };

        // The first event dispatches (no prior hash for this cwd)
        event_tx.send(evt()).unwrap();
        let update = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("first event should dispatch within 2s")
            .expect("channel open");
        assert!(
            matches!(update, ConfigUpdate::ProjectMcpServersChanged { cwd: ref c } if *c == cwd),
            "first project event must dispatch"
        );

        // The second event carries identical bytes and must be suppressed
        event_tx.send(evt()).unwrap();
        let res = tokio::time::timeout(std::time::Duration::from_millis(400), rx.recv()).await;
        assert!(
            res.is_err(),
            "unchanged project config must not re-dispatch a reload"
        );

        // A real content change dispatches again
        std::fs::write(
            &mcp_json,
            r#"{"mcpServers":{"x":{"url":"http://localhost"}}}"#,
        )
        .unwrap();
        event_tx.send(evt()).unwrap();
        let update = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("changed content should dispatch within 2s")
            .expect("channel open");
        assert!(
            matches!(update, ConfigUpdate::ProjectMcpServersChanged { cwd: ref c } if *c == cwd),
            "changed project config must dispatch"
        );

        cancel.cancel();
        let _ = handle.await;
    }

    /// `hash_project_mcp_config` is stable for identical content and changes on create/edit.
    #[test]
    fn hash_project_mcp_config_detects_create_and_change() {
        let tmp = tempfile::TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        let cwd = tmp.path();

        let empty = hash_project_mcp_config(cwd).expect("readable");
        assert_eq!(empty, hash_project_mcp_config(cwd).expect("stable"));

        std::fs::write(cwd.join(".mcp.json"), "a").unwrap();
        let created = hash_project_mcp_config(cwd).expect("readable");
        assert_ne!(empty, created, "creating a config file changes the hash");

        std::fs::write(cwd.join(".mcp.json"), "b").unwrap();
        let changed = hash_project_mcp_config(cwd).expect("readable");
        assert_ne!(created, changed, "editing content changes the hash");
    }

    /// The hash must reflect ancestor `.grok/config.toml` and `.mcp.json` under `cwd`; otherwise an ancestor edit would be wrongly suppressed.
    #[test]
    fn hash_project_mcp_config_covers_ancestors() {
        let tmp = tempfile::TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        let child = tmp.path().join("a").join("b");
        std::fs::create_dir_all(&child).unwrap();

        let h0 = hash_project_mcp_config(&child).expect("readable");

        std::fs::write(tmp.path().join(".mcp.json"), "a").unwrap();
        let h1 = hash_project_mcp_config(&child).expect("readable");
        assert_ne!(h0, h1, "ancestor .mcp.json create must change the hash");

        std::fs::write(tmp.path().join(".mcp.json"), "b").unwrap();
        let h2 = hash_project_mcp_config(&child).expect("readable");
        assert_ne!(h1, h2, "ancestor .mcp.json edit must change the hash");

        std::fs::create_dir_all(tmp.path().join(".grok")).unwrap();
        std::fs::write(tmp.path().join(".grok").join("config.toml"), "x = 1").unwrap();
        let h3 = hash_project_mcp_config(&child).expect("readable");
        assert_ne!(
            h2, h3,
            "ancestor .grok/config.toml create must change the hash"
        );
    }

    #[test]
    fn parse_skills_config_empty() {
        let config = toml::Value::Table(toml::map::Map::new());
        let skills = parse_skills_config(&config);
        assert_eq!(
            skills,
            xai_grok_agent::prompt::skills::SkillsConfig::default()
        );
    }

    #[test]
    fn parse_skills_config_with_paths() {
        let config: toml::Value = toml::from_str(
            r#"
[skills]
paths = ["/home/user/.grok/skills"]
ignore = ["/tmp"]
"#,
        )
        .unwrap();
        let skills = parse_skills_config(&config);
        assert_eq!(skills.paths, vec!["/home/user/.grok/skills".to_string()]);
        assert_eq!(skills.ignore, vec!["/tmp".to_string()]);
    }

    #[test]
    fn memory_config_diff_detects_an_embedding_model_change() {
        let a: toml::Value = toml::from_str("[memory.embedding]\nmodel = \"a\"").unwrap();
        let b: toml::Value = toml::from_str("[memory.embedding]\nmodel = \"b\"").unwrap();

        let old = crate::agent::config::Config::new_from_toml_cfg(&a)
            .unwrap()
            .resolve_memory(None);
        let new = crate::agent::config::Config::new_from_toml_cfg(&b)
            .unwrap()
            .resolve_memory(None);
        assert_ne!(old, new, "should detect the model change");
    }

    #[test]
    fn memory_config_diff_rejects_invalid_typed_memory_without_advancing() {
        let old: toml::Value = toml::from_str("[memory.embedding]\ndimensions = 6").unwrap();
        let invalid: toml::Value =
            toml::from_str("[memory.embedding]\ndimensions = \"many\"").unwrap();
        assert!(changed_memory_config(&old, &invalid, None).is_err());
    }

    #[test]
    fn extract_ui_fields_empty() {
        let config = toml::Value::Table(toml::map::Map::new());
        let (theme, yolo) = extract_ui_fields(&config);
        assert_eq!(theme, None);
        assert!(!yolo);
    }

    #[test]
    fn extract_ui_fields_with_values() {
        let config: toml::Value = toml::from_str(
            r#"
[ui]
theme = "dark"
yolo = true
"#,
        )
        .unwrap();
        let (theme, yolo) = extract_ui_fields(&config);
        assert_eq!(theme.as_deref(), Some("dark"));
        assert!(yolo);
    }

    #[test]
    fn output_rate_floor_inputs_see_every_rate_key_and_nothing_else() {
        let base: toml::Value = toml::from_str("[ui]\ntheme = \"dark\"").unwrap();
        for changed in [
            "[ui]\ntheme = \"dark\"\nmin_output_tokens_per_sec = 5",
            "[ui]\ntheme = \"dark\"\noutput_rate_sustained_secs = 5",
            "[ui]\ntheme = \"dark\"\noutput_rate_window_secs = 5",
            "[ui]\ntheme = \"dark\"\noutput_rate_max_retries = 5",
            "[ui]\ntheme = \"dark\"\n[output_rate_floor]\nmax_retries = 1",
            "[ui]\ntheme = \"dark\"\n[model.slow]\nmin_output_tokens_per_sec = 3.0",
            "[ui]\ntheme = \"dark\"\n[model_providers.local]\nmin_output_tokens_per_sec = 3.0",
            "[ui]\ntheme = \"dark\"\nttft_timeout_secs = 30",
            "[ui]\ntheme = \"dark\"\n[model.slow]\nttft_timeout_secs = 30",
            "[ui]\ntheme = \"dark\"\n[model_providers.local]\nttft_timeout_secs = 30",
        ] {
            let other: toml::Value = toml::from_str(changed).unwrap();
            assert_ne!(
                output_rate_floor_inputs(&base),
                output_rate_floor_inputs(&other),
                "{changed}"
            );
        }
        let unrelated: toml::Value = toml::from_str("[ui]\ntheme = \"light\"").unwrap();
        assert_eq!(
            output_rate_floor_inputs(&base),
            output_rate_floor_inputs(&unrelated)
        );
    }

    #[test]
    fn thinking_summary_inputs_see_every_summary_key_and_nothing_else() {
        let base: toml::Value = toml::from_str("[ui]\ntheme = \"dark\"").unwrap();
        for changed in [
            "[ui]\ntheme = \"dark\"\nthinking_summaries = false",
            "[ui]\ntheme = \"dark\"\nthinking_summary_history_window_secs = 30",
            "[ui]\ntheme = \"dark\"\nthinking_summary_history_min_count = 2",
        ] {
            let other: toml::Value = toml::from_str(changed).unwrap();
            assert_ne!(
                thinking_summary_inputs(&base),
                thinking_summary_inputs(&other),
                "{changed}"
            );
        }
        let unrelated: toml::Value = toml::from_str("[ui]\ntheme = \"light\"").unwrap();
        assert_eq!(
            thinking_summary_inputs(&base),
            thinking_summary_inputs(&unrelated)
        );
    }

    #[test]
    fn session_setting_inputs_see_every_setting_a_session_reads_at_start() {
        let base: toml::Value = toml::from_str("[ui]\ntheme = \"dark\"").unwrap();
        for changed in [
            "[ui]\ntheme = \"dark\"\nstop_gate_unfinished_todos = false",
            "[ui]\ntheme = \"dark\"\nstop_gate_ci_failing = false",
            "[ui]\ntheme = \"dark\"\nsplit_and_tee_commands = true",
            "[ui]\ntheme = \"dark\"\nremember_tool_approvals = false",
            "[ui]\ntheme = \"dark\"\n[toolset.ask_user_question]\ntimeout_enabled = false",
            "[ui]\ntheme = \"dark\"\n[features]\nsubagent_model_inheritance = true",
            "[ui]\ntheme = \"dark\"\n[features]\ntwo_pass_compaction = false",
            "[ui]\ntheme = \"dark\"\n[features]\ncompact_on_model_switch = true",
        ] {
            let other: toml::Value = toml::from_str(changed).unwrap();
            assert_ne!(
                session_setting_inputs(&base),
                session_setting_inputs(&other),
                "{changed}"
            );
        }
        let unrelated: toml::Value = toml::from_str("[ui]\ntheme = \"light\"").unwrap();
        assert_eq!(
            session_setting_inputs(&base),
            session_setting_inputs(&unrelated)
        );
    }

    #[test]
    fn compaction_feature_inputs_see_both_flags_and_nothing_else() {
        let base: toml::Value = toml::from_str("[features]\nsession_recap = true").unwrap();
        for changed in [
            "[features]\nsession_recap = true\ntwo_pass_compaction = false",
            "[features]\nsession_recap = true\ncompact_on_model_switch = true",
        ] {
            let other: toml::Value = toml::from_str(changed).unwrap();
            assert_ne!(
                compaction_feature_inputs(&base),
                compaction_feature_inputs(&other),
                "{changed}"
            );
        }
        let unrelated: toml::Value = toml::from_str("[features]\nsession_recap = false").unwrap();
        assert_eq!(
            compaction_feature_inputs(&base),
            compaction_feature_inputs(&unrelated)
        );
    }

    /// A slot row in the settings modal writes `[models]` or
    /// `[model_groups]`. Either write must reach running sessions.
    #[test]
    fn model_tables_changed_sees_every_model_table_and_nothing_else() {
        let base: toml::Value = toml::from_str("[ui]\ntheme = \"dark\"").unwrap();
        for changed in [
            "[ui]\ntheme = \"dark\"\n[models]\ncompaction = \"m\"",
            "[ui]\ntheme = \"dark\"\n[model_groups.summaries]\nmodel = \"m\"",
            "[ui]\ntheme = \"dark\"\n[model.local]\nmodel = \"m\"",
        ] {
            let other: toml::Value = toml::from_str(changed).unwrap();
            assert!(model_tables_changed(&base, &other), "{changed}");
        }
        let unrelated: toml::Value = toml::from_str("[ui]\ntheme = \"light\"").unwrap();
        assert!(!model_tables_changed(&base, &unrelated));
    }

    #[test]
    fn extract_ui_fields_diff_detects_theme_change() {
        let a: toml::Value = toml::from_str("[ui]\ntheme = \"light\"").unwrap();
        let b: toml::Value = toml::from_str("[ui]\ntheme = \"dark\"").unwrap();
        assert_ne!(extract_ui_fields(&a), extract_ui_fields(&b));
    }

    #[test]
    fn extract_ui_fields_diff_detects_yolo_change() {
        let a: toml::Value = toml::from_str("[ui]\nyolo = false").unwrap();
        let b: toml::Value = toml::from_str("[ui]\nyolo = true").unwrap();
        assert_ne!(extract_ui_fields(&a), extract_ui_fields(&b));
    }

    #[test]
    fn models_changed_detects_new_byok_model() {
        let a = toml::Value::Table(toml::map::Map::new());
        let b: toml::Value = toml::from_str(
            r#"
[model.my-custom]
model = "grok-4.5"
base_url = "https://api.example.com/v1"
"#,
        )
        .unwrap();
        assert_ne!(a.get("model"), b.get("model"));
    }

    #[test]
    fn models_changed_detects_default_change() {
        let a: toml::Value = toml::from_str("[models]\ndefault = \"grok-code-fast-1\"").unwrap();
        let b: toml::Value = toml::from_str("[models]\ndefault = \"grok-code-slow-1\"").unwrap();
        assert_ne!(a.get("models"), b.get("models"));
    }

    #[test]
    fn mcp_servers_changed_detects_new_server() {
        let a = toml::Value::Table(toml::map::Map::new());
        let b: toml::Value = toml::from_str(
            r#"
[mcp_servers.test]
command = "/bin/test"
"#,
        )
        .unwrap();
        assert_ne!(a.get("mcp_servers"), b.get("mcp_servers"));
    }

    /// `ConfigUpdate::ProjectMcpServersChanged { cwd }` must be a distinct variant from the unit `McpServersChanged`.
    /// The two paths then route through different match arms in `app.rs`.
    /// This guards against an accidental merge that would force per-cwd reloads through the legacy sweep-all-sessions arm.
    #[test]
    fn project_variant_dispatches_separately() {
        let cwd = PathBuf::from("/tmp/proj-x");
        let global: ConfigUpdate = ConfigUpdate::McpServersChanged;
        let project = ConfigUpdate::ProjectMcpServersChanged { cwd: cwd.clone() };

        // Each variant must be matched by its own arm; fall-through would indicate a single arm handling both
        let mut routed_global = false;
        let mut routed_project = None;
        for u in [global, project] {
            match u {
                ConfigUpdate::McpServersChanged => routed_global = true,
                ConfigUpdate::ProjectMcpServersChanged { cwd } => routed_project = Some(cwd),
                _ => panic!("unexpected variant"),
            }
        }
        assert!(
            routed_global,
            "global variant must route through its own arm"
        );
        assert_eq!(routed_project.as_deref(), Some(cwd.as_path()));
    }

    /// `HomeClaudeJsonChanged` must NOT contribute a cwd to `collect_project_cwds`.
    /// Sessions outside `$HOME` would otherwise be silently skipped.
    /// The reloader broadcasts it via the unit `McpServersChanged` variant; this test locks that invariant at the helper layer.
    #[test]
    fn collect_project_cwds_excludes_home_claude_json() {
        let batch = vec![
            ConfigChangeEvent::HomeClaudeJsonChanged,
            ConfigChangeEvent::ProjectConfigChanged {
                path: PathBuf::from("/repo/x/.grok/config.toml"),
            },
        ];
        let cwds = collect_project_cwds(&batch);
        // Only the project entry contributes
        // The home-level `.claude.json` entry is silently dropped because it routes through the broadcast arm instead
        assert_eq!(cwds, vec![PathBuf::from("/repo/x")]);
    }

    /// `collect_project_cwds` extracts `<cwd>` from `ProjectConfigChanged` (`<cwd>/.grok/config.toml`) and `McpConfigChanged` (`<cwd>/.mcp.json`).
    /// It de-duplicates while preserving order.
    #[test]
    fn collect_project_cwds_dedupes_and_extracts() {
        let batch = vec![
            ConfigChangeEvent::ProjectConfigChanged {
                path: PathBuf::from("/repo/a/.grok/config.toml"),
            },
            ConfigChangeEvent::McpConfigChanged {
                path: PathBuf::from("/repo/a/.mcp.json"),
            },
            ConfigChangeEvent::ProjectConfigChanged {
                path: PathBuf::from("/repo/b/.grok/config.toml"),
            },
        ];
        let cwds = collect_project_cwds(&batch);
        assert_eq!(
            cwds,
            vec![PathBuf::from("/repo/a"), PathBuf::from("/repo/b")]
        );
    }

    #[test]
    fn mcp_servers_unchanged_same_config() {
        let cfg: toml::Value = toml::from_str(
            r#"
[mcp_servers.test]
command = "/bin/test"
"#,
        )
        .unwrap();
        assert_eq!(cfg.get("mcp_servers"), cfg.get("mcp_servers"));
    }
}
