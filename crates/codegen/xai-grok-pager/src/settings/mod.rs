//! Settings registry and modal: the canonical place for user preferences.
//!
//! The settings system is a pure-metadata registry of every user-tunable preference in the pager.
//! See `registry.rs` for the data model `defs.rs` for the catalog of registered settings, and `layout.rs` for where each row sits in the sheet.
//!
//! ## Architecture
//!
//! - **`SettingMeta`** is pure metadata: no function pointers, no closures, no `dyn`.
//!   Each entry declares its key, category, owner, kind, and discoverability metadata (label, description, keywords).
//! - **Defaults** come from `UiConfig::default()` for SHELL/SHARED settings; pager-supplied for PAGER-owned.
//! - **Reads** snapshot the live `UiConfig` (and pager-local state for PAGER-owned).
//!   The modal carries the snapshot for the duration of one open session.
//! - **Writes** are typed `Action::SetX(value)` variants dispatched directly by the modal (no `compute()` indirection, no `Vec<Action>` factories).
//!   Persistence goes through `Effect::PersistSetting`, which routes to `xai_grok_shell::util::config::set_<field>(value).await`.
//!
//! The registry is built once in `main` and threaded through `AppView::settings_registry: Arc<SettingsRegistry>`.
//! This mirrors the `ActionRegistry` pattern. No `LazyLock`, no global state.

#[cfg(test)]
mod config_coverage_tests;
pub mod config_rows;
pub mod context_limits;
pub mod defs;
pub mod layout;
pub mod model_groups;
pub mod registry;
pub mod subagent_models;

pub(crate) use registry::request_priority_of;
pub use registry::{
    CodingDataSharingLock, DynamicEnumSource, EnumChoice, FeatureOverrideState, ModelTiers,
    OwnedEnumChoice, PagerLocalSnapshot, PendingWrite, SettingCategory, SettingKey, SettingKind,
    SettingMeta, SettingOwner, SettingValue, SettingsRegistry, StringValidator,
    canonical_hunk_tracker_mode, canonical_voice_capture_mode, canonical_voice_stt_language,
    current_value_for, default_value_for, dynamic_enum_choices, embedding_model_value_text,
    model_choices, model_level_choices,
};
