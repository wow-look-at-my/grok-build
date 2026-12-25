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

/// The keys of the rows that the registry writes out one by one.
pub fn static_row_keys() -> impl Iterator<Item = &'static str> {
    STATIC_ROWS.iter().map(|(key, _)| *key)
}

/// How a running agent takes a change to the row `row_key`, or `None` for a row this table does not know.
/// A model slot, a model group and a subagent type each write a model table, which the watcher reloads.
pub fn row_runtime(row_key: &str) -> Option<RowRuntime> {
    if let Some((_, runtime)) = STATIC_ROWS.iter().find(|(key, _)| *key == row_key) {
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
