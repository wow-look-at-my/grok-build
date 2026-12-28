//! Individual setting setters with persistence effects and toasts.

use super::ui::{refresh_open_settings_modals, save_success_toast};
use crate::app::actions::{Effect, ModelChoice};
use crate::app::app_view::{ActiveView, AppView};
use crate::settings::{FeatureOverrideState, PendingWrite};
use agent_client_protocol as acp;
use xai_grok_sampling_types::{RequestLane, RequestPriority};
use xai_grok_shell::agent::config::Feature;

/// Set multiline input mode: swap Enter and Shift+Enter behavior.
/// PAGER-OWNED: ephemeral, no `Effect::PersistSetting`.
/// On the agent view this is per-session (`AgentView::multiline_mode`); on the dashboard it lives on `DashboardState::multiline_mode`.
pub(in crate::app::dispatch) fn set_multiline_mode(app: &mut AppView, new: bool) -> Vec<Effect> {
    if matches!(app.active_view, ActiveView::AgentDashboard) {
        let Some(d) = app.dashboard.as_mut() else {
            return vec![];
        };
        if d.multiline_mode == new {
            return vec![];
        }
        d.multiline_mode = new;
        tracing::info!(
            target: "settings",
            key = "multiline_mode",
            value = new,
            surface = "dashboard",
            "setting changed",
        );
        app.show_toast(&save_success_toast("Multiline", new));
        return vec![];
    }

    let ActiveView::Agent(id) = app.active_view else {
        return vec![];
    };
    let Some(agent) = app.agents.get_mut(&id) else {
        return vec![];
    };
    if agent.multiline_mode == new {
        return vec![];
    }
    agent.multiline_mode = new;
    // Refresh modal snapshot so the indicator reflects the new value.
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "multiline_mode",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Multiline", new));
    vec![]
}

/// State-only mutation for `render_mermaid`: update the process-wide cache so every block picks up the new value on the next frame.
/// Rendering reads only the cache; the disk write goes through `PersistSetting`.
pub(super) fn set_render_mermaid_inner(app: &mut AppView, kind: crate::appearance::RenderMermaid) {
    crate::appearance::cache::set_render_mermaid(kind);
    // A message that is already drawn keeps its rows until its heights are invalid.
    invalidate_all_scrollback_heights(app);
}

/// Set how ` ```mermaid ` code blocks render (auto/on/off).
/// SHELL-OWNED: persisted to `[ui].render_mermaid` via `Effect::PersistSetting`.
/// The cache mirror is updated optimistically.
pub(in crate::app::dispatch) fn set_render_mermaid(
    app: &mut AppView,
    kind: crate::appearance::RenderMermaid,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_render_mermaid();
    if prev == kind {
        return vec![];
    }
    set_render_mermaid_inner(app, kind);
    // Refresh modal snapshot so the picker reflects the new value.
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "render_mermaid",
        value = kind.as_canonical(),
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Mermaid: {}", kind.as_canonical()));
    vec![Effect::PersistSetting {
        key: "render_mermaid",
        value: crate::settings::SettingValue::Enum(kind.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

/// Update the cache, then refold the "Sent to the model" rows of every live transcript.
pub(super) fn set_model_input_display_inner(
    app: &mut AppView,
    kind: crate::appearance::ModelInputDisplay,
) {
    let prev = crate::appearance::cache::load_model_input_display();
    crate::appearance::cache::set_model_input_display(kind);
    if prev == kind {
        return;
    }
    for agent in app.agents.values_mut() {
        agent.scrollback.apply_model_input_display_flip(prev, kind);
        for child in agent.subagent_views.values_mut() {
            child.scrollback.apply_model_input_display_flip(prev, kind);
        }
    }
}

/// Set how "Sent to the model" rows show (hidden/collapsed/expanded).
/// SHELL-OWNED: persisted to `[ui].model_input_display` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_model_input_display(
    app: &mut AppView,
    kind: crate::appearance::ModelInputDisplay,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_model_input_display();
    if prev == kind {
        return vec![];
    }
    set_model_input_display_inner(app, kind);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "model_input_display",
        value = kind.as_canonical(),
        "setting changed",
    );
    app.show_toast(&format!(
        "\u{2713} Sent to the model: {}",
        kind.as_canonical()
    ));
    vec![Effect::PersistSetting {
        key: "model_input_display",
        value: crate::settings::SettingValue::Enum(kind.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

/// Mirror the canonical mode into `app.current_ui` so `current_value_for`
/// stays in sync.
pub(super) fn set_hunk_tracker_mode_inner(app: &mut AppView, canonical: &str) {
    app.current_ui.hunk_tracker_mode = Some(canonical.to_string());
}

/// Set the hunk-tracker mode (registry-driven path).
/// SHELL-owned: persists to `[ui].hunk_tracker_mode` via `Effect::PersistSetting`.
/// `Effect::NotifyHunkTrackerMode` gives the mode to the agent, which sets it on every running session.
pub(in crate::app::dispatch) fn set_hunk_tracker_mode(
    app: &mut AppView,
    value: String,
) -> Vec<Effect> {
    let canonical = crate::settings::canonical_hunk_tracker_mode(Some(&value));
    let prev =
        crate::settings::canonical_hunk_tracker_mode(app.current_ui.hunk_tracker_mode.as_deref());
    if prev == canonical {
        return vec![];
    }
    set_hunk_tracker_mode_inner(app, canonical);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "hunk_tracker_mode", value = canonical, "setting changed");
    app.show_toast(&format!("\u{2713} Hunk tracker: {canonical}"));
    vec![
        Effect::NotifyHunkTrackerMode { mode: canonical },
        Effect::PersistSetting {
            key: "hunk_tracker_mode",
            value: crate::settings::SettingValue::Enum(canonical),
            rollback_value: crate::settings::SettingValue::Enum(prev),
        },
    ]
}

/// Mirror the canonical voice-capture mode into `app.current_ui` so `current_value_for` stays in sync.
/// Called by the commit path AND by [`apply_setting_rollback`](super::ui::apply_setting_rollback).
pub(super) fn set_voice_capture_mode_inner(app: &mut AppView, canonical: &str) {
    app.current_ui.voice_capture_mode = Some(canonical.to_string());
}

/// Set the voice-capture mode (`toggle` | `hold`).
/// SHELL-owned; persists to `[ui].voice_capture_mode` via `Effect::PersistSetting`.
/// The event loop reads the live value, so it takes effect on the next Ctrl+Space press (no restart).
pub(in crate::app::dispatch) fn set_voice_capture_mode(
    app: &mut AppView,
    value: String,
) -> Vec<Effect> {
    let canonical = crate::settings::canonical_voice_capture_mode(Some(&value));
    let prev =
        crate::settings::canonical_voice_capture_mode(app.current_ui.voice_capture_mode.as_deref());
    if prev == canonical {
        return vec![];
    }
    set_voice_capture_mode_inner(app, canonical);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "voice_capture_mode", value = canonical, "setting changed");
    app.show_toast(&format!("\u{2713} Voice capture: {canonical}"));
    vec![Effect::PersistSetting {
        key: "voice_capture_mode",
        value: crate::settings::SettingValue::Enum(canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev),
    }]
}

/// Mirror the voice-shortcut gate into `app.current_ui` and the process-global mirror.
/// The event-loop chord intercept reads the former live; key routing and view code without an `AppView` read the latter.
/// Called by the commit path AND by [`apply_setting_rollback`](super::ui::apply_setting_rollback).
pub(super) fn set_voice_keybind_enabled_inner(app: &mut AppView, new: bool) {
    app.current_ui.voice_keybind_enabled = Some(new);
    crate::app::VOICE_KEYBIND_ENABLED.store(new, std::sync::atomic::Ordering::Release);
}

/// Enable/disable the Ctrl+Space / F8 voice shortcut.
/// SHELL-owned; persists to `[ui].voice_keybind_enabled` via `Effect::PersistSetting`.
/// Only the chord is gated: `/voice`, Esc while listening, and the recording-row `[stop]` keep working.
pub(in crate::app::dispatch) fn set_voice_keybind_enabled(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev_state = app.current_ui.voice_keybind_enabled;
    let prev_effective = prev_state.unwrap_or(true);
    if prev_effective == new && prev_state.is_some() {
        return vec![];
    }
    set_voice_keybind_enabled_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "voice_keybind_enabled", value = new, "setting changed");
    app.show_toast(&save_success_toast("Voice shortcut", new));
    vec![Effect::PersistSetting {
        key: "voice_keybind_enabled",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev_effective),
    }]
}

/// Mirror the STT language preference into `app.current_ui` and `app.voice_config.language`.
/// The value may be the client-only `"auto"` sentinel; the voice crate resolves it at connect time.
/// Called by the commit path AND by [`apply_setting_rollback`].
pub(super) fn set_voice_stt_language_inner(app: &mut AppView, canonical: &str) {
    // Whether the effective language actually changes
    // Re-pinning an unset or non-canonical `[ui]` mirror to the language already in effect must not recycle the pipeline
    // That would cut off active dictation for nothing
    let language_changed =
        crate::settings::canonical_voice_stt_language(Some(&app.voice_config.language))
            != canonical;
    app.current_ui.voice_stt_language = Some(canonical.to_string());
    // Store the preference, not the resolved wire code, so `auto` re-resolves from the locale on each STT connect
    app.voice_config.language = canonical.to_string();
    // A running pipeline holds the VoiceConfig it was spawned with Shut it down so the next capture starts one with the new language (the event loop respawns lazily whenever `voice_cmd_tx` is None)
    // Shut it down so the next capture starts one with the new language (the event loop respawns lazily whenever `voice_cmd_tx` is None)
    // Tear down any in-flight session first so the mic indicator clears immediately and the pipeline's channel-close is not misreported as "pipeline ended"
    if language_changed && let Some(tx) = app.voice_cmd_tx.take() {
        app.voice_reset();
        let _ = tx.try_send(xai_grok_voice::VoiceCommand::Shutdown);
    }
}

/// Set the voice STT language.
/// SHELL-owned; persists to `[ui].voice_stt_language` via `Effect::PersistSetting`.
/// Live-applied to `voice_config` so the next capture picks it up (no restart).
pub(in crate::app::dispatch) fn set_voice_stt_language(
    app: &mut AppView,
    value: String,
) -> Vec<Effect> {
    let canonical = crate::settings::canonical_voice_stt_language(Some(&value));
    // `prev` is the live effective language so a failed persist rolls back to what's actually in effect
    let prev = crate::settings::canonical_voice_stt_language(Some(&app.voice_config.language));
    if prev == canonical && app.current_ui.voice_stt_language.as_deref() == Some(canonical) {
        return vec![];
    }
    set_voice_stt_language_inner(app, canonical);
    refresh_open_settings_modals(app);
    let effective = xai_grok_voice::language_for_api(canonical);
    tracing::info!(
        target: "settings",
        key = "voice_stt_language",
        value = canonical,
        effective,
        "setting changed"
    );
    let toast = if canonical == xai_grok_voice::STT_LANGUAGE_AUTO {
        format!("\u{2713} Voice language: System ({effective})")
    } else {
        let name = xai_grok_voice::stt_language_by_code(canonical).map_or(canonical, |l| l.name);
        format!("\u{2713} Voice language: {name}")
    };
    app.show_toast(&toast);
    vec![Effect::PersistSetting {
        key: "voice_stt_language",
        value: crate::settings::SettingValue::Enum(canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev),
    }]
}

/// Propagates to every in-process agent so background subagents and side panes pick up the change without restart.
/// The cache mirror lets new agents created later read the same value via `cache::load_vim_mode()` in `AgentView::new`.

/// Mirror the user-config layer in `current_ui` so the modal reflects it (the effective gate is resolved shell-side at session spawn).
pub(super) fn set_remember_tool_approvals_inner(app: &mut AppView, new: bool) {
    app.current_ui.remember_tool_approvals = Some(new);
}

/// SHELL-owned setter for `remember_tool_approvals`; persists via `Effect::PersistSetting`.
/// The shell's config watcher sets the gate of every running session.
pub(in crate::app::dispatch) fn set_remember_tool_approvals(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev_state = app.current_ui.remember_tool_approvals;
    let prev_effective = prev_state.unwrap_or(false);
    if prev_effective == new && prev_state.is_some() {
        return vec![];
    }
    set_remember_tool_approvals_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "remember_tool_approvals",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Remember tool approvals", new));
    vec![Effect::PersistSetting {
        key: "remember_tool_approvals",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev_effective),
    }]
}

/// Mirror the just-written TOML value in `app` so the modal reflects it (the effective timeout is re-resolved shell-side at agent build).
pub(super) fn set_ask_user_question_timeout_enabled_inner(app: &mut AppView, new: bool) {
    app.ask_user_question_timeout_enabled = Some(new);
}

/// SHELL-owned setter for the ask_user_question timeout gate; persists via `Effect::PersistSetting`.
/// The shell's config watcher rebuilds the ask tool of every running session when no turn runs.
pub(in crate::app::dispatch) fn set_ask_user_question_timeout_enabled(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    use xai_grok_tools::implementations::grok_build::ask_user_question;
    let prev_state = app.ask_user_question_timeout_enabled;
    let prev_effective =
        prev_state.unwrap_or(ask_user_question::DEFAULT_ASK_USER_QUESTION_TIMEOUT_ENABLED);
    if prev_effective == new && prev_state.is_some() {
        return vec![];
    }
    set_ask_user_question_timeout_enabled_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "toolset.ask_user_question.timeout_enabled",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Ask-Question timeout", new));
    vec![Effect::PersistSetting {
        key: "toolset.ask_user_question.timeout_enabled",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev_effective),
    }]
}

/// The value a Memory row shows for the mirror, or `None` for a key that is not a Memory row.
pub(super) fn memory_setting_value(
    mirror: &xai_grok_shell::util::config::MemorySettingsMirror,
    key: &str,
) -> Option<crate::settings::SettingValue> {
    use crate::settings::SettingValue;
    use xai_grok_shell::util::config::MemorySetting;
    let text = |value: &Option<String>| SettingValue::String(value.clone().unwrap_or_default());
    Some(match MemorySetting::from_key(key)? {
        MemorySetting::EmbeddingModel => text(&mirror.embedding_model),
    })
}

/// Mirror a Memory row value in `app`. Returns `false` when the key or the value kind is not a Memory
/// row.
pub(super) fn set_memory_setting_inner(
    app: &mut AppView,
    key: &str,
    value: &crate::settings::SettingValue,
) -> bool {
    use crate::settings::SettingValue;
    use xai_grok_shell::util::config::MemorySetting;
    let text = |s: &str| {
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_owned())
    };
    let mirror = &mut app.memory_settings;
    match (MemorySetting::from_key(key), value) {
        (Some(MemorySetting::EmbeddingModel), SettingValue::String(s)) => {
            let model = text(s);
            // The write of a new model removes the endpoint that the file named by hand.
            if model != mirror.embedding_model {
                mirror.embedding_base_url = None;
            }
            mirror.embedding_model = model;
        }
        _ => return false,
    }
    true
}

/// SHELL-owned setter for a Memory row; persists via `Effect::PersistSetting`.
/// A running session reads the embedding model at its next recall.
pub(in crate::app::dispatch) fn set_memory_setting(
    app: &mut AppView,
    key: crate::settings::SettingKey,
    value: crate::settings::SettingValue,
) -> Vec<Effect> {
    use crate::settings::SettingValue;
    let Some(prev) = memory_setting_value(&app.memory_settings, key) else {
        tracing::warn!(target: "settings", key, "not a memory setting");
        return vec![];
    };
    if !set_memory_setting_inner(app, key, &value) {
        tracing::warn!(target: "settings", key, ?value, "memory setting got a value of the wrong kind");
        return vec![];
    }
    let Some(new) = memory_setting_value(&app.memory_settings, key) else {
        return vec![];
    };
    if new == prev {
        return vec![];
    }
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key, value = ?new, "setting changed");
    let label = crate::settings::SettingsRegistry::defaults()
        .find(key)
        .map_or(key, |meta| meta.label);
    let shown = match &new {
        SettingValue::Bool(b) => save_success_toast(label, *b),
        SettingValue::String(s) if s.is_empty() => format!("\u{2713} {label}: automatic"),
        SettingValue::String(s) => format!("\u{2713} {label}: {s}"),
        SettingValue::Int(n) => format!("\u{2713} {label}: {n}"),
        SettingValue::Enum(s) => format!("\u{2713} {label}: {s}"),
    };
    app.show_toast(&shown);
    vec![Effect::PersistSetting {
        key,
        value: new,
        rollback_value: prev,
    }]
}

const SUBAGENT_MODEL_INHERITANCE_LABEL: &str = "Stop Grok picking subagent models";
const TWO_PASS_COMPACTION_LABEL: &str = "Two-pass compaction";
const COMPACT_ON_MODEL_SWITCH_LABEL: &str = "Compact on model switch";
const SESSION_RECAP_LABEL: &str = "Session recaps";

/// The settings-row state of a `[features]` flag that has a row.
fn feature_state_mut(app: &mut AppView, feature: Feature) -> Option<&mut FeatureOverrideState> {
    [
        &mut app.subagent_model_inheritance,
        &mut app.two_pass_compaction,
        &mut app.compact_on_model_switch,
        &mut app.session_recap,
    ]
    .into_iter()
    .find(|state| state.feature == feature)
}

/// Mirror the saved `[features]` key (`None` means deleted) optimistically and return the write to issue.
/// One write is on disk at a time: while one is pending the new intent only waits in `queued`, and the completion issues it.
fn set_feature_override_inner(
    app: &mut AppView,
    feature: Feature,
    saved: Option<bool>,
) -> Vec<Effect> {
    let Some(state) = feature_state_mut(app, feature) else {
        return vec![];
    };
    let effects = match &mut state.writes {
        Some(write) => {
            write.queued = Some(saved);
            vec![]
        }
        None => {
            state.writes = Some(PendingWrite {
                persisted: state.config.user,
                queued: None,
            });
            vec![Effect::PersistFeatureOverride {
                feature: state.feature,
                saved,
            }]
        }
    };
    state.config.user = saved;
    effects
}

/// The pending write finished: `persisted` is what it left on disk, `None` for a failed write.
/// A queued intent that differs from the disk is issued next; otherwise the record closes and the mirror settles on the disk.
pub(super) fn settle_feature_override_write(
    app: &mut AppView,
    feature: Feature,
    persisted: Option<Option<bool>>,
) -> Vec<Effect> {
    let Some(state) = feature_state_mut(app, feature) else {
        return vec![];
    };
    let Some(write) = &mut state.writes else {
        return vec![];
    };
    if let Some(saved) = persisted {
        write.persisted = saved;
    }
    match write.queued.take() {
        Some(queued) if queued != write.persisted => vec![Effect::PersistFeatureOverride {
            feature: state.feature,
            saved: queued,
        }],
        Some(_) | None => {
            state.config.user = write.persisted;
            state.writes = None;
            // A failed write moves the mirror back to the disk value.
            apply_live_feature(app, feature);
            vec![]
        }
    }
}

/// A pin, the environment, or a config layer above the user file decides the key. Neither a toggle nor a reset can change what applies.
fn refuse_fixed_feature_override(app: &mut AppView, feature: Feature, label: &str) -> bool {
    let Some(by) = feature_state_mut(app, feature).and_then(|state| state.forced_by()) else {
        return false;
    };
    app.show_toast(&format!("\u{2717} {label} is fixed by {by}"));
    true
}

/// Shared body of the `[features]` row setters; persists via `Effect::PersistFeatureOverride`.
/// An explicit `false` is a real override of a remote `true`, so both values are written.
fn set_feature_override(
    app: &mut AppView,
    feature: Feature,
    key: &'static str,
    label: &str,
    new: bool,
) -> Vec<Effect> {
    if refuse_fixed_feature_override(app, feature, label)
        || feature_state_mut(app, feature).is_none_or(|state| state.config.user == Some(new))
    {
        return vec![];
    }
    let effects = set_feature_override_inner(app, feature, Some(new));
    apply_live_feature(app, feature);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key, value = new, "setting changed");
    app.show_toast(&save_success_toast(label, new));
    effects
}

/// Push a `[features]` row into the running pager.
/// The shell's config watcher reloads the other rows into every running session.
fn apply_live_feature(app: &mut AppView, feature: Feature) {
    if feature == Feature::SessionRecap {
        let available = app.session_recap.resolve().value;
        crate::app::event_loop::apply_session_recap_available(app, available);
    }
}

/// Shared body of the `[features]` row resets: deletes the saved key rather than writing the compiled default.
/// A saved `false` still counts as an override to remove, so the reset path bypasses the "already at default" value check for these keys.
fn clear_feature_override(
    app: &mut AppView,
    feature: Feature,
    key: &'static str,
    label: &str,
) -> Vec<Effect> {
    if refuse_fixed_feature_override(app, feature, label) {
        return vec![];
    }
    let Some(state) = feature_state_mut(app, feature).map(|state| *state) else {
        return vec![];
    };
    if state.config.user.is_none() {
        // A managed layer shows through here; naming it explains why the row is not at the default
        let toast = match state.config.below_user {
            Some(layer) => format!("{label}: nothing to reset; {} sets it", layer.layer.label()),
            None => format!("{label}: nothing to reset"),
        };
        app.show_toast(&toast);
        return vec![];
    }
    let effects = set_feature_override_inner(app, feature, None);
    apply_live_feature(app, feature);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key, value = "<cleared>", "setting changed");
    app.show_toast(&format!("\u{2713} {label}: reset"));
    effects
}

/// SHELL-owned setter for `[features].subagent_model_inheritance`.
pub(in crate::app::dispatch) fn set_subagent_model_inheritance(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    set_feature_override(
        app,
        Feature::SubagentModelInheritance,
        "subagent_model_inheritance",
        SUBAGENT_MODEL_INHERITANCE_LABEL,
        new,
    )
}

/// Outer dispatcher for `Action::ClearSubagentModelInheritance`.
pub(in crate::app::dispatch) fn clear_subagent_model_inheritance(app: &mut AppView) -> Vec<Effect> {
    clear_feature_override(
        app,
        Feature::SubagentModelInheritance,
        "subagent_model_inheritance",
        SUBAGENT_MODEL_INHERITANCE_LABEL,
    )
}

/// SHELL-owned setter for `[features].two_pass_compaction`.
pub(in crate::app::dispatch) fn set_two_pass_compaction(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    set_feature_override(
        app,
        Feature::TwoPassCompaction,
        "two_pass_compaction",
        TWO_PASS_COMPACTION_LABEL,
        new,
    )
}

/// Outer dispatcher for `Action::ClearTwoPassCompaction`.
pub(in crate::app::dispatch) fn clear_two_pass_compaction(app: &mut AppView) -> Vec<Effect> {
    clear_feature_override(
        app,
        Feature::TwoPassCompaction,
        "two_pass_compaction",
        TWO_PASS_COMPACTION_LABEL,
    )
}

/// SHELL-owned setter for `[features].compact_on_model_switch`.
pub(in crate::app::dispatch) fn set_compact_on_model_switch(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    set_feature_override(
        app,
        Feature::CompactOnModelSwitch,
        "compact_on_model_switch",
        COMPACT_ON_MODEL_SWITCH_LABEL,
        new,
    )
}

/// Outer dispatcher for `Action::ClearCompactOnModelSwitch`.
pub(in crate::app::dispatch) fn clear_compact_on_model_switch(app: &mut AppView) -> Vec<Effect> {
    clear_feature_override(
        app,
        Feature::CompactOnModelSwitch,
        "compact_on_model_switch",
        COMPACT_ON_MODEL_SWITCH_LABEL,
    )
}

/// SHELL-owned setter for `[features].session_recap`.
pub(in crate::app::dispatch) fn set_session_recap(app: &mut AppView, new: bool) -> Vec<Effect> {
    set_feature_override(
        app,
        Feature::SessionRecap,
        "session_recap",
        SESSION_RECAP_LABEL,
        new,
    )
}

/// Outer dispatcher for `Action::ClearSessionRecap`.
pub(in crate::app::dispatch) fn clear_session_recap(app: &mut AppView) -> Vec<Effect> {
    clear_feature_override(
        app,
        Feature::SessionRecap,
        "session_recap",
        SESSION_RECAP_LABEL,
    )
}
pub(super) fn set_show_thinking_blocks_inner(app: &mut AppView, new: bool) {
    crate::appearance::cache::set_show_thinking_blocks(new);
    // Thinking visibility reshapes verb-group runs (shown thoughts claim into folds) AND dense N-more runs (hidden thoughts stop counting toward truncation)
    // Expansion ids therefore describe the OLD grouping shape even with `group_tool_verbs` off; drop them like `set_group_tool_verbs_inner`
    for agent in app.agents.values_mut() {
        agent.scrollback.clear_group_expansion();
        agent.scrollback.invalidate_heights();
        for child in agent.subagent_views.values_mut() {
            child.scrollback.clear_group_expansion();
            child.scrollback.invalidate_heights();
        }
    }
}

/// Set whether agent thinking blocks appear in scrollback.
/// SHELL-OWNED: cache mirror and `[ui].show_thinking_blocks` via `Effect::PersistSetting`.
/// Live hide/show: layout treats thinking as zero-height when off, and the create gate still skips new thinking while off.
pub(in crate::app::dispatch) fn set_show_thinking_blocks(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_show_thinking_blocks();
    if prev == new {
        return vec![];
    }
    set_show_thinking_blocks_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "show_thinking_blocks",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Thinking blocks", new));
    vec![Effect::PersistSetting {
        key: "show_thinking_blocks",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_thinking_summaries_inner(app: &mut AppView, new: bool) {
    app.current_ui.thinking_summaries = Some(new);
}

/// SHARED: `[ui].thinking_summaries` via `Effect::PersistSetting`. The shell's
/// config watcher applies it to every running session. Summaries already
/// drawn stay where they are: they are part of the transcript, not a live view
/// of the setting.
pub(in crate::app::dispatch) fn set_thinking_summaries(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.thinking_summaries_enabled();
    if prev == new {
        return vec![];
    }
    set_thinking_summaries_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "thinking_summaries", value = new, "setting changed");
    app.show_toast(&save_success_toast("Thinking summaries", new));
    vec![Effect::PersistSetting {
        key: "thinking_summaries",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_group_tool_verbs_inner(app: &mut AppView, new: bool) {
    crate::appearance::cache::set_group_tool_verbs(new);
    // Expansion ids describe the OLD grouping shape
    // Drop them so stale ids can't reopen a verb slot expanded or mark a coincident dense group expanded after the re-fold (see `clear_group_expansion`)
    for agent in app.agents.values_mut() {
        agent.scrollback.clear_group_expansion();
        agent.scrollback.invalidate_heights();
        for child in agent.subagent_views.values_mut() {
            child.scrollback.clear_group_expansion();
            child.scrollback.invalidate_heights();
        }
    }
}

/// Set whether runs of consecutive non-destructive tool calls and subagent rows are grouped into one transcript row.
///
/// SHELL-OWNED: cache mirror and `[ui].group_tool_verbs` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_group_tool_verbs(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_group_tool_verbs();
    if prev == new {
        return vec![];
    }
    set_group_tool_verbs_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "group_tool_verbs",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Group tool calls", new));
    vec![Effect::PersistSetting {
        key: "group_tool_verbs",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_collapsed_edit_blocks_inner(app: &mut AppView, new: bool) {
    // Read prev from the cache so a rollback restore walks the same flip.
    let prev = crate::appearance::cache::load_collapsed_edit_blocks();
    crate::appearance::cache::set_collapsed_edit_blocks(new);
    if prev == new {
        return;
    }
    // Re-materialize on-default Edit rows and repaint the live +N/-M suffix (the flip policy lives on ScrollbackState)
    for agent in app.agents.values_mut() {
        agent.scrollback.apply_collapsed_edit_blocks_flip(prev, new);
        for child in agent.subagent_views.values_mut() {
            child.scrollback.apply_collapsed_edit_blocks_flip(prev, new);
        }
    }
}

/// Set whether Edit blocks default to the collapsed one-line `+N/-M` diffstat summary (expand for the diff).
/// SHELL-OWNED: cache mirror and `[ui].collapsed_edit_blocks` via `Effect::PersistSetting`.
/// Fold shape is [`crate::appearance::EditBlockConfig::effective_expanded`].
pub(in crate::app::dispatch) fn set_collapsed_edit_blocks(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_collapsed_edit_blocks();
    if prev == new {
        return vec![];
    }
    set_collapsed_edit_blocks_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "collapsed_edit_blocks",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Collapsed edit blocks", new));
    vec![Effect::PersistSetting {
        key: "collapsed_edit_blocks",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_prompt_suggestions_inner(app: &mut AppView, new: bool) {
    crate::appearance::cache::set_prompt_suggestions(new);
    app.current_ui.prompt_suggestions = Some(new);
}

/// Set whether the predicted-next-prompt ghost (tab autocomplete) is offered.
/// SHELL-OWNED: cache mirror and `[ui].prompt_suggestions` via `Effect::PersistSetting`.
/// Read at turn end (fetch gate) and per frame (display gate), so toggling applies without a restart.
pub(in crate::app::dispatch) fn set_prompt_suggestions(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_prompt_suggestions();
    if prev == new {
        return vec![];
    }
    set_prompt_suggestions_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "prompt_suggestions",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Prompt suggestions", new));
    vec![Effect::PersistSetting {
        key: "prompt_suggestions",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_keep_text_selection_inner(kind: crate::appearance::TextSelection) {
    crate::appearance::cache::set_keep_text_selection(kind);
}

/// Set the unified scrollback text-selection mode (`flash` | `hold` | `word_select`): highlight lifetime and double-click action, kept in sync.
///
/// SHELL-OWNED: persisted to `[ui].keep_text_selection` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_keep_text_selection(
    app: &mut AppView,
    kind: crate::appearance::TextSelection,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_keep_text_selection();
    if prev == kind {
        return vec![];
    }
    set_keep_text_selection_inner(kind);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "keep_text_selection",
        value = kind.as_canonical(),
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Text selection: {}", kind.as_canonical()));
    vec![Effect::PersistSetting {
        key: "keep_text_selection",
        value: crate::settings::SettingValue::Enum(kind.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

pub(super) fn set_copy_format_inner(kind: crate::appearance::CopyFormat) {
    crate::appearance::cache::set_copy_format(kind);
}

/// Set what a mouse selection copies (markdown/text).
/// SHELL-OWNED: persisted to `[ui].copy_format` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_copy_format(
    app: &mut AppView,
    kind: crate::appearance::CopyFormat,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_copy_format();
    if prev == kind {
        return vec![];
    }
    set_copy_format_inner(kind);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "copy_format",
        value = kind.as_canonical(),
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Copy format: {}", kind.as_canonical()));
    vec![Effect::PersistSetting {
        key: "copy_format",
        value: crate::settings::SettingValue::Enum(kind.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

/// State-only mutation for `scroll_speed`.
/// Updates the process-wide cache and recomputes `app.scroll_config`.
pub(super) fn set_scroll_speed_inner(app: &mut AppView, clamped: u8) {
    crate::appearance::cache::set_scroll_speed(clamped);
    // Full settings-cache rebuild: preserves the other scroll overrides (mode/invert/lines) instead of resetting them to profile defaults
    app.scroll_config = crate::input::mouse::ScrollConfig::from_settings();
}

/// Set mouse-wheel scroll speed (registry-driven path).
/// SHELL-OWNED: persisted to `ui.scroll_speed` in config.json via `Effect::PersistSetting`.
/// Clamps to `[1, 100]` to match the registry's `Int { min: 1, max: 100 }` bounds.
pub(in crate::app::dispatch) fn set_scroll_speed(app: &mut AppView, raw: i64) -> Vec<Effect> {
    let clamped = raw.clamp(1, 100) as u8;
    let prev = crate::appearance::cache::load_scroll_speed();
    if prev == clamped {
        return vec![];
    }
    set_scroll_speed_inner(app, clamped);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "scroll_speed",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Scroll speed: {clamped}"));
    vec![Effect::PersistSetting {
        key: "scroll_speed",
        value: crate::settings::SettingValue::Int(clamped as i64),
        rollback_value: crate::settings::SettingValue::Int(prev as i64),
    }]
}

/// State-only mutation for `scroll_mode`.
/// Updates the process-wide cache and recomputes `app.scroll_config`.
pub(super) fn set_scroll_mode_inner(app: &mut AppView, mode: crate::appearance::ScrollMode) {
    crate::appearance::cache::set_scroll_mode(mode);
    app.scroll_config = crate::input::mouse::ScrollConfig::from_settings();
}

/// Set the scroll input classification (`auto` | `wheel` | `trackpad`).
///
/// SHELL-OWNED: persisted to `[ui].scroll_mode` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_scroll_mode(
    app: &mut AppView,
    mode: crate::appearance::ScrollMode,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_scroll_mode();
    if prev == mode {
        return vec![];
    }
    set_scroll_mode_inner(app, mode);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "scroll_mode",
        value = mode.as_canonical(),
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Scroll input: {}", mode.as_canonical()));
    vec![Effect::PersistSetting {
        key: "scroll_mode",
        value: crate::settings::SettingValue::Enum(mode.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

/// State-only mutation for `invert_scroll`.
/// Updates the process-wide cache and recomputes `app.scroll_config`.
pub(super) fn set_invert_scroll_inner(app: &mut AppView, enabled: bool) {
    crate::appearance::cache::set_invert_scroll(enabled);
    app.scroll_config = crate::input::mouse::ScrollConfig::from_settings();
}

/// Set whether vertical scroll direction is inverted ("natural" scrolling).
///
/// SHELL-OWNED: persisted to `[ui].invert_scroll` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_invert_scroll(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_invert_scroll();
    if prev == new {
        return vec![];
    }
    set_invert_scroll_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "invert_scroll",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Invert scroll", new));
    vec![Effect::PersistSetting {
        key: "invert_scroll",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

/// State-only mutation for `scroll_lines`.
/// Updates the process-wide cache and recomputes `app.scroll_config`.
pub(super) fn set_scroll_lines_inner(app: &mut AppView, clamped: u8) {
    crate::appearance::cache::set_scroll_lines(clamped);
    app.scroll_config = crate::input::mouse::ScrollConfig::from_settings();
}

/// Set the lines-per-tick for both wheel and trackpad scrolling.
/// SHELL-OWNED: persisted to `[ui].scroll_lines` via `Effect::PersistSetting`.
/// Clamps to `[1, 10]` to match the registry's `Int { min: 1, max: 10 }` bounds.
pub(in crate::app::dispatch) fn set_scroll_lines(app: &mut AppView, raw: i64) -> Vec<Effect> {
    let clamped = raw.clamp(1, 10) as u8;
    // `None` (never configured, so the profile default applies) counts as changed: an explicit user value must stick even when it matches the profile
    let prev = crate::appearance::cache::load_scroll_lines();
    if prev == Some(clamped) {
        return vec![];
    }
    set_scroll_lines_inner(app, clamped);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "scroll_lines",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Scroll lines: {clamped}"));
    vec![Effect::PersistSetting {
        key: "scroll_lines",
        value: crate::settings::SettingValue::Int(clamped as i64),
        // prev=None (never configured) can't round-trip through SettingValue::Int
        // Rolling back to an explicit 3 is the same deliberate one-way door as the `d`-reset path
        rollback_value: crate::settings::SettingValue::Int(prev.unwrap_or(3) as i64),
    }]
}

pub(super) fn set_respect_manual_folds_inner(app: &mut AppView, new: bool) {
    let mut config = app.appearance.clone();
    config.scrollback.scroll.respect_manual_folds = new;
    app.set_appearance(config);
}

/// Set `respect_manual_folds` (registry-driven path).
/// PAGER-OWNED: live-applied to every agent via `AppView::set_appearance`.
/// Persisted to `scrollback.scroll` in pager.json via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_respect_manual_folds(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.appearance.scrollback.scroll.respect_manual_folds;
    if prev == new {
        return vec![];
    }
    set_respect_manual_folds_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "respect_manual_folds",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Respect manual folds", new));
    vec![Effect::PersistSetting {
        key: "respect_manual_folds",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_keep_awake_inner(app: &mut AppView, new: crate::notifications::KeepAwake) {
    let running = app.has_running_work();
    app.notification_service
        .sleep_inhibitor
        .set_mode(new, running);
}

/// Set `keep_awake` (registry-driven path).
/// PAGER-OWNED: applied to the sleep inhibitor at once, persisted to `[ui.notifications].keep_awake`.
pub(in crate::app::dispatch) fn set_keep_awake(
    app: &mut AppView,
    new: crate::notifications::KeepAwake,
) -> Vec<Effect> {
    let prev = app.notification_service.sleep_inhibitor.mode();
    if prev == new {
        return vec![];
    }
    set_keep_awake_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "keep_awake",
        value = new.as_canonical(),
        "setting changed",
    );
    let label = crate::settings::defs::keep_awake_display(new);
    app.show_toast(&format!("\u{2713} Keep system awake: {label}"));
    vec![Effect::PersistSetting {
        key: "keep_awake",
        value: crate::settings::SettingValue::Enum(new.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

/// Set the cursor preselection canonical (registry-driven path).
/// SHELL-OWNED: persisted to `[ui].default_selected_permission` via `Effect::PersistSetting`.
/// The `always_allow_all_sessions` canonical is the effective default (the cursor falls to the enable-always-approve row).
pub(in crate::app::dispatch) fn set_default_selected_permission(
    app: &mut AppView,
    new: String,
) -> Vec<Effect> {
    use crate::appearance::permission_cursor::DefaultSelectedPermission;
    // All callers pass a registry canonical; parsing is total (unknown becomes `Default`), so a garbage input degrades to the safe "no preselection" value
    // `debug_assert` catches a dispatch bug in tests without a parallel validator on the hot path
    let parsed = DefaultSelectedPermission::from_config_value(&new);
    debug_assert_eq!(
        parsed.as_canonical(),
        new.as_str(),
        "SetDefaultSelectedPermission expects a registry canonical",
    );
    let new_canonical = parsed.as_canonical();
    let prev_canonical = app
        .current_ui
        .default_selected_permission
        .as_deref()
        .map_or(DefaultSelectedPermission::AlwaysAllowAllSessions, |s| {
            DefaultSelectedPermission::from_config_value(s)
        })
        .as_canonical();
    if prev_canonical == new_canonical {
        return vec![];
    }
    set_default_selected_permission_inner(app, parsed);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "default_selected_permission",
        value = new_canonical,
        "setting changed",
    );
    app.show_toast(&format!(
        "\u{2713} Default selected permission: {}",
        parsed.display(),
    ));
    vec![Effect::PersistSetting {
        key: "default_selected_permission",
        value: crate::settings::SettingValue::Enum(new_canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev_canonical),
    }]
}

/// State and cache mutation for `default_selected_permission`.
/// Called by the commit path AND by [`apply_setting_rollback`](super::ui::apply_setting_rollback) on persist failure.
pub(super) fn set_default_selected_permission_inner(
    app: &mut AppView,
    value: crate::appearance::permission_cursor::DefaultSelectedPermission,
) {
    // Mirror to in-memory `UiConfig` so `current_value_for` stays in sync
    // with the cache for the open settings modal.
    app.current_ui.default_selected_permission = Some(value.as_canonical().to_string());
    // Update the process-wide cache so the next permission prompt picks up
    // the new value without a restart.
    crate::appearance::permission_cursor::set_default_selected_permission(value);
}

// Settings setters: unified dispatch for the settings modal and slash commands
// `set_X_inner`: state-only mutation. Called on success AND rollback.
// Rollback (`apply_setting_rollback`) calls inner only; it never re-emits

/// State-only mutation for `compact_mode`.
/// Stores the USER value in the in-memory `current_ui` snapshot (read by the modal) and the thread-local cache used by hot reads.
/// Never touches disk; never emits effects.
pub(super) fn set_compact_mode_inner(app: &mut AppView, new: bool) {
    app.current_ui.compact_mode = new;
    crate::appearance::cache::set(new);
    app.apply_effective_compact();
}

/// Set compact mode. Idempotent: skips if `new == prev`.
pub(in crate::app::dispatch) fn set_compact_mode(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = app.current_ui.compact_mode;
    if prev == new {
        return vec![];
    }
    set_compact_mode_inner(app, new);
    // Refresh modal snapshot so the indicator reflects the new value.
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "compact_mode", value = new, "setting changed");
    // Turning the setting off while the short-terminal derivation holds keeps
    // the UI compact; say so instead of implying the layout will loosen.
    if !new && crate::views::agent::effective_compact(false, app.last_known_terminal_rows) {
        app.show_toast("\u{2713} Compact mode: off (auto-compact active on small terminal)");
    } else {
        app.show_toast(&save_success_toast("Compact mode", new));
    }
    vec![Effect::PersistSetting {
        key: "compact_mode",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

/// State-only mutation for `show_timestamps`.
/// Idempotent fast path mirrors `set_compact_mode_inner`.
pub(super) fn set_timestamps_inner(app: &mut AppView, new: bool) {
    app.current_ui.show_timestamps = Some(new);
    if app.appearance.show_timestamps == new {
        crate::appearance::cache::set_timestamps(new);
        return;
    }
    let mut config = app.appearance.clone();
    config.show_timestamps = new;
    app.set_appearance(config);
    crate::appearance::cache::set_timestamps(new);
}

pub(in crate::app::dispatch) fn set_timestamps(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = app.current_ui.show_timestamps.unwrap_or(true);
    // Idempotency gate.
    if prev == new {
        return vec![];
    }
    set_timestamps_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "show_timestamps", value = new, "setting changed");
    app.show_toast(&save_success_toast("Timestamps", new));
    vec![Effect::PersistSetting {
        key: "show_timestamps",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

/// State-only mutation for `show_timeline`. Mirrors `set_timestamps_inner`.
pub(super) fn set_timeline_inner(app: &mut AppView, new: bool) {
    app.current_ui.show_timeline = Some(new);
    if app.appearance.show_timeline == new {
        crate::appearance::cache::set_show_timeline(new);
        return;
    }
    let mut config = app.appearance.clone();
    config.show_timeline = new;
    app.set_appearance(config);
    crate::appearance::cache::set_show_timeline(new);
}

pub(in crate::app::dispatch) fn set_timeline(app: &mut AppView, new: bool) -> Vec<Effect> {
    // Gate on the displayed state (`appearance.show_timeline`, what the rail renders from and what `/timeline` toggles against)
    // The separately hydrated `current_ui` could disagree and make the toggle no-op
    let prev = app.appearance.show_timeline;
    // Idempotency gate.
    if prev == new {
        return vec![];
    }
    set_timeline_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "show_timeline", value = new, "setting changed");
    app.show_toast(&save_success_toast("Timeline sidebar", new));
    vec![Effect::PersistSetting {
        key: "show_timeline",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_page_flip_on_send_inner(app: &mut AppView, new: bool) {
    app.current_ui.page_flip_on_send = Some(new);
    crate::appearance::cache::set_page_flip_on_send(new);
}

/// SHARED: cache and `[ui].page_flip_on_send` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_page_flip_on_send(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_page_flip_on_send();
    if prev == new {
        return vec![];
    }
    set_page_flip_on_send_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "page_flip_on_send", value = new, "setting changed");
    app.show_toast(&save_success_toast("Snap prompt to top on send", new));
    vec![Effect::PersistSetting {
        key: "page_flip_on_send",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_confirm_before_rewind_inner(app: &mut AppView, new: bool) {
    app.current_ui.confirm_before_rewind = Some(new);
}

/// SHARED: `[ui].confirm_before_rewind` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_confirm_before_rewind(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.confirm_before_rewind_enabled();
    if prev == new {
        return vec![];
    }
    set_confirm_before_rewind_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "confirm_before_rewind", value = new, "setting changed");
    app.show_toast(&save_success_toast("Confirm before rewind", new));
    vec![Effect::PersistSetting {
        key: "confirm_before_rewind",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_stop_gate_unfinished_todos_inner(app: &mut AppView, new: bool) {
    app.current_ui.stop_gate_unfinished_todos = Some(new);
}

/// SHARED: `[ui].stop_gate_unfinished_todos` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_stop_gate_unfinished_todos(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.stop_gate_unfinished_todos_enabled();
    if prev == new {
        return vec![];
    }
    set_stop_gate_unfinished_todos_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "stop_gate_unfinished_todos", value = new, "setting changed");
    app.show_toast(&save_success_toast("Stop gate for unfinished todos", new));
    vec![Effect::PersistSetting {
        key: "stop_gate_unfinished_todos",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_stop_gate_ci_failing_inner(app: &mut AppView, new: bool) {
    app.current_ui.stop_gate_ci_failing = Some(new);
}

/// SHARED: `[ui].stop_gate_ci_failing` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_stop_gate_ci_failing(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.stop_gate_ci_failing_enabled();
    if prev == new {
        return vec![];
    }
    set_stop_gate_ci_failing_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "stop_gate_ci_failing", value = new, "setting changed");
    app.show_toast(&save_success_toast("Stop gate for failing CI", new));
    vec![Effect::PersistSetting {
        key: "stop_gate_ci_failing",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_required_answer_inner(app: &mut AppView, new: bool) {
    app.current_ui.required_answer = Some(new);
}

/// SHARED: `[ui].required_answer` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_required_answer(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = app.current_ui.required_answer_enabled();
    if prev == new {
        return vec![];
    }
    set_required_answer_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "required_answer", value = new, "setting changed");
    app.show_toast(&save_success_toast("Required answer", new));
    vec![Effect::PersistSetting {
        key: "required_answer",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_todo_structure_inner(app: &mut AppView, new: bool) {
    app.current_ui.todo_structure = Some(new);
}

/// SHARED: `[ui].todo_structure` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_todo_structure(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = app.current_ui.todo_structure_enabled();
    if prev == new {
        return vec![];
    }
    set_todo_structure_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "todo_structure", value = new, "setting changed");
    app.show_toast(&save_success_toast("Structured todos", new));
    vec![Effect::PersistSetting {
        key: "todo_structure",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_peer_messaging_inner(app: &mut AppView, new: bool) {
    app.current_ui.peer_messaging = Some(new);
}

/// SHARED: `[ui].peer_messaging` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_peer_messaging(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev = app.current_ui.peer_messaging_enabled();
    if prev == new {
        return vec![];
    }
    set_peer_messaging_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "peer_messaging", value = new, "setting changed");
    app.show_toast(&save_success_toast("Peer messaging", new));
    vec![Effect::PersistSetting {
        key: "peer_messaging",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(in crate::app::dispatch) fn set_split_and_tee_commands_inner(app: &mut AppView, new: bool) {
    app.current_ui.split_and_tee_commands = Some(new);
}

/// SHARED: `[ui].split_and_tee_commands` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_split_and_tee_commands(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.split_and_tee_commands_enabled();
    if prev == new {
        return vec![];
    }
    set_split_and_tee_commands_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "split_and_tee_commands", value = new, "setting changed");
    app.show_toast(&save_success_toast("Split and tee commands", new));
    vec![Effect::PersistSetting {
        key: "split_and_tee_commands",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_combine_queued_prompts_inner(app: &mut AppView, new: bool) {
    app.current_ui.combine_queued_prompts = Some(new);
    crate::appearance::cache::set_combine_queued_prompts(new);
}

/// SHARED: cache and `[ui].combine_queued_prompts` via `Effect::PersistSetting`.
pub(in crate::app::dispatch) fn set_combine_queued_prompts(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_combine_queued_prompts();
    if prev == new {
        return vec![];
    }
    set_combine_queued_prompts_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "combine_queued_prompts", value = new, "setting changed");
    app.show_toast(&save_success_toast("Combine queued prompts", new));
    vec![Effect::PersistSetting {
        key: "combine_queued_prompts",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev),
    }]
}

pub(super) fn set_follow_up_behavior_inner(
    app: &mut AppView,
    new: crate::appearance::FollowUpBehavior,
) {
    app.current_ui.follow_up_behavior = Some(new.as_canonical().to_string());
    crate::appearance::cache::set_follow_up_behavior(new);
    // Same-process atomic only (tests / in-proc shell)
    // The real agent is a separate process; it re-resolves Steer from config.json mtime after the PersistSetting disk write lands
    xai_grok_shell::util::config::set_follow_up_steer_cache(new.is_steer());
}

pub(in crate::app::dispatch) fn set_follow_up_behavior(
    app: &mut AppView,
    new: crate::appearance::FollowUpBehavior,
) -> Vec<Effect> {
    let prev = crate::appearance::cache::load_follow_up_behavior();
    if prev == new {
        return vec![];
    }
    set_follow_up_behavior_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "follow_up_behavior",
        value = new.as_canonical(),
        "setting changed",
    );
    let label = match new {
        crate::appearance::FollowUpBehavior::Queue => "Queue",
        crate::appearance::FollowUpBehavior::Steer => "Steer",
    };
    app.show_toast(&format!("\u{2713} Follow-up behavior: {label}"));
    vec![Effect::PersistSetting {
        key: "follow_up_behavior",
        value: crate::settings::SettingValue::Enum(new.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

// No idempotency gate: this fans out to every agent's `input_mode` A
// newly-inserted agent may have a stale default. We always propagate The
// inner is per-agent idempotent Contextual-hint tips: the Contextual-hint.
// Contextual-hint tips: the `contextual_hints.*` per-tip toggles.
// A toggle thus takes effect at runtime, not just on next launch
// `write` is a non-capturing closure that coerces to `fn` so the tips share one inner

/// State-only mutation: write one tip's user-config Option, then re-resolve and fan the resolved gates out to `app` and every agent prompt.
pub(super) fn set_contextual_hint_inner(
    app: &mut AppView,
    write: fn(&mut xai_grok_shell::agent::config::ContextualHints, Option<bool>),
    new: bool,
) {
    write(&mut app.current_ui.contextual_hints, Some(new));
    let resolved = xai_grok_shell::util::config::resolve_contextual_hints(
        &app.current_ui.contextual_hints,
        app.remote_contextual_hints.as_ref(),
    );
    app.apply_contextual_hints(resolved);
}

/// Shared outer for the per-tip toggles: idempotency gate, state mutation, modal refresh, toast, and `Effect::PersistSetting`.
fn set_contextual_hint(
    app: &mut AppView,
    key: crate::settings::SettingKey,
    label: &str,
    prev: Option<bool>,
    write: fn(&mut xai_grok_shell::agent::config::ContextualHints, Option<bool>),
    new: bool,
) -> Vec<Effect> {
    // Skip when the stored user-explicit value already matches (no-op toggle).
    if prev == Some(new) {
        return vec![];
    }
    // `None` (inherit) collapses to the default ON for rollback, the same lossy shape the other `Option<bool>` settings use
    let rollback = prev.unwrap_or(true);
    set_contextual_hint_inner(app, write, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key, value = new, "setting changed");
    app.show_toast(&save_success_toast(label, new));
    vec![Effect::PersistSetting {
        key,
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(rollback),
    }]
}

pub(in crate::app::dispatch) fn set_contextual_hint_undo(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.undo;
    set_contextual_hint(
        app,
        "contextual_hints.undo",
        "Undo hint",
        prev,
        |h, v| h.undo = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_plan_mode(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.plan_mode;
    set_contextual_hint(
        app,
        "contextual_hints.plan_mode",
        "Plan mode hint",
        prev,
        |h, v| h.plan_mode = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_image_input(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.image_input;
    set_contextual_hint(
        app,
        "contextual_hints.image_input",
        "Image input hint",
        prev,
        |h, v| h.image_input = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_send_now(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.send_now;
    set_contextual_hint(
        app,
        "contextual_hints.send_now",
        "Send now hint",
        prev,
        |h, v| h.send_now = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_small_screen(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.small_screen;
    set_contextual_hint(
        app,
        "contextual_hints.small_screen",
        "Small screen hint",
        prev,
        |h, v| h.small_screen = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_word_select(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.word_select;
    set_contextual_hint(
        app,
        "contextual_hints.word_select",
        "Word select hint",
        prev,
        |h, v| h.word_select = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_export_copy(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.export_copy;
    set_contextual_hint(
        app,
        "contextual_hints.export_copy",
        "Copy and export hint",
        prev,
        |h, v| h.export_copy = v,
        new,
    )
}

pub(in crate::app::dispatch) fn set_contextual_hint_ssh_wrap(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    let prev = app.current_ui.contextual_hints.ssh_wrap;
    set_contextual_hint(
        app,
        "contextual_hints.ssh_wrap",
        "SSH wrap hint",
        prev,
        |h, v| h.ssh_wrap = v,
        new,
    )
}

// Theme settings: `theme`, `auto_dark_theme`, `auto_light_theme`.
// `PreviewX` (preview): visual only, no persist/toast.
// Auto-theme setters apply visually only when `theme="auto"` AND the system is in the matching mode; otherwise the value is just stored

/// Format a "✓ <Label>: <value>" toast for theme-family settings.
/// `value` is the user-friendly display name, not the canonical.
fn save_theme_toast(label: &str, value: &str) -> String {
    format!("\u{2713} {label}: {value}")
}

/// Apply a (non-auto) theme to the live display.
/// Centralised so `set_theme_inner` and `preview_theme_inner` share the same visual-mutation path.
/// Resolves `Auto` via `theme::cache::resolve_auto` (does NOT toggle `AUTO_MODE`); concrete kinds go through `Theme::apply_kind` directly.
fn apply_theme_kind_for_display(kind: crate::theme::ThemeKind) {
    if kind.is_auto() {
        let resolved = crate::theme::cache::resolve_auto();
        crate::theme::Theme::apply_kind(resolved);
    } else {
        crate::theme::Theme::apply_kind(kind);
    }
}

/// Whether the system is in the appearance mode matching the given auto-* key.
/// Gates visual application of dormant auto-theme values.
fn system_is_in_matching_mode(key: &str) -> bool {
    use crate::theme::system_appearance;
    let Some(appearance) = system_appearance::detect() else {
        // Detection failure: fail closed (don't apply), matching the `resolve_auto` fallback behaviour
        return false;
    };
    matches!(
        (key, appearance),
        ("auto_dark_theme", system_appearance::SystemAppearance::Dark)
            | (
                "auto_light_theme",
                system_appearance::SystemAppearance::Light
            )
    )
}

/// Whether the given auto-* setting is currently "live": `theme="auto"` AND the system is in the matching mode.
fn auto_theme_setting_is_live(key: &str) -> bool {
    crate::theme::cache::is_auto_mode() && system_is_in_matching_mode(key)
}

/// State, cache, and visual mutation for `theme`; the commit path.
/// Updates `app.current_ui.theme`, toggles `AUTO_MODE` based on whether the value is `"auto"`, and applies the live theme.
/// Unknown / unrecognised names log at `warn` and no-op (a malformed `rollback_value` is a softer failure mode than an unknown commit-time value).
pub(super) fn set_theme_inner(app: &mut AppView, value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "theme",
            value = value,
            "unknown theme name — set_theme_inner no-op",
        );
        return;
    };
    let canonical = kind.display_name();
    app.current_ui.theme = Some(canonical.to_string());
    crate::theme::cache::set_auto_mode(kind.is_auto());
    apply_theme_kind_for_display(kind);
}

/// State, cache, and persist for `theme` commits.
pub(in crate::app::dispatch) fn set_theme(app: &mut AppView, new: String) -> Vec<Effect> {
    let prev_canonical: &'static str = app
        .current_ui
        .theme
        .as_deref()
        .and_then(crate::theme::canonical_name)
        .unwrap_or_else(|| crate::theme::cache::current_kind().display_name());
    let new_canonical = match crate::theme::canonical_name(&new) {
        Some(c) => c,
        None => {
            tracing::error!(
                target: "settings",
                key = "theme",
                value = %new,
                "Action::SetTheme dispatched with unknown name — no-op",
            );
            return vec![];
        }
    };
    set_theme_inner(app, &new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "theme",
        value = %new_canonical,
        "setting changed",
    );
    app.show_toast(&save_theme_toast(
        "Theme",
        crate::theme::display_name_for_canonical(new_canonical),
    ));
    vec![Effect::PersistSetting {
        key: "theme",
        value: crate::settings::SettingValue::Enum(new_canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev_canonical),
    }]
}

/// Preview-only mutation for `theme`.
/// Applies the live visual without modifying state, toggling `AUTO_MODE`, persisting, or toasting.
/// For `"auto"`, resolves and applies the theme but does NOT toggle `AUTO_MODE` (commit-only side effect).
fn preview_theme_inner(value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "theme",
            value = value,
            "unknown theme name — preview_theme_inner no-op",
        );
        return;
    };
    apply_theme_kind_for_display(kind);
}

pub(in crate::app::dispatch) fn preview_theme(_app: &mut AppView, new: String) -> Vec<Effect> {
    if crate::theme::canonical_name(&new).is_none() {
        tracing::error!(
            target: "settings",
            key = "theme",
            value = %new,
            "Action::PreviewTheme dispatched with unknown name — no-op",
        );
        return vec![];
    }
    preview_theme_inner(&new);
    vec![]
}

/// State, cache, and visual mutation for `auto_dark_theme`; the commit path.
/// Applies visually only when the setting is live (auto mode and the system dark).
/// Rejects `"auto"` as an invalid value (logs and no-ops).
pub(super) fn set_auto_dark_theme_inner(app: &mut AppView, value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "auto_dark_theme",
            value = value,
            "unknown theme name — set_auto_dark_theme_inner no-op",
        );
        return;
    };
    if kind.is_auto() {
        tracing::warn!(
            target: "settings",
            key = "auto_dark_theme",
            "Auto is not a valid auto_dark_theme value — no-op",
        );
        return;
    }
    let canonical = kind.display_name();
    app.current_ui.auto_dark_theme = Some(canonical.to_string());
    crate::theme::cache::set_auto_theme(Some(kind), None);
    if auto_theme_setting_is_live("auto_dark_theme") {
        crate::theme::Theme::apply_kind(kind);
    }
}

pub(in crate::app::dispatch) fn set_auto_dark_theme(app: &mut AppView, new: String) -> Vec<Effect> {
    let prev_canonical: &'static str = app
        .current_ui
        .auto_dark_theme
        .as_deref()
        .and_then(crate::theme::canonical_name)
        .filter(|s| *s != "auto")
        // No prior config: fall back to GrokNight (the default).
        .unwrap_or_else(|| crate::theme::ThemeKind::GrokNight.display_name());
    let new_canonical = match crate::theme::canonical_name(&new) {
        Some(c) if c != crate::theme::ThemeKind::Auto.display_name() => c,
        _ => {
            tracing::error!(
                target: "settings",
                key = "auto_dark_theme",
                value = %new,
                "Action::SetAutoDarkTheme dispatched with invalid name — no-op",
            );
            return vec![];
        }
    };
    set_auto_dark_theme_inner(app, &new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "auto_dark_theme",
        value = %new_canonical,
        "setting changed",
    );
    app.show_toast(&save_theme_toast(
        "Auto dark theme",
        crate::theme::display_name_for_canonical(new_canonical),
    ));
    vec![Effect::PersistSetting {
        key: "auto_dark_theme",
        value: crate::settings::SettingValue::Enum(new_canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev_canonical),
    }]
}

/// Preview-only mutation for `auto_dark_theme`; applies visually only when the setting is live.
fn preview_auto_dark_theme_inner(value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "auto_dark_theme",
            value = value,
            "unknown theme name — preview_auto_dark_theme_inner no-op",
        );
        return;
    };
    if kind.is_auto() {
        return;
    }
    if auto_theme_setting_is_live("auto_dark_theme") {
        crate::theme::Theme::apply_kind(kind);
    }
}

pub(in crate::app::dispatch) fn preview_auto_dark_theme(
    _app: &mut AppView,
    new: String,
) -> Vec<Effect> {
    match crate::theme::canonical_name(&new) {
        Some(c) if c != crate::theme::ThemeKind::Auto.display_name() => {}
        _ => {
            tracing::error!(
                target: "settings",
                key = "auto_dark_theme",
                value = %new,
                "Action::PreviewAutoDarkTheme dispatched with invalid name — no-op",
            );
            return vec![];
        }
    };
    preview_auto_dark_theme_inner(&new);
    vec![]
}

/// State, cache, and visual mutation for `auto_light_theme`; the commit path.
/// Mirror of `set_auto_dark_theme_inner` for the light bucket.
pub(super) fn set_auto_light_theme_inner(app: &mut AppView, value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "auto_light_theme",
            value = value,
            "unknown theme name — set_auto_light_theme_inner no-op",
        );
        return;
    };
    if kind.is_auto() {
        tracing::warn!(
            target: "settings",
            key = "auto_light_theme",
            "Auto is not a valid auto_light_theme value — no-op",
        );
        return;
    }
    let canonical = kind.display_name();
    app.current_ui.auto_light_theme = Some(canonical.to_string());
    crate::theme::cache::set_auto_theme(None, Some(kind));
    if auto_theme_setting_is_live("auto_light_theme") {
        crate::theme::Theme::apply_kind(kind);
    }
}

pub(in crate::app::dispatch) fn set_auto_light_theme(
    app: &mut AppView,
    new: String,
) -> Vec<Effect> {
    let prev_canonical: &'static str = app
        .current_ui
        .auto_light_theme
        .as_deref()
        .and_then(crate::theme::canonical_name)
        .filter(|s| *s != "auto")
        .unwrap_or_else(|| crate::theme::ThemeKind::GrokDay.display_name());
    let new_canonical = match crate::theme::canonical_name(&new) {
        Some(c) if c != crate::theme::ThemeKind::Auto.display_name() => c,
        _ => {
            tracing::error!(
                target: "settings",
                key = "auto_light_theme",
                value = %new,
                "Action::SetAutoLightTheme dispatched with invalid name — no-op",
            );
            return vec![];
        }
    };
    set_auto_light_theme_inner(app, &new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "auto_light_theme",
        value = %new_canonical,
        "setting changed",
    );
    app.show_toast(&save_theme_toast(
        "Auto light theme",
        crate::theme::display_name_for_canonical(new_canonical),
    ));
    vec![Effect::PersistSetting {
        key: "auto_light_theme",
        value: crate::settings::SettingValue::Enum(new_canonical),
        rollback_value: crate::settings::SettingValue::Enum(prev_canonical),
    }]
}

/// Preview-only mutation for `auto_light_theme`.
/// Mirror of `preview_auto_dark_theme_inner` for the light bucket.
fn preview_auto_light_theme_inner(value: &str) {
    let Some(kind) = crate::theme::ThemeKind::from_name(value) else {
        tracing::warn!(
            target: "settings",
            key = "auto_light_theme",
            value = value,
            "unknown theme name — preview_auto_light_theme_inner no-op",
        );
        return;
    };
    if kind.is_auto() {
        return;
    }
    if auto_theme_setting_is_live("auto_light_theme") {
        crate::theme::Theme::apply_kind(kind);
    }
}

pub(in crate::app::dispatch) fn preview_auto_light_theme(
    _app: &mut AppView,
    new: String,
) -> Vec<Effect> {
    match crate::theme::canonical_name(&new) {
        Some(c) if c != crate::theme::ThemeKind::Auto.display_name() => {}
        _ => {
            tracing::error!(
                target: "settings",
                key = "auto_light_theme",
                value = %new,
                "Action::PreviewAutoLightTheme dispatched with invalid name — no-op",
            );
            return vec![];
        }
    };
    preview_auto_light_theme_inner(&new);
    vec![]
}

// default_model resolves the display name to a `ModelId`
// It then emits both `Effect::SwitchModel` (active session) and `Effect::PersistSetting` (next-session default)
// No live preview: a model switch has ACP side effects

/// State-only mutation for `default_model`: set `agent.session.models.current` to the supplied id.
/// Returns `true` if the catalog contains `id`; `false` otherwise.
pub(in crate::app::dispatch) fn set_default_model_inner(
    app: &mut AppView,
    id: &acp::ModelId,
) -> bool {
    let ActiveView::Agent(aid) = app.active_view else {
        return false;
    };
    {
        let Some(agent) = app.agents.get_mut(&aid) else {
            return false;
        };
        if !agent.session.models.adopt_pinned(id) {
            return false;
        }
        // Update the agent's session model state's current pointer
        // Subsequent reads (e.g. `current_model_name` via the pager snapshot) then reflect the new selection without waiting for the ACP roundtrip.
        // `set_current(_, None)` resets `reasoning_effort` to model default.
        agent.session.models.set_current(id.clone(), None);
    }
    // Mirror the new default into the app-level model state too
    // A later `/new` or `/clear` creates a fresh session by cloning `app.models` (`dispatch_new_session_inner_with_id`)
    // Without this mirror, that new session (and the welcome card it commits) would show the previous default until the next `example.invalid/models/update` roundtrip
    if app.models.adopt_pinned(id) {
        app.models.set_current(id.clone(), None);
    }
    true
}

/// Toast format for `default_model`, mirroring `save_theme_toast`.
/// Renders the user-friendly model name (NOT the internal id) so the toast text matches what the user typed.
fn save_default_model_toast(value: &str) -> String {
    format!("\u{2713} Default model: {value}")
}

/// Outer dispatcher for `Action::SetDefaultModel`. Switches and persists and toasts.
/// `PersistSetting` is emitted first for consistent rollback; `SwitchModel` second.
/// Idempotent: when the same model is already active, this is a no-op.
pub(in crate::app::dispatch) fn set_default_model(
    app: &mut AppView,
    new_id: acp::ModelId,
) -> Vec<Effect> {
    let ActiveView::Agent(aid) = app.active_view else {
        tracing::error!(
            target: "settings",
            key = "default_model",
            "Action::SetDefaultModel dispatched with no active agent — no-op",
        );
        return vec![];
    };

    // Snapshot the previous id and display name from the active agent's session (the same source `set_default_model_inner` mutates and the modal reads)
    let (prev_id, session_id, available_has_new, new_display) = {
        let Some(agent) = app.agents.get_mut(&aid) else {
            tracing::error!(
                target: "settings",
                key = "default_model",
                "Action::SetDefaultModel: active_view::Agent points to missing agent",
            );
            return vec![];
        };
        let prev_id = agent.session.models.current.clone();
        let session_id = agent.session.session_id.clone();
        let available_has_new = agent.session.models.adopt_pinned(&new_id);
        let new_display = agent.session.models.display_name_for(&new_id);
        (prev_id, session_id, available_has_new, new_display)
    };

    if !available_has_new {
        tracing::error!(
            target: "settings",
            key = "default_model",
            id = ?new_id,
            "Action::SetDefaultModel dispatched with model id not in catalog — \
             validator skew; no-op",
        );
        return vec![];
    }

    // Idempotent: the same model already active is a no-op
    if prev_id.as_ref() == Some(&new_id) {
        return vec![];
    }

    let did_mutate = set_default_model_inner(app, &new_id);
    debug_assert!(did_mutate, "available_has_new gate guarantees mutation");
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "default_model",
        new = ?new_display,
        new_id = %new_id.0,
        prev_id = ?prev_id.as_ref().map(|id| id.0.as_ref()),
        "setting changed",
    );
    app.show_toast(&save_default_model_toast(&new_display));

    // Persist the **model ID** (catalog key), not the display name.
    // would silently fail to resolve on the next startup.
    let mut effects: Vec<Effect> = Vec::new();
    {
        let new_id_str = new_id.0.to_string();
        let prev_id_str = prev_id
            .as_ref()
            .map(|id| id.0.to_string())
            .unwrap_or_default();
        effects.push(Effect::PersistSetting {
            key: "default_model",
            value: crate::settings::SettingValue::String(new_id_str),
            rollback_value: crate::settings::SettingValue::String(prev_id_str),
        });
    }

    // Best-effort session-level switch
    // The `Effect::SwitchModel` pipeline handles its own deferred switch when no session id exists yet (see line 583 of this file)
    if let Some(sid) = session_id {
        // We already hold a reference path to the agent above; re-borrow mutably here to flip `model_switch_pending`
        if let Some(agent) = app.agents.get_mut(&aid) {
            agent.session.model_switch_pending = true;
        }
        effects.push(Effect::SwitchModel {
            agent_id: aid,
            session_id: sid,
            choice: ModelChoice::new(new_id),
            prev_model_id: prev_id.clone(),
        });
    } else if let Some(agent) = app.agents.get_mut(&aid) {
        // No session id yet: stash for `EventLoop::on_session_created` to apply once the session id arrives
        // Mirrors `Action::SwitchModel` line 586
        agent.session.deferred_model_switch = Some(crate::app::agent::DeferredModelSwitch {
            model_id: new_id,
            effort: None,
            prev_model_id: prev_id,
        });
    }
    effects
}

/// Clear the default model override.
/// Persists `[models].default = None`; does NOT mutate the active session's current model.
pub(in crate::app::dispatch) fn clear_default_model(app: &mut AppView) -> Vec<Effect> {
    // Active-agent snapshot: the previous model ID for the rollback payload
    // Use the model ID (catalog key), not the display name, so that rollback persists a value `resolve_default_model` can match
    let prev_id_str = if let ActiveView::Agent(aid) = app.active_view
        && let Some(agent) = app.agents.get(&aid)
    {
        agent
            .session
            .models
            .current
            .as_ref()
            .map(|id| id.0.to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };

    // During the startup window `current` is None even if a default is on disk
    // Emit persist unconditionally; the shell de-dupes
    if prev_id_str.is_empty() {
        // Cosmetic toast even when the persist may be a no-op.
        tracing::info!(
            target: "settings",
            key = "default_model",
            value = "<cleared>",
            "setting changed (startup-window clear — pager mirror was already None; \
             persist proceeds to ensure disk state matches user intent)",
        );
        app.show_toast("\u{2713} Default model: cleared");
        return vec![Effect::PersistSetting {
            key: "default_model",
            value: crate::settings::SettingValue::String(String::new()),
            rollback_value: crate::settings::SettingValue::String(String::new()),
        }];
    }

    tracing::info!(
        target: "settings",
        key = "default_model",
        value = "<cleared>",
        prev_id = %prev_id_str,
        "setting changed",
    );
    refresh_open_settings_modals(app);
    app.show_toast("\u{2713} Default model: cleared");
    vec![Effect::PersistSetting {
        key: "default_model",
        value: crate::settings::SettingValue::String(String::new()),
        rollback_value: crate::settings::SettingValue::String(prev_id_str),
    }]
}

/// State-only mutation for one harness model slot. An empty `model_id`
/// removes the entry, which is what the modal reads as "(no override)".
pub(super) fn set_harness_model_inner(app: &mut AppView, slot_id: &str, model_id: String) {
    if model_id.is_empty() {
        app.current_ui.harness_models.remove(slot_id);
    } else {
        app.current_ui
            .harness_models
            .insert(slot_id.to_string(), model_id);
    }
}

/// Outer dispatcher for `Action::SetHarnessModel`. Mirror, persist, toast. An
/// empty `model_id` clears the slot. Idempotent. A non-empty id must be in
/// the active agent's catalog. The modal's picker only offers catalog
/// entries, so anything else is validator skew and is refused rather than
/// written.
pub(in crate::app::dispatch) fn set_harness_model(
    app: &mut AppView,
    slot_id: &'static str,
    model_id: String,
) -> Vec<Effect> {
    let Some(slot) = xai_grok_models::slot_by_id(slot_id) else {
        tracing::error!(
            target: "settings",
            slot = slot_id,
            "Action::SetHarnessModel dispatched with an unknown slot — no-op",
        );
        return vec![];
    };
    let prev = app
        .current_ui
        .harness_models
        .get(slot_id)
        .cloned()
        .unwrap_or_default();
    if prev == model_id {
        return vec![];
    }
    let Some(display) = catalog_display_name(app, slot_id, &model_id) else {
        return vec![];
    };
    set_harness_model_inner(app, slot_id, model_id.clone());
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = slot.setting_key(),
        new_id = %model_id,
        prev_id = %prev,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} {}: {display}", slot.label));
    vec![Effect::PersistSetting {
        key: slot.setting_key(),
        value: crate::settings::SettingValue::String(model_id),
        rollback_value: crate::settings::SettingValue::String(prev),
    }]
}

/// The toast text for a model picker commit: "cleared" for an empty id, else
/// the catalog display name. `None` refuses the commit. The modal's picker
/// only offers catalog entries, so an id outside the active agent's catalog
/// is validator skew. `target` names the slot or group in the log.
fn catalog_display_name(app: &mut AppView, target: &str, model_id: &str) -> Option<String> {
    if model_id.is_empty() {
        return Some("cleared".to_string());
    }
    let ActiveView::Agent(aid) = app.active_view else {
        tracing::error!(
            target: "settings",
            target_id = target,
            "model picker commit with no active agent — no-op",
        );
        return None;
    };
    let id = acp::ModelId::new(std::sync::Arc::from(model_id));
    let Some(agent) = app.agents.get_mut(&aid) else {
        tracing::error!(
            target: "settings",
            target_id = target,
            "model picker commit: active_view::Agent points to missing agent",
        );
        return None;
    };
    if !agent.session.models.adopt_pinned(&id) {
        tracing::error!(
            target: "settings",
            target_id = target,
            id = ?id,
            "model picker commit with id not in catalog — validator skew; no-op",
        );
        return None;
    }
    Some(agent.session.models.display_name_for(&id))
}

/// State-only mutation for one model group. An empty `model_id` removes the
/// entry, which is what the modal reads as "(no override)".
pub(super) fn set_model_group_model_inner(app: &mut AppView, group_id: &str, model_id: String) {
    if model_id.is_empty() {
        app.current_ui.model_group_models.remove(group_id);
    } else {
        app.current_ui
            .model_group_models
            .insert(group_id.to_string(), model_id);
    }
}

/// Outer dispatcher for `Action::SetModelGroupModel`. It acts as
/// [`set_harness_model`] does, on the `[model_groups.<id>] model` key.
pub(in crate::app::dispatch) fn set_model_group_model(
    app: &mut AppView,
    group_id: &'static str,
    model_id: String,
) -> Vec<Effect> {
    let Some(group) = crate::settings::model_groups::model_groups()
        .iter()
        .find(|g| g.id == group_id)
    else {
        tracing::error!(
            target: "settings",
            group = group_id,
            "Action::SetModelGroupModel dispatched with an unknown group — no-op",
        );
        return vec![];
    };
    let prev = app
        .current_ui
        .model_group_models
        .get(group_id)
        .cloned()
        .unwrap_or_default();
    if prev == model_id {
        return vec![];
    }
    let Some(display) = catalog_display_name(app, group_id, &model_id) else {
        return vec![];
    };
    set_model_group_model_inner(app, group_id, model_id.clone());
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = group.setting_key,
        new_id = %model_id,
        prev_id = %prev,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} {}: {display}", group.label));
    vec![Effect::PersistSetting {
        key: group.setting_key,
        value: crate::settings::SettingValue::String(model_id),
        rollback_value: crate::settings::SettingValue::String(prev),
    }]
}

/// State-only mutation for one subagent type. An empty `model_id` removes
/// the entry, which is what the modal reads as "(no override)".
pub(super) fn set_subagent_model_inner(app: &mut AppView, agent_type: &str, model_id: String) {
    if model_id.is_empty() {
        app.current_ui.subagent_models.remove(agent_type);
    } else {
        app.current_ui
            .subagent_models
            .insert(agent_type.to_string(), model_id);
    }
}

/// Outer dispatcher for `Action::SetSubagentModel`. It acts as
/// [`set_harness_model`] does, on `[subagents.models].<type>`.
pub(in crate::app::dispatch) fn set_subagent_model(
    app: &mut AppView,
    agent_type: &'static str,
    model_id: String,
) -> Vec<Effect> {
    let Some(row) = crate::settings::subagent_models::row_for_name(agent_type) else {
        tracing::error!(
            target: "settings",
            agent_type,
            "Action::SetSubagentModel dispatched with an unknown subagent type — no-op",
        );
        return vec![];
    };
    let prev = app
        .current_ui
        .subagent_models
        .get(agent_type)
        .cloned()
        .unwrap_or_default();
    if prev == model_id {
        return vec![];
    }
    let Some(display) = catalog_display_name(app, agent_type, &model_id) else {
        return vec![];
    };
    set_subagent_model_inner(app, agent_type, model_id.clone());
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = row.setting_key,
        new_id = %model_id,
        prev_id = %prev,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} {}: {display}", row.label));
    vec![Effect::PersistSetting {
        key: row.setting_key,
        value: crate::settings::SettingValue::String(model_id),
        rollback_value: crate::settings::SettingValue::String(prev),
    }]
}

// max_thoughts_width is an Int-valued setting
// The registry hands over an `i64`; it is clamped to `(min, max)` bounds and cast to `u16`
// Live application goes through `app.current_ui.max_thoughts_width`

/// Clamp `i64` to the registered `max_thoughts_width` bounds.
/// Bounds imported from `settings::defs` (single source of truth).
fn clamp_max_thoughts_width(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::MAX_THOUGHTS_WIDTH_MIN,
        crate::settings::defs::MAX_THOUGHTS_WIDTH_MAX,
    )
}

/// State-only mutation for `max_thoughts_width`.
/// Thinking blocks wrap at the new width, so every scrollback measures its rows again.
pub(super) fn set_max_thoughts_width_inner(app: &mut AppView, value: i64) {
    let columns = clamp_max_thoughts_width(value) as u16;
    app.current_ui.max_thoughts_width = columns;
    crate::appearance::cache::set_max_thoughts_width(columns);
    invalidate_all_scrollback_heights(app);
}

/// A setting that changes how rendered rows look. Each scrollback keeps its rows until its heights are invalid.
pub(super) fn invalidate_all_scrollback_heights(app: &mut AppView) {
    for agent in app.agents.values_mut() {
        agent.scrollback.invalidate_heights();
        for child in agent.subagent_views.values_mut() {
            child.scrollback.invalidate_heights();
        }
    }
}

/// Outer dispatcher for `Action::SetMaxThoughtsWidth`: state, refresh, persist, and toast.
pub(in crate::app::dispatch) fn set_max_thoughts_width(app: &mut AppView, new: i64) -> Vec<Effect> {
    let prev = app.current_ui.max_thoughts_width as i64;
    let clamped = clamp_max_thoughts_width(new);
    if prev == clamped {
        // Idempotent fast-path: no-op for redundant writes.
        // Matches the bool setters' idempotency contract
        return vec![];
    }
    set_max_thoughts_width_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "max_thoughts_width",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Max thoughts width: {clamped}"));
    vec![Effect::PersistSetting {
        key: "max_thoughts_width",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

fn clamp_min_output_tokens_per_sec(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::MIN_OUTPUT_TOKENS_PER_SEC_MIN,
        crate::settings::defs::MIN_OUTPUT_TOKENS_PER_SEC_MAX,
    )
}

fn clamp_output_rate_sustained_secs(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::OUTPUT_RATE_SUSTAINED_SECS_MIN,
        crate::settings::defs::OUTPUT_RATE_SUSTAINED_SECS_MAX,
    )
}

pub(super) fn set_min_output_tokens_per_sec_inner(app: &mut AppView, value: i64) {
    app.current_ui.min_output_tokens_per_sec = Some(clamp_min_output_tokens_per_sec(value) as u32);
}

pub(in crate::app::dispatch) fn set_min_output_tokens_per_sec(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.min_output_tokens_per_sec_value());
    let clamped = clamp_min_output_tokens_per_sec(new);
    if prev == clamped {
        return vec![];
    }
    set_min_output_tokens_per_sec_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "min_output_tokens_per_sec",
        value = clamped,
        "setting changed",
    );
    if clamped == 0 {
        app.show_toast("\u{2713} Minimum output tokens/sec: off");
    } else {
        app.show_toast(&format!("\u{2713} Minimum output tokens/sec: {clamped}"));
    }
    vec![Effect::PersistSetting {
        key: "min_output_tokens_per_sec",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

pub(super) fn set_output_rate_sustained_secs_inner(app: &mut AppView, value: i64) {
    app.current_ui.output_rate_sustained_secs =
        Some(clamp_output_rate_sustained_secs(value) as u32);
}

pub(in crate::app::dispatch) fn set_output_rate_sustained_secs(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.output_rate_sustained_secs_value());
    let clamped = clamp_output_rate_sustained_secs(new);
    if prev == clamped {
        return vec![];
    }
    set_output_rate_sustained_secs_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "output_rate_sustained_secs",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Slow-output grace period: {clamped}s"));
    vec![Effect::PersistSetting {
        key: "output_rate_sustained_secs",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

fn clamp_output_rate_window_secs(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::OUTPUT_RATE_WINDOW_SECS_MIN,
        crate::settings::defs::OUTPUT_RATE_WINDOW_SECS_MAX,
    )
}

fn clamp_output_rate_max_retries(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::OUTPUT_RATE_MAX_RETRIES_MIN,
        crate::settings::defs::OUTPUT_RATE_MAX_RETRIES_MAX,
    )
}

pub(super) fn set_output_rate_window_secs_inner(app: &mut AppView, value: i64) {
    app.current_ui.output_rate_window_secs = Some(clamp_output_rate_window_secs(value) as u32);
}

pub(in crate::app::dispatch) fn set_output_rate_window_secs(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.output_rate_window_secs_value());
    let clamped = clamp_output_rate_window_secs(new);
    if prev == clamped {
        return vec![];
    }
    set_output_rate_window_secs_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "output_rate_window_secs",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Output-rate window: {clamped}s"));
    vec![Effect::PersistSetting {
        key: "output_rate_window_secs",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

pub(super) fn set_output_rate_max_retries_inner(app: &mut AppView, value: i64) {
    app.current_ui.output_rate_max_retries = Some(
        xai_grok_shell::util::config::output_rate_max_retries_from_setting(
            clamp_output_rate_max_retries(value),
        ),
    );
}

pub(in crate::app::dispatch) fn set_output_rate_max_retries(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = xai_grok_shell::util::config::output_rate_max_retries_to_setting(
        app.current_ui.output_rate_max_retries_value(),
    );
    let clamped = clamp_output_rate_max_retries(new);
    if prev == clamped {
        return vec![];
    }
    set_output_rate_max_retries_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "output_rate_max_retries",
        value = clamped,
        "setting changed",
    );
    if clamped == 0 {
        app.show_toast("\u{2713} Slow-output retries: off");
    } else if clamped < 0 {
        app.show_toast("\u{2713} Slow-output retries: unlimited");
    } else {
        app.show_toast(&format!("\u{2713} Slow-output retries: {clamped}"));
    }
    vec![Effect::PersistSetting {
        key: "output_rate_max_retries",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

fn clamp_ttft_timeout_secs(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::TTFT_TIMEOUT_SECS_MIN,
        crate::settings::defs::TTFT_TIMEOUT_SECS_MAX,
    )
}

pub(super) fn set_ttft_timeout_secs_inner(app: &mut AppView, value: i64) {
    app.current_ui.ttft_timeout_secs = Some(clamp_ttft_timeout_secs(value) as u32);
}

pub(in crate::app::dispatch) fn set_ttft_timeout_secs(app: &mut AppView, new: i64) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.ttft_timeout_secs_value());
    let clamped = clamp_ttft_timeout_secs(new);
    if prev == clamped {
        return vec![];
    }
    set_ttft_timeout_secs_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "ttft_timeout_secs",
        value = clamped,
        "setting changed",
    );
    if clamped == 0 {
        app.show_toast("\u{2713} First-token timeout: off");
    } else {
        app.show_toast(&format!("\u{2713} First-token timeout: {clamped}s"));
    }
    vec![Effect::PersistSetting {
        key: "ttft_timeout_secs",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

pub(super) fn set_request_priority_inner(
    app: &mut AppView,
    lane: RequestLane,
    priority: RequestPriority,
) {
    let value = Some(priority.as_canonical().to_owned());
    match lane {
        RequestLane::Main => app.current_ui.request_priority = value,
        RequestLane::Background => app.current_ui.background_request_priority = value,
    }
}

/// The config watcher of each agent loads the saved value, and the next request takes it.
pub(in crate::app::dispatch) fn set_request_priority(
    app: &mut AppView,
    lane: RequestLane,
    new: RequestPriority,
) -> Vec<Effect> {
    let prev = crate::settings::request_priority_of(&app.current_ui, lane);
    if prev == new {
        return vec![];
    }
    set_request_priority_inner(app, lane, new);
    refresh_open_settings_modals(app);
    let key = lane.setting_key();
    tracing::info!(target: "settings", key, value = new.as_canonical(), "setting changed");
    let label = match lane {
        RequestLane::Main => "Main session priority",
        RequestLane::Background => "Background priority",
    };
    app.show_toast(&format!("\u{2713} {label}: {}", new.as_canonical()));
    vec![Effect::PersistSetting {
        key,
        value: crate::settings::SettingValue::Enum(new.as_canonical()),
        rollback_value: crate::settings::SettingValue::Enum(prev.as_canonical()),
    }]
}

fn clamp_thinking_summary_history_window_secs(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::THINKING_SUMMARY_HISTORY_WINDOW_SECS_MIN,
        crate::settings::defs::THINKING_SUMMARY_HISTORY_WINDOW_SECS_MAX,
    )
}

fn clamp_thinking_summary_history_min_count(value: i64) -> i64 {
    value.clamp(
        crate::settings::defs::THINKING_SUMMARY_HISTORY_MIN_COUNT_MIN,
        crate::settings::defs::THINKING_SUMMARY_HISTORY_MIN_COUNT_MAX,
    )
}

pub(super) fn set_thinking_summary_history_window_secs_inner(app: &mut AppView, value: i64) {
    app.current_ui.thinking_summary_history_window_secs =
        Some(clamp_thinking_summary_history_window_secs(value) as u32);
}

pub(in crate::app::dispatch) fn set_thinking_summary_history_window_secs(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.thinking_summary_history_window_secs_value());
    let clamped = clamp_thinking_summary_history_window_secs(new);
    if prev == clamped {
        return vec![];
    }
    set_thinking_summary_history_window_secs_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "thinking_summary_history_window_secs",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Thinking-summary lookback: {clamped}s"));
    vec![Effect::PersistSetting {
        key: "thinking_summary_history_window_secs",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

pub(super) fn set_thinking_summary_history_min_count_inner(app: &mut AppView, value: i64) {
    app.current_ui.thinking_summary_history_min_count =
        Some(clamp_thinking_summary_history_min_count(value) as u32);
}

pub(in crate::app::dispatch) fn set_thinking_summary_history_min_count(
    app: &mut AppView,
    new: i64,
) -> Vec<Effect> {
    let prev = i64::from(app.current_ui.thinking_summary_history_min_count_value());
    let clamped = clamp_thinking_summary_history_min_count(new);
    if prev == clamped {
        return vec![];
    }
    set_thinking_summary_history_min_count_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "thinking_summary_history_min_count",
        value = clamped,
        "setting changed",
    );
    app.show_toast(&format!("\u{2713} Thinking-summary minimum: {clamped}"));
    vec![Effect::PersistSetting {
        key: "thinking_summary_history_min_count",
        value: crate::settings::SettingValue::Int(clamped),
        rollback_value: crate::settings::SettingValue::Int(prev),
    }]
}

// The `auto_compact_threshold_percent` setter was removed alongside its registry entry
// The mirror field stays for compat

// show_tips is a SHELL-OWNED `Option<bool>` setter
// A change resolves the tip list again in the running pager.
// The first commit of the default value persists, so the resolver can tell user intent from a managed default

/// Effective-default lookup for the `Option<bool>` AppView mirrors (`show_tips`, ask_user_question timeout).
/// Matches the consumer's `.unwrap_or(...)` fallback.
pub(super) fn pr13_effective_default(key: &str) -> Option<bool> {
    use xai_grok_tools::implementations::grok_build::ask_user_question;
    match key {
        "show_tips" => Some(true),
        "toolset.ask_user_question.timeout_enabled" => {
            Some(ask_user_question::DEFAULT_ASK_USER_QUESTION_TIMEOUT_ENABLED)
        }
        _ => None,
    }
}

/// Set the mirror for `show_tips` and resolve the tip list again.
pub(super) fn set_show_tips_inner(app: &mut AppView, value: bool) {
    app.show_tips = Some(value);
    apply_show_tips(app, value);
}

/// Resolve the tip list with `show` in place of the user key, because the write of it is still pending.
pub(super) fn apply_show_tips(app: &mut AppView, show: bool) {
    let requirements = xai_grok_shell::config::load_merged_requirements();
    let managed = xai_grok_shell::config::load_managed_config().ok();
    let mut user = xai_grok_shell::config::load_from_disk()
        .unwrap_or_else(|_| toml::Value::Table(Default::default()));
    if let toml::Value::Table(root) = &mut user
        && let toml::Value::Table(cli) = root
            .entry("cli")
            .or_insert_with(|| toml::Value::Table(Default::default()))
    {
        cli.insert("show_tips".to_owned(), toml::Value::Boolean(show));
    }
    app.tips = xai_grok_shell::util::config::resolve_tips(
        requirements.as_ref(),
        Some(&user),
        managed.as_ref(),
        app.remote_tips.as_deref(),
    );
    if app.tips.is_empty() {
        app.tip = None;
    } else if app.tip.is_none() {
        let grok_home = xai_grok_tools::util::grok_home::grok_home();
        app.tip = xai_grok_shell::util::tips::pick_and_advance(&app.tips, &grok_home);
    }
}

/// Outer dispatcher for `Action::SetShowTips`.
pub(in crate::app::dispatch) fn set_show_tips(app: &mut AppView, new: bool) -> Vec<Effect> {
    let prev_state = app.show_tips;
    let prev_effective = prev_state.unwrap_or(true);
    if prev_effective == new && prev_state.is_some() {
        // Idempotent fast-path
        // `.is_some()` lets the first commit of the default value persist (so the resolver sees user intent)
        return vec![];
    }
    set_show_tips_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(target: "settings", key = "show_tips", value = new, "setting changed");
    app.show_toast(&save_success_toast("Show tips", new));
    vec![Effect::PersistSetting {
        key: "show_tips",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev_effective),
    }]
}

// display_refresh_auto_cadence is a SHELL-OWNED nested Option on `[ui.display_refresh].auto_cadence_enabled`.

/// Set the mirror for `display_refresh_auto_cadence` and resolve the draw and scroll clocks again.
pub(super) fn set_display_refresh_auto_cadence_inner(app: &mut AppView, value: bool) {
    app.current_ui.display_refresh.auto_cadence_enabled = Some(value);
    apply_motion_clocks(
        app,
        crate::app::display_refresh_startup::resolve_live(
            value,
            app.remote_display_refresh.as_ref(),
        ),
    );
}

/// The event loop reads `motion_clocks` on each draw. The scroll state keeps its own copy.
pub(super) fn apply_motion_clocks(
    app: &mut AppView,
    clocks: crate::app::display_refresh_startup::MotionClocks,
) {
    tracing::debug!(
        min_draw_ms = clocks.min_draw_interval.as_millis() as u64,
        scroll_ms = clocks.scroll_cadence.as_millis() as u64,
        "motion clocks applied"
    );
    app.motion_clocks = clocks;
    app.scroll_state.set_redraw_cadence(clocks.scroll_cadence);
}

/// Outer dispatcher for `Action::SetDisplayRefreshAutoCadence`.
pub(in crate::app::dispatch) fn set_display_refresh_auto_cadence(
    app: &mut AppView,
    new: bool,
) -> Vec<Effect> {
    use xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED;
    let prev_state = app.current_ui.display_refresh.auto_cadence_enabled;
    let prev_effective = prev_state.unwrap_or(DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED);
    if prev_effective == new && prev_state.is_some() {
        return vec![];
    }
    set_display_refresh_auto_cadence_inner(app, new);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key = "display_refresh_auto_cadence",
        value = new,
        "setting changed",
    );
    app.show_toast(&save_success_toast("Match display refresh rate", new));
    vec![Effect::PersistSetting {
        key: "display_refresh_auto_cadence",
        value: crate::settings::SettingValue::Bool(new),
        rollback_value: crate::settings::SettingValue::Bool(prev_effective),
    }]
}

fn config_value_text(value: &crate::settings::SettingValue) -> String {
    match value {
        crate::settings::SettingValue::Bool(true) => "on".to_owned(),
        crate::settings::SettingValue::Bool(false) => "off".to_owned(),
        crate::settings::SettingValue::Enum(s) => {
            if s.is_empty() {
                "inherit".to_owned()
            } else {
                (*s).to_owned()
            }
        }
        crate::settings::SettingValue::String(s) if s.is_empty() => "default".to_owned(),
        crate::settings::SettingValue::String(s) => s.clone(),
        crate::settings::SettingValue::Int(i) => i.to_string(),
    }
}

/// Commit one generic config-file row, live-apply it where the pager owns a reader, and persist it.
pub(in crate::app::dispatch) fn set_config_value(
    app: &mut AppView,
    key: crate::settings::SettingKey,
    value: crate::settings::SettingValue,
) -> Vec<Effect> {
    let Some(def) = crate::settings::config_rows::row_def(key) else {
        return vec![];
    };
    let pager = super::ui::build_pager_snapshot(app);
    let Some(previous) = crate::settings::config_rows::current_value(key, &app.current_ui, &pager)
    else {
        return vec![];
    };
    if previous == value {
        return vec![];
    }
    apply_config_value_live(app, key, &value);
    refresh_open_settings_modals(app);
    tracing::info!(
        target: "settings",
        key,
        value = %config_value_text(&value),
        "setting changed"
    );
    app.show_toast(&format!(
        "\u{2713} {}: {}",
        def.label,
        config_value_text(&value)
    ));
    vec![Effect::PersistSetting {
        key,
        value,
        rollback_value: previous,
    }]
}

fn config_bool_user_override(
    def: &crate::settings::config_rows::ConfigRowDef,
    value: &crate::settings::SettingValue,
) -> Option<bool> {
    match value {
        crate::settings::SettingValue::Bool(b)
            if *value != crate::settings::config_rows::default_value(def) =>
        {
            Some(*b)
        }
        _ => None,
    }
}

/// Put `value` into the running app's state for the generic row `key`.
pub(in crate::app::dispatch) fn apply_config_value_live(
    app: &mut AppView,
    key: crate::settings::SettingKey,
    value: &crate::settings::SettingValue,
) {
    use crate::settings::SettingValue;
    let Some(def) = crate::settings::config_rows::row_def(key) else {
        return;
    };
    app.config_values.insert(key, value.clone());
    match def.json_path {
        "ui.voice.language" => {
            if let SettingValue::Enum(s) = value {
                app.voice_config.language = (*s).to_owned();
            }
        }
        "ui.voice.sample_rate" => {
            if let SettingValue::Int(i) = value {
                app.voice_config.sample_rate = (*i).clamp(0, i64::from(u32::MAX)) as u32;
            }
        }
        "ui.voice.stt_endpointing_ms" => {
            if let SettingValue::Int(i) = value {
                app.voice_config.stt_endpointing_ms = (*i).clamp(0, i64::from(u32::MAX)) as u32;
            }
        }
        "ui.voice.stt_interim_results" => {
            if let SettingValue::Bool(b) = value {
                app.voice_config.stt_interim_results = *b;
            }
        }
        "ui.dashboard.enabled" => {
            let enabled = matches!(value, SettingValue::Bool(true));
            if let Some(persisted) = app.dashboard_persisted.as_mut() {
                persisted.enabled = enabled;
            }
            for agent in app.agents.values_mut() {
                agent.set_dashboard_visible(enabled);
            }
        }
        "ui.dashboard.grouping" => {
            let directory = matches!(value, SettingValue::Enum("directory"));
            let grouping = if directory {
                crate::views::dashboard::Grouping::Directory
            } else {
                crate::views::dashboard::Grouping::State
            };
            if let Some(persisted) = app.dashboard_persisted.as_mut() {
                persisted.grouping = grouping;
            }
            if app.workspace_dashboard_enabled {
                let workspace_grouping = if directory {
                    crate::app::workspace_layout::WorkspaceGrouping::Directory
                } else {
                    crate::app::workspace_layout::WorkspaceGrouping::State
                };
                if let Some(dashboard) = app.dashboard.as_mut() {
                    dashboard.observe_workspace_grouping(workspace_grouping.into());
                }
                let _ = app
                    .workspace_membership
                    .request_grouping(workspace_grouping);
            } else if let Some(dashboard) = app.dashboard.as_mut() {
                dashboard.grouping = grouping;
            }
        }
        "cli.session_picker_grouped" => {
            if let SettingValue::Bool(b) = value {
                app.session_picker_grouped = *b;
            }
        }
        "features.voice_mode" => {
            let remote = Feature::VoiceMode.remote_value(app.remote_display_refresh.as_ref());
            let enabled = crate::app::resolve_voice_mode_with_user(
                Some(config_bool_user_override(def, value)),
                remote,
                app.is_api_key_auth,
            );
            if !enabled {
                app.voice_reset();
                app.voice_ui_active = false;
            }
            app.apply_voice_mode_enabled(enabled);
        }
        "features.dock" => {
            let remote = Feature::Dock.remote_value(app.remote_display_refresh.as_ref());
            let enabled = crate::app::resolve_feature_with_user(
                Feature::Dock,
                Some(config_bool_user_override(def, value)),
                remote,
            );
            crate::views::dock::set_enabled(enabled);
        }
        "features.terminal_theme" => {
            let remote = Feature::TerminalTheme.remote_value(app.remote_display_refresh.as_ref());
            let enabled = crate::app::resolve_feature_with_user(
                Feature::TerminalTheme,
                Some(config_bool_user_override(def, value)),
                remote,
            );
            crate::theme::cache::set_terminal_theme_enabled(enabled);
            if !enabled && crate::theme::cache::selected_kind().is_terminal_native() {
                let fallback = crate::theme::cache::resolve_initial_theme_no_osc11();
                if crate::theme::cache::terminal_native_locked() {
                    crate::theme::cache::set(fallback);
                } else {
                    crate::theme::Theme::apply_kind(fallback);
                }
            }
        }
        "features.cancel_rewind" => {
            let remote = Feature::CancelRewind.remote_value(app.remote_display_refresh.as_ref());
            app.cancel_rewind_enabled = crate::app::resolve_feature_with_user(
                Feature::CancelRewind,
                Some(config_bool_user_override(def, value)),
                remote,
            );
        }
        "features.zdr_access_enabled" => {
            app.zdr_access_enabled = crate::app::resolve_zdr_access_with_user(
                config_bool_user_override(def, value),
                app.remote_display_refresh.as_ref(),
            );
        }
        "features.feedback_trace_card" => {
            let remote =
                Feature::FeedbackTraceCard.remote_value(app.remote_display_refresh.as_ref());
            app.feedback_trace_card_enabled = crate::app::resolve_feature_with_user(
                Feature::FeedbackTraceCard,
                Some(config_bool_user_override(def, value)),
                remote,
            );
        }
        _ if def.json_path.starts_with("ui.") => {
            crate::settings::config_rows::set_ui_config_value(&mut app.current_ui, def, value);
            match key {
                "cursor_blink" => {
                    crate::app::apply_cursor_style_live(
                        &app.escape_writer,
                        app.current_ui.cursor_blink,
                    );
                }
                "mouse_reporting_toggle" => {
                    let on = matches!(value, SettingValue::Bool(true));
                    crate::app::MOUSE_REPORTING_TOGGLE_ENABLED
                        .store(on, std::sync::atomic::Ordering::Release);
                }
                "cancel_subagents_on_turn_cancel" => match value {
                    SettingValue::Enum("always_stop") => {
                        crate::app::dispatch::turn::apply_cancel_subagents_preference_global(
                            app, true,
                        );
                    }
                    SettingValue::Enum("always_continue") => {
                        crate::app::dispatch::turn::apply_cancel_subagents_preference_global(
                            app, false,
                        );
                    }
                    _ => {
                        app.current_ui.cancel_subagents_on_turn_cancel = None;
                        for agent in app.agents.values_mut() {
                            agent.cancel_subagents_preference = None;
                        }
                    }
                },
                _ if def.json_path.starts_with("ui.display_refresh.") => {
                    let clocks = crate::app::display_refresh_startup::resolve_live_settings(
                        &app.current_ui.display_refresh,
                        app.remote_display_refresh.as_ref(),
                    );
                    apply_motion_clocks(app, clocks);
                }
                _ if def.json_path.starts_with("ui.status_line.") => {
                    crate::app::status_line::metrics::global()
                        .report_config(&app.current_ui.status_line);
                    app.refresh_status_line_now();
                }
                _ => {}
            }
        }
        _ => {}
    }
}
