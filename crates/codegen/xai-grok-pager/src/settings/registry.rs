//! Settings registry: a data model of pure metadata.
//!
//! See the module-level docs in `mod.rs` for the architectural rationale.

use std::sync::Arc;

use agent_client_protocol as acp;
use xai_grok_sampling_types::{RequestLane, RequestPriority};
use xai_grok_shell::agent::config::{
    ConfigSource, Feature, FeatureConfigLayers, FeatureSources, Resolved, UiConfig,
};
use xai_grok_shell::config::EffectiveConfigLayers;
use xai_grok_shell::util::config::{DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED, RemoteSettings};
use xai_grok_tools::implementations::grok_build::ask_user_question;

use crate::acp::model_tree::{ModelTree, TreePath, TreeRow};

/// Stable identity for a setting. We deliberately do NOT use a `SettingId` enum: enum renames would ripple through
/// call sites.
pub type SettingKey = &'static str;

/// Ownership class for a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingOwner {
    /// In-memory pager state; no disk write (e.g. `multiline_mode`).
    Pager,
    /// Shell schema, shell-mediated write, no pager-side cache.
    Shell,
    /// Shell schema plus a pager-side thread-local cache for the render hot path.
    Shared,
}

/// A section of the Settings sheet. `settings/layout.rs` puts each row in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingCategory {
    Appearance,
    Conversation,
    Models,
    Permissions,
    Editor,
    Mouse,
    Voice,
    Agent,
    Subagents,
    Tools,
    Integrations,
    Context,
    Session,
    Git,
    Reliability,
    Advanced,
}

impl SettingCategory {
    /// Render order: how grok looks, then what it runs and may do, then how you type, then the rest.
    pub const ALL: &'static [Self] = &[
        Self::Appearance,
        Self::Conversation,
        Self::Models,
        Self::Permissions,
        Self::Editor,
        Self::Mouse,
        Self::Voice,
        Self::Agent,
        Self::Subagents,
        Self::Tools,
        Self::Integrations,
        Self::Context,
        Self::Session,
        Self::Git,
        Self::Reliability,
        Self::Advanced,
    ];

    /// Section-header label as rendered in the modal.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Conversation => "Conversation View",
            Self::Models => "Models",
            Self::Permissions => "Permissions & Safety",
            Self::Editor => "Prompt & Input",
            Self::Mouse => "Mouse, Scrolling & Copy",
            Self::Voice => "Voice",
            Self::Agent => "Agent Behavior",
            Self::Subagents => "Subagents",
            Self::Tools => "Tools",
            Self::Integrations => "MCP & Integrations",
            Self::Context => "Context & Memory",
            Self::Session => "Sessions & Dashboard",
            Self::Git => "Git & Worktrees",
            Self::Reliability => "Speed & Reliability",
            Self::Advanced => "Advanced",
        }
    }
}

/// One choice in an `Enum` setting.
#[derive(Debug, Clone, Copy)]
pub struct EnumChoice {
    /// Canonical persisted value (e.g. `"groknight"`).
    pub canonical: &'static str,
    /// Display label shown in the chooser (e.g. `"Grok Night"`).
    pub display: &'static str,
    /// Sub-text shown in the chooser sheet (e.g. `"Dark + magenta accent"`).
    pub description: &'static str,
}

/// Runtime-built enum choice for `SettingKind::DynamicEnum` settings whose choices come from a `PagerLocalSnapshot` at picker-open time.
/// The fields are owned `String`s because the values come from runtime catalogs.
#[derive(Debug, Clone)]
pub struct OwnedEnumChoice {
    pub canonical: String,
    pub display: String,
    pub description: String,
    /// More text the picker search matches, but does not draw. A model choice holds its model id here.
    pub search_extra: String,
    /// The catalog id of the model this choice names.
    pub model_id: Option<String>,
    /// The level this choice opens. Such a choice commits nothing.
    pub opens: Option<TreePath>,
}

impl OwnedEnumChoice {
    /// A row of the model tree. A row that opens a level has a canonical no setting stores.
    pub fn from_tree_row(row: TreeRow) -> Self {
        let canonical = match (&row.leaf, &row.opens) {
            (Some(id), _) => id.clone(),
            (None, Some(path)) => format!(
                "\u{1f}{}\u{1f}{}",
                path.model,
                path.provider.as_deref().unwrap_or_default()
            ),
            (None, None) => String::new(),
        };
        Self {
            canonical,
            display: row.label,
            description: row.detail,
            search_extra: row.model_id.clone(),
            model_id: Some(row.model_id),
            opens: row.opens,
        }
    }
}

/// The rows of one level of `tree`, or of a search when the model list has a query.
pub fn model_level_choices(
    tree: &ModelTree,
    path: Option<&TreePath>,
    query: &str,
) -> Vec<OwnedEnumChoice> {
    let rows = match path {
        None if query.trim().is_empty() => tree.root_rows(),
        None => tree.search(query),
        Some(path) => {
            let query = query.trim().to_lowercase();
            tree.rows(path)
                .into_iter()
                .filter(|row| {
                    row.label.to_lowercase().contains(&query)
                        || row.model_id.to_lowercase().contains(&query)
                })
                .collect()
        }
    };
    rows.into_iter()
        .map(OwnedEnumChoice::from_tree_row)
        .collect()
}

/// Source of runtime choices for a `SettingKind::DynamicEnum`.
/// `#[non_exhaustive]` allows adding new sources without breaking matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DynamicEnumSource {
    /// Models from the active session's catalog.
    /// Prepends a `"(no override)"` sentinel so the user can clear the setting.
    ActiveModelCatalog,
    /// The embedding models that the configured providers list.
    EmbeddingModels,
}

/// The label of the automatic embedding choice.
pub const AUTOMATIC_EMBEDDING_LABEL: &str = "Automatic";

/// What the automatic embedding choice resolves to right now.
fn automatic_embedding_description(snapshot: &PagerLocalSnapshot) -> String {
    match snapshot.embedding.models.first() {
        Some(model) => format!(
            "Uses {} from {} ({}).",
            model.model, model.provider, model.endpoint
        ),
        None => "No configured provider lists an embedding model. Recall matches on words alone."
            .to_string(),
    }
}

/// The text the Embedding model row shows for the stored `value`.
pub fn embedding_model_value_text(value: &str, snapshot: &PagerLocalSnapshot) -> String {
    if !value.is_empty() {
        return value.to_string();
    }
    match snapshot.embedding.models.first() {
        Some(model) => format!("automatic \u{00B7} {}", model.model),
        None => "automatic \u{00B7} words only".to_string(),
    }
}

fn embedding_model_choices(snapshot: &PagerLocalSnapshot) -> Vec<OwnedEnumChoice> {
    let mut out = Vec::with_capacity(snapshot.embedding.models.len() + 2);
    out.push(OwnedEnumChoice {
        canonical: String::new(),
        display: AUTOMATIC_EMBEDDING_LABEL.to_string(),
        description: automatic_embedding_description(snapshot),
        search_extra: String::new(),
        model_id: None,
        opens: None,
    });
    out.extend(snapshot.embedding.models.iter().map(|model| {
        let kind = if model.local { " \u{00B7} local" } else { "" };
        OwnedEnumChoice {
            canonical: model.id.clone(),
            display: model.model.clone(),
            description: format!("{} \u{00B7} {}{kind}", model.provider, model.endpoint),
            search_extra: format!("{} {}", model.provider, model.endpoint),
            model_id: None,
            opens: None,
        }
    }));
    // A model the config file names stays in the list, so the picker opens on it.
    let memory = &snapshot.memory_settings;
    if let Some(current) = memory.embedding_model.as_deref().map(str::trim)
        && !current.is_empty()
        && !out.iter().any(|choice| choice.canonical == current)
    {
        let description = match memory.embedding_base_url.as_deref() {
            Some(url) => format!("from config.json \u{00B7} {url}"),
            None => "from config.json \u{00B7} no provider lists it".to_string(),
        };
        out.push(OwnedEnumChoice {
            canonical: current.to_string(),
            display: current.to_string(),
            description,
            search_extra: String::new(),
            model_id: None,
            opens: None,
        });
    }
    out
}

/// The rows a typed model name adds to the embedding picker: that name on each provider.
/// A provider can serve a model that its listing leaves out. A name with a space is a
/// search, not a model.
pub fn typed_embedding_model_choices(
    query: &str,
    snapshot: &PagerLocalSnapshot,
) -> Vec<OwnedEnumChoice> {
    let typed = query.trim();
    if typed.is_empty() || typed.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    snapshot
        .embedding
        .providers
        .iter()
        .map(|provider| (provider, format!("{}/{typed}", provider.id)))
        .filter(|(_, id)| {
            !snapshot
                .embedding
                .models
                .iter()
                .any(|model| model.id == *id)
        })
        .map(|(provider, id)| {
            let kind = if provider.local {
                " \u{00B7} local"
            } else {
                ""
            };
            OwnedEnumChoice {
                canonical: id,
                display: typed.to_string(),
                description: format!(
                    "{} \u{00B7} {}{kind} \u{00B7} not in its listing",
                    provider.id, provider.endpoint
                ),
                search_extra: String::new(),
                model_id: None,
                opens: None,
            }
        })
        .collect()
}

/// Build the owned choice list for a `DynamicEnum` at picker-open time.
/// `ActiveModelCatalog` prepends a "(no override)" choice with an empty canonical at index 0 for clearing the setting.
pub fn dynamic_enum_choices(
    source: DynamicEnumSource,
    snapshot: &PagerLocalSnapshot,
) -> Vec<OwnedEnumChoice> {
    match source {
        DynamicEnumSource::EmbeddingModels => embedding_model_choices(snapshot),
        DynamicEnumSource::ActiveModelCatalog => model_choices(snapshot, None, ""),
    }
}

/// The choices of a model setting. "(no override)" clears it, and leads the model list.
pub fn model_choices(
    snapshot: &PagerLocalSnapshot,
    path: Option<&TreePath>,
    query: &str,
) -> Vec<OwnedEnumChoice> {
    const CLEAR: &str = "(no override)";
    let mut out = Vec::new();
    if path.is_none() && CLEAR.contains(&query.trim().to_lowercase()) {
        out.push(OwnedEnumChoice {
            canonical: String::new(),
            display: CLEAR.to_string(),
            description: "Inherit the default model (no per-user override).".to_string(),
            search_extra: String::new(),
            model_id: None,
            opens: None,
        });
    }
    out.extend(model_level_choices(&snapshot.tree(), path, query));
    out
}

/// Compare labels case-insensitively, with each run of digits compared as a number. So
/// `glm-4.7` sorts before `glm-10`.
pub fn natural_cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        let (Some(&ca), Some(&cb)) = (a.peek(), b.peek()) else {
            return a.peek().is_some().cmp(&b.peek().is_some());
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut da = String::new();
            while let Some(c) = a.next_if(|c| c.is_ascii_digit()) {
                da.push(c);
            }
            let mut db = String::new();
            while let Some(c) = b.next_if(|c| c.is_ascii_digit()) {
                db.push(c);
            }
            let ta = da.trim_start_matches('0');
            let tb = db.trim_start_matches('0');
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
            if ord != Ordering::Equal {
                return ord;
            }
            continue;
        }
        let ord = ca.to_lowercase().cmp(cb.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        a.next();
        b.next();
    }
}

/// The label a model choice shows.
pub fn model_choice_label(name: &str, id: &acp::ModelId) -> String {
    if name.trim().is_empty() {
        id.0.to_string()
    } else {
        name.to_owned()
    }
}

/// String validator applied at write time. Unicode categories to prevent Trojan-Source visual spoofing. New input
/// paths must re-apply this filter.
#[derive(Debug, Clone, Copy)]
pub enum StringValidator {
    /// Non-empty, no whitespace. Used for model ids.
    NonEmptyToken,
    /// Validated against the live model catalog at commit time.
    /// Empty input is accepted as a sentinel that clears the default.
    KnownModel,
    /// Empty, or an absolute HTTP(S) URL without a query or fragment.
    HttpUrlOrEmpty,
    /// No constraint (any UTF-8 accepted).
    Any,
    /// A token count. Empty, `0` and `none` remove the value.
    TokenAmount,
    /// A decimal number. Empty removes the value.
    Number,
}

/// Value-kind metadata, including per-kind defaults.
/// `#[non_exhaustive]` allows adding new kinds without breaking matches.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SettingKind {
    Bool {
        default: bool,
    },
    /// Free-form (or validated) string.
    String {
        default: &'static str,
        validator: StringValidator,
    },
    /// Stringly-typed choice from a static catalog.
    Enum {
        default: &'static str,
        choices: &'static [EnumChoice],
        /// When `true`, navigating the chooser previews changes live; Esc reverts to the original value.
        supports_preview: bool,
    },
    /// Bounded integer.
    /// Modal stepper step sizes are derived from `(max - min)` (see `int_step_sizes` in the settings modal).
    Int {
        default: i64,
        min: i64,
        max: i64,
    },
    /// Choice from a runtime-resolved catalog (e.g. available models).
    /// Persists as `SettingValue::String(canonical)`.
    DynamicEnum {
        default: &'static str,
        source: DynamicEnumSource,
        supports_preview: bool,
    },
    /// A navigational row that opens a sub-sheet of `children` (other registered settings, by key). Children are hidden
    /// from the top-level list (rendered only inside the sub-sheet).
    Group {
        children: &'static [SettingKey],
    },
    /// A chooser of catalog models, then an editor for the context window limit of the chosen model.
    ModelContextLimits,
}

/// One row in the registry.
/// Pure metadata: no function pointers, no closures, no heap allocations beyond the static `keywords` slice.
#[derive(Debug, Clone)]
pub struct SettingMeta {
    /// Stable id; also the `UiConfig` serde field name and TOML key for SHELL/SHARED settings.
    pub key: SettingKey,
    pub category: SettingCategory,
    pub owner: SettingOwner,
    pub label: &'static str,
    pub description: &'static str,
    /// Free-form keywords for the search filter.
    /// All lowercase, no empty strings; `keywords_lowercase_and_non_empty` enforces this.
    pub keywords: &'static [&'static str],
    pub kind: SettingKind,
}

/// A typed value carried by `Action::Set*` payloads, modal preview state, and the rollback path on persist failure.
///
/// Each variant aligns 1:1 with a `SettingKind` variant.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    Bool(bool),
    String(String),
    Enum(&'static str),
    Int(i64),
}

/// The one write of the user key on disk right now, and the newest intent waiting behind it.
/// Writing one key at a time keeps the disk in toggle order whatever the runtime does with the tasks; a failed write settles the mirror back on `persisted`.
#[derive(Debug, Clone, Copy)]
pub struct PendingWrite {
    /// What the disk held when the write was issued, then what each completed write left there.
    pub persisted: Option<bool>,
    /// The newest value toggled while the write was pending; its completion issues it unless it already matches `persisted`.
    pub queued: Option<Option<bool>>,
}

/// A registry `[features]` row as the settings modal sees it.
#[derive(Debug, Clone, Copy)]
pub struct FeatureOverrideState {
    pub feature: Feature,
    /// The pin and the config tier split around the user key (`config.user` is the saved override, `None` when no key is saved).
    pub config: FeatureConfigLayers,
    /// Environment and remote; `resolve` takes the pin and config tiers from `config`.
    pub other_tiers: FeatureSources,
    /// `None` while no write of the user key is pending.
    pub writes: Option<PendingWrite>,
}

impl FeatureOverrideState {
    /// Every tier unset: the compiled default applies.
    pub fn new(feature: Feature) -> Self {
        FeatureOverrideState {
            feature,
            config: FeatureConfigLayers::default(),
            other_tiers: FeatureSources::default(),
            writes: None,
        }
    }

    /// Seed from the layers and campaign patches the shell's `Config` is merged from, so the config tier here is the one
    /// the next agent latches. A layer that fails to load leaves the pin and the config tier unset.
    pub fn from_layers(
        feature: Feature,
        layers: Option<&EffectiveConfigLayers>,
        remote: Option<&RemoteSettings>,
    ) -> Self {
        let mut state = FeatureOverrideState {
            feature,
            config: FeatureConfigLayers::default(),
            other_tiers: FeatureSources {
                remote: feature.remote_value(remote),
                ..FeatureSources::from_process_env(feature)
            },
            writes: None,
        };
        if let Some(layers) = layers {
            state.reseed_config_layers(layers);
        }
        state
    }

    /// Re-read the pin and the config tier from `layers`, as after the campaign set changed.
    /// The user key's mirror stays only while a write is pending, since the disk is then behind it.
    pub fn reseed_config_layers(&mut self, layers: &EffectiveConfigLayers) {
        let pending_user = self.writes.is_some().then_some(self.config.user);
        self.config = self
            .feature
            .config_layers(&layers.layers, &layers.active_campaigns);
        if let Some(user) = pending_user {
            self.config.user = user;
        }
    }

    /// What the feature resolves to at the next start, given the saved override.
    pub fn resolve(&self) -> Resolved<bool> {
        self.feature.resolve(FeatureSources {
            pin: self.config.pin,
            config: self.config.merged(),
            ..self.other_tiers
        })
    }

    /// Names the tier that outranks the user key: a pin, the environment, or a config layer above the user file.
    /// A layer below it never forces the row: a saved key would decide.
    pub fn forced_by(&self) -> Option<String> {
        let source = self.resolve().source;
        match source {
            ConfigSource::Requirement | ConfigSource::Env => {
                Some(self.feature.source_label(source))
            }
            ConfigSource::Config => Some(self.config.above_user?.layer.label().to_owned()),
            ConfigSource::Remote
            | ConfigSource::Default
            | ConfigSource::Cli
            | ConfigSource::UserConfig
            | ConfigSource::ManagedConfig
            | ConfigSource::SystemManagedConfig
            | ConfigSource::EnvOverlay => None,
        }
    }
}

/// Why the coding-data-sharing choice cannot be changed for this user.
/// Computed by `AppView::coding_data_sharing_lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodingDataSharingLock {
    Zdr,
    TeamManaged,
}

/// Snapshot of pager-local state captured when the modal opens.
/// Used by `current_value_for` to render against LIVE state rather than the on-disk `UiConfig`.
/// Refreshed by `refresh_open_settings_modals` after every mutation.
#[derive(Debug, Clone)]
pub struct PagerLocalSnapshot {
    /// Whether multiline input mode is active.
    pub multiline_mode: bool,
    /// Whether YOLO mode (always-approve) is active on the active agent.
    pub yolo_mode: bool,
    /// Whether Auto (LLM classifier) mode is active on the active agent.
    /// Mutually exclusive with `yolo_mode` in practice (yolo wins); `/auto` reads it so it can toggle off when already on.
    pub auto_mode: bool,
    /// The mode a new session starts in, as a canonical of the `permission_mode` choices.
    pub default_permission_mode: &'static str,
    /// Currently-selected model's display name, or `None` if no catalog has loaded yet.
    pub current_model_name: Option<String>,
    /// `(display_name, ModelId)` pairs from the active session's catalog.
    /// Cloned into the snapshot so the modal's validator and resolver are self-contained (the modal outlives the borrow on `app.agents`).
    pub available_models: Vec<(String, acp::ModelId)>,
    /// `[cli].show_tips` mirror; `None` means no TOML override, so the default `true` applies.
    pub show_tips: Option<bool>,
    /// Process-wide vim-mode scrollback flag.
    /// Mirrors `appearance::cache::load_vim_mode()` at snapshot time.
    /// Process-wide mouse-wheel scroll speed (1-100).
    /// Mirrors `appearance::cache::load_scroll_speed()` at snapshot time.
    pub scroll_speed: u8,
    /// Mirrors `AppView::appearance.scrollback.scroll.respect_manual_folds` at snapshot time.
    pub respect_manual_folds: bool,
    /// Mirrors `AppView::auto_mode_gate` at snapshot time.
    /// When false the permission-mode picker hides the "Auto-review" choice (matches the Shift+Tab cycle, which skips it when the feature gate is off).
    pub auto_mode_gate: bool,
    /// `[toolset.ask_user_question].timeout_enabled` mirror (effective TOML merge, like `show_tips`).
    /// `None` means unset in TOML, so the default `true` applies.
    pub ask_user_question_timeout_enabled: Option<bool>,
    /// Live `voice_config.language` at snapshot time.
    /// Lets the modal show the language actually in effect when `[ui].voice_stt_language` is unset but an explicit `[voice].language` applies.
    pub voice_stt_language: String,
    /// Mirrors `AppView::subagent_model_inheritance` at snapshot time.
    pub subagent_model_inheritance: FeatureOverrideState,
    /// Mirrors `AppView::two_pass_compaction` at snapshot time.
    pub two_pass_compaction: FeatureOverrideState,
    /// Mirrors `AppView::compact_on_model_switch` at snapshot time.
    pub compact_on_model_switch: FeatureOverrideState,
    /// Mirrors `AppView::session_recap` at snapshot time.
    pub session_recap: FeatureOverrideState,
    /// The catalog window of each model, by model id.
    pub model_windows: std::collections::BTreeMap<String, u64>,
    /// The provider or endpoint host of each model, by model id.
    pub model_routes: std::collections::BTreeMap<String, String>,
    /// The id of the selected model. Several models can share its name.
    pub current_model_id: Option<String>,
    /// Mirrors the `models.definitions."<id>".context_window` limits of the user `config.json`, by model key.
    pub context_limits: std::collections::BTreeMap<String, u64>,
    /// The live keep-awake mode of the pager's sleep inhibitor.
    pub keep_awake: crate::notifications::KeepAwake,
    /// The memory options of the effective config.
    pub memory_settings: xai_grok_shell::util::config::MemorySettingsMirror,
    /// The embedding models of the configured providers, and those providers.
    pub embedding: xai_grok_shell::extensions::memory::EmbeddingCatalog,
    /// The catalog as model, provider and tier. `None` with no active session.
    pub model_tree: Option<Arc<ModelTree>>,
    /// The service tiers of the selected model. `None` when no listing names its endpoints.
    pub model_tiers: Option<ModelTiers>,
    /// The values of the generic config-file rows, read from `config.json`.
    pub config_values: std::collections::BTreeMap<SettingKey, SettingValue>,
}

/// The service tiers that the endpoints of one model offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTiers {
    pub model: String,
    pub tiers: std::collections::BTreeSet<String>,
}

impl ModelTiers {
    /// What to say of a priority choice that no endpoint of the model offers.
    pub fn missing_note(&self, canonical: &str) -> Option<String> {
        // Every endpoint takes a request that asks for no special tier.
        if matches!(canonical, "auto" | "standard") || self.tiers.contains(canonical) {
            return None;
        }
        Some(format!("Not offered for {}.", self.model))
    }
}

impl Default for PagerLocalSnapshot {
    fn default() -> Self {
        Self {
            multiline_mode: false,
            yolo_mode: false,
            auto_mode: false,
            default_permission_mode: "ask",
            current_model_name: None,
            available_models: Vec::new(),
            show_tips: None,
            // Matches the registry default and `appearance::cache::SCROLL_SPEED_DEFAULT`
            // Bare `u8::default()` would be `0` (out of range) so we override
            scroll_speed: 50,
            respect_manual_folds: crate::appearance::ScrollConfig::default().respect_manual_folds,
            auto_mode_gate: false,
            ask_user_question_timeout_enabled: None,
            voice_stt_language: xai_grok_voice::STT_LANGUAGE_DEFAULT.to_string(),
            subagent_model_inheritance: FeatureOverrideState::new(
                Feature::SubagentModelInheritance,
            ),
            two_pass_compaction: FeatureOverrideState::new(Feature::TwoPassCompaction),
            compact_on_model_switch: FeatureOverrideState::new(Feature::CompactOnModelSwitch),
            session_recap: FeatureOverrideState::new(Feature::SessionRecap),
            model_windows: std::collections::BTreeMap::new(),
            model_routes: std::collections::BTreeMap::new(),
            current_model_id: None,
            context_limits: std::collections::BTreeMap::new(),
            keep_awake: crate::notifications::KeepAwake::default(),
            memory_settings: Default::default(),
            embedding: Default::default(),
            model_tree: None,
            model_tiers: None,
            config_values: std::collections::BTreeMap::new(),
        }
    }
}

/// Canonicalize a raw voice-capture mode to a registry choice.
/// Case-insensitive and trimmed; unknown, blank, and `None` all fall back to the `hold` default.
pub fn canonical_voice_capture_mode(value: Option<&str>) -> &'static str {
    let raw = value.unwrap_or_default().trim();
    if raw.eq_ignore_ascii_case("toggle") {
        "toggle"
    } else {
        "hold"
    }
}

/// Canonicalize a raw voice STT language to a settings choice. Delegates to
/// [`xai_grok_voice::canonicalize_stt_language`] so the pager and the STT client share one catalog. The catalog is
/// the official Grok STT languages plus the client-only `auto`.
pub fn canonical_voice_stt_language(value: Option<&str>) -> &'static str {
    xai_grok_voice::canonicalize_stt_language(value)
}

/// Canonicalize a raw hunk-tracker mode to a registry choice.
/// Case-insensitive and trimmed; `disabled` aliases `off`; unknown, blank, and `None` all fall back to `off`.
pub fn canonical_hunk_tracker_mode(value: Option<&str>) -> &'static str {
    let raw = value.unwrap_or_default().trim();
    if raw.eq_ignore_ascii_case("all_dirty") {
        "all_dirty"
    } else if raw.eq_ignore_ascii_case("agent_only") {
        "agent_only"
    } else {
        "off"
    }
}

impl PagerLocalSnapshot {
    /// Iterate over just the display names, for validator paths that don't need the ids.
    pub fn available_model_names(&self) -> impl Iterator<Item = &str> {
        self.available_models.iter().map(|(name, _)| name.as_str())
    }

    /// The catalog as a tree. With no tree from a session, the listed names and routes give one.
    pub fn tree(&self) -> Arc<ModelTree> {
        if let Some(tree) = &self.model_tree {
            return tree.clone();
        }
        let available = self
            .available_models
            .iter()
            .map(|(name, id)| {
                let meta = self.model_routes.get(id.0.as_ref()).map(|route| {
                    let mut meta = serde_json::Map::new();
                    meta.insert(
                        xai_grok_sampling_types::PROVIDER_META_KEY.to_owned(),
                        route.clone().into(),
                    );
                    meta
                });
                let info = acp::ModelInfo::new(id.clone(), name.clone()).meta(meta);
                (id.clone(), info)
            })
            .collect();
        Arc::new(ModelTree::build(&available, &Default::default(), None))
    }

    /// The catalog id that a stored model setting names. A stored display name
    /// resolves to its model. Text that names no model stays as written.
    pub fn model_setting_value(&self, stored: &str) -> String {
        self.resolve_model_name(stored)
            .map(|id| id.0.to_string())
            .unwrap_or_else(|| stored.to_owned())
    }

    /// What a row shows for a stored model id.
    pub fn model_label(&self, id: &str) -> String {
        self.tree().path_label(id).unwrap_or_else(|| id.to_owned())
    }

    /// Resolve a catalog id, a pinned id or a display name, ignoring case. An id wins over a name.
    pub fn resolve_model_name(&self, query: &str) -> Option<acp::ModelId> {
        if let Some((_, id)) = self
            .available_models
            .iter()
            .find(|(_, id)| id.0.as_ref().eq_ignore_ascii_case(query))
        {
            return Some(id.clone());
        }
        if let Some(leaf) = self.tree().leaf(query) {
            return Some(acp::ModelId::new(leaf.id.clone()));
        }
        self.available_models
            .iter()
            .find(|(name, id)| {
                name.eq_ignore_ascii_case(query)
                    || (name.trim().is_empty() && id.0.as_ref().eq_ignore_ascii_case(query))
            })
            .map(|(_, id)| id.clone())
    }
}

/// Process-wide settings registry.
/// Built in `main` and stored on `AppView::settings_registry: Arc<SettingsRegistry>`.
#[derive(Debug, Clone)]
pub struct SettingsRegistry {
    entries: Vec<SettingMeta>,
}

impl SettingsRegistry {
    /// Build the default registry from `crate::settings::defs::default_settings()`.
    pub fn defaults() -> Self {
        let entries = crate::settings::defs::default_settings();
        assert_unique_keys(&entries);
        Self { entries }
    }

    /// Build a registry from a caller-supplied list of `SettingMeta`.
    /// Exists for tests; `#[doc(hidden)]` discourages production use.
    /// Panics on duplicate keys.
    #[doc(hidden)]
    pub fn from_entries(entries: Vec<SettingMeta>) -> Self {
        assert_unique_keys(&entries);
        Self { entries }
    }

    /// Build a registry whose subagent rows come from an explicit type list.
    /// Exists for tests that seed a discovered agent type; production starts
    /// from [`Self::defaults`].
    #[doc(hidden)]
    pub fn with_subagent_rows(rows: &[crate::settings::subagent_models::SubagentModelRow]) -> Self {
        Self::from_entries(crate::settings::defs::default_settings_with_subagent_rows(
            rows,
        ))
    }

    /// All registered settings, in declaration order.
    pub fn all(&self) -> &[SettingMeta] {
        &self.entries
    }

    /// Look up a setting by key.
    pub fn find(&self, key: SettingKey) -> Option<&SettingMeta> {
        self.entries.iter().find(|m| m.key == key)
    }

    /// Iterate the settings in a given category, preserving declaration order.
    pub fn by_category(&self, cat: SettingCategory) -> impl Iterator<Item = &SettingMeta> {
        self.entries.iter().filter(move |m| m.category == cat)
    }

    /// Multi-word AND match against label, description, key, and keywords.
    pub fn search(&self, query: &str) -> Vec<&SettingMeta> {
        let q = query.to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        if words.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|m| {
                let haystack = build_search_haystack(m);
                words.iter().all(|w| haystack.contains(w))
            })
            .collect()
    }
}

/// Panic if `entries` contains duplicate keys.
/// Called from both `defaults()` and `from_entries()`; downstream string-equality gates rely on each key mapping to exactly one entry.
fn assert_unique_keys(entries: &[SettingMeta]) {
    use std::collections::HashSet;
    let mut seen: HashSet<&str> = HashSet::with_capacity(entries.len());
    let mut dupes: Vec<&str> = Vec::new();
    for m in entries {
        if !seen.insert(m.key) {
            dupes.push(m.key);
        }
    }
    assert!(
        dupes.is_empty(),
        "duplicate setting keys in registry: {dupes:?} — every \
         registered key must be globally unique so string-equality \
         gates in the view layer match at most one entry",
    );
}

fn build_search_haystack(m: &SettingMeta) -> String {
    let mut s = String::new();
    s.push_str(&m.label.to_lowercase());
    s.push(' ');
    s.push_str(&m.description.to_lowercase());
    s.push(' ');
    s.push_str(m.key);
    for kw in m.keywords {
        s.push(' ');
        s.push_str(kw);
    }
    s
}

// Snapshot reads: the one place that maps a SettingKey to its live field

/// The priority `ui` names for `lane`. An unset or unknown value reads as `Auto`.
pub(crate) fn request_priority_of(ui: &UiConfig, lane: RequestLane) -> RequestPriority {
    let value = match lane {
        RequestLane::Main => &ui.request_priority,
        RequestLane::Background => &ui.background_request_priority,
    };
    value
        .as_deref()
        .and_then(RequestPriority::from_canonical)
        .unwrap_or_default()
}

/// Read the current value of `key` from `UiConfig` (SHELL/SHARED) or the pager snapshot (PAGER-owned).
/// Returns `None` for unknown keys.
/// Adding a new Bool setting requires arms here, in `action_for_bool`, a `Action::SetX` variant, a shell helper, and an e2e test row.
pub fn current_value_for(
    key: SettingKey,
    ui: &UiConfig,
    pager: &PagerLocalSnapshot,
) -> Option<SettingValue> {
    match key {
        // SHARED: UiConfig is the source of truth, the pager keeps a cache
        "compact_mode" => Some(SettingValue::Bool(ui.compact_mode)),
        "show_timestamps" => Some(SettingValue::Bool(ui.show_timestamps.unwrap_or(true))),
        "show_timeline" => Some(SettingValue::Bool(ui.show_timeline_enabled())),
        "dashboard_preview" => Some(SettingValue::Bool(ui.dashboard_preview_enabled())),
        // The cache is the send-path source of truth (same pattern as group_tool_verbs)
        "page_flip_on_send" => Some(SettingValue::Bool(
            crate::appearance::cache::load_page_flip_on_send(),
        )),
        // The cache is the drain-path source of truth (same pattern as page_flip_on_send)
        "combine_queued_prompts" => Some(SettingValue::Bool(
            crate::appearance::cache::load_combine_queued_prompts(),
        )),
        "follow_up_behavior" => Some(SettingValue::Enum(
            crate::appearance::cache::load_follow_up_behavior().as_canonical(),
        )),
        "confirm_before_rewind" => Some(SettingValue::Bool(ui.confirm_before_rewind_enabled())),
        "stop_gate_unfinished_todos" => {
            Some(SettingValue::Bool(ui.stop_gate_unfinished_todos_enabled()))
        }
        "stop_gate_ci_failing" => Some(SettingValue::Bool(ui.stop_gate_ci_failing_enabled())),
        "required_answer" => Some(SettingValue::Bool(ui.required_answer_enabled())),
        "todo_structure" => Some(SettingValue::Bool(ui.todo_structure_enabled())),
        "peer_messaging" => Some(SettingValue::Bool(ui.peer_messaging_enabled())),
        "split_and_tee_commands" => Some(SettingValue::Bool(ui.split_and_tee_commands_enabled())),
        // Resolved once per session in the shell.
        "thinking_summaries" => Some(SettingValue::Bool(ui.thinking_summaries_enabled())),
        "thinking_summary_history_window_secs" => Some(SettingValue::Int(i64::from(
            ui.thinking_summary_history_window_secs_value(),
        ))),
        "thinking_summary_history_min_count" => Some(SettingValue::Int(i64::from(
            ui.thinking_summary_history_min_count_value(),
        ))),
        // Per-tip contextual hints: `None` (inherit) reads as the default ON
        "contextual_hints.undo" => {
            Some(SettingValue::Bool(ui.contextual_hints.undo.unwrap_or(true)))
        }
        "contextual_hints.plan_mode" => Some(SettingValue::Bool(
            ui.contextual_hints.plan_mode.unwrap_or(true),
        )),
        "contextual_hints.image_input" => Some(SettingValue::Bool(
            ui.contextual_hints.image_input.unwrap_or(true),
        )),
        "contextual_hints.send_now" => Some(SettingValue::Bool(
            ui.contextual_hints.send_now.unwrap_or(true),
        )),
        "contextual_hints.small_screen" => Some(SettingValue::Bool(
            ui.contextual_hints.small_screen.unwrap_or(true),
        )),
        "contextual_hints.word_select" => Some(SettingValue::Bool(
            ui.contextual_hints.word_select.unwrap_or(true),
        )),
        "contextual_hints.export_copy" => Some(SettingValue::Bool(
            ui.contextual_hints.export_copy.unwrap_or(true),
        )),
        "contextual_hints.ssh_wrap" => Some(SettingValue::Bool(
            ui.contextual_hints.ssh_wrap.unwrap_or(true),
        )),
        "keep_text_selection" => Some(SettingValue::Enum(
            crate::appearance::cache::load_keep_text_selection().as_canonical(),
        )),
        "copy_format" => Some(SettingValue::Enum(
            crate::appearance::cache::load_copy_format().as_canonical(),
        )),
        // PAGER: read from the snapshot
        "multiline_mode" => Some(SettingValue::Bool(pager.multiline_mode)),
        "keep_awake" => Some(SettingValue::Enum(pager.keep_awake.as_canonical())),
        "scroll_speed" => Some(SettingValue::Int(pager.scroll_speed as i64)),
        // Live caches (like `group_tool_verbs`); scroll_lines shows the registry default 3 while unset (profile-default state)
        "scroll_mode" => Some(SettingValue::Enum(
            crate::appearance::cache::load_scroll_mode().as_canonical(),
        )),
        "invert_scroll" => Some(SettingValue::Bool(
            crate::appearance::cache::load_invert_scroll(),
        )),
        // Nested `[ui.display_refresh].auto_cadence_enabled`; None falls back to the compiled default
        "display_refresh_auto_cadence" => Some(SettingValue::Bool(
            ui.display_refresh
                .auto_cadence_enabled
                .unwrap_or(DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED),
        )),
        "scroll_lines" => Some(SettingValue::Int(
            crate::appearance::cache::load_scroll_lines()
                .map(i64::from)
                .unwrap_or(3),
        )),
        // Live cache (like `render_mermaid`).
        "show_thinking_blocks" => Some(SettingValue::Bool(
            crate::appearance::cache::load_show_thinking_blocks(),
        )),
        // Live cache (like `show_thinking_blocks`).
        "group_tool_verbs" => Some(SettingValue::Bool(
            crate::appearance::cache::load_group_tool_verbs(),
        )),
        // Live cache (like `group_tool_verbs`).
        "collapsed_edit_blocks" => Some(SettingValue::Bool(
            crate::appearance::cache::load_collapsed_edit_blocks(),
        )),
        // Live cache; `GROK_PROMPT_SUGGESTIONS` env overrides at the gate.
        "prompt_suggestions" => Some(SettingValue::Bool(
            crate::appearance::cache::load_prompt_suggestions(),
        )),
        "respect_manual_folds" => Some(SettingValue::Bool(pager.respect_manual_folds)),
        // SHELL: canonicalized from `[ui].hunk_tracker_mode`
        "hunk_tracker_mode" => Some(SettingValue::Enum(canonical_hunk_tracker_mode(
            ui.hunk_tracker_mode.as_deref(),
        ))),
        // SHELL: whether the Ctrl+Space or F8 chord is active; None means true
        "voice_keybind_enabled" => {
            Some(SettingValue::Bool(ui.voice_keybind_enabled.unwrap_or(true)))
        }
        // SHELL: canonicalized from `[ui].voice_capture_mode`; None falls back to "hold"
        "voice_capture_mode" => Some(SettingValue::Enum(canonical_voice_capture_mode(
            ui.voice_capture_mode.as_deref(),
        ))),
        // SHELL: canonicalized from `[ui].voice_stt_language`
        // When unset, fall back to the live `voice_config.language` (snapshot mirror)
        // That way an explicit `[voice].language` shows as the current choice instead of the registry default
        "voice_stt_language" => Some(SettingValue::Enum(canonical_voice_stt_language(Some(
            ui.voice_stt_language
                .as_deref()
                .unwrap_or(&pager.voice_stt_language),
        )))),
        // Theme: unknown disk values fall through to the canonical default
        // auto_dark_theme and auto_light_theme additionally filter out "auto" (a circular reference)
        "theme" => Some(SettingValue::Enum(
            ui.theme
                .as_deref()
                .and_then(crate::theme::canonical_name)
                .unwrap_or("groknight"),
        )),
        "auto_dark_theme" => Some(SettingValue::Enum(
            ui.auto_dark_theme
                .as_deref()
                .and_then(crate::theme::canonical_name)
                .filter(|s| *s != "auto")
                .unwrap_or("groknight"),
        )),
        "auto_light_theme" => Some(SettingValue::Enum(
            ui.auto_light_theme
                .as_deref()
                .and_then(crate::theme::canonical_name)
                .filter(|s| *s != "auto")
                .unwrap_or("grokday"),
        )),
        // render_mermaid: SHELL-owned (persisted to `[ui].render_mermaid`).
        // Read from the process-wide cache mirror, which reflects the live value the render path uses
        // The `vim_mode` snapshot field plays the same role for its setting
        "render_mermaid" => Some(SettingValue::Enum(
            crate::appearance::cache::load_render_mermaid().as_canonical(),
        )),
        "model_input_display" => Some(SettingValue::Enum(
            crate::appearance::cache::load_model_input_display().as_canonical(),
        )),
        // permission_mode: the mode a new session starts in, not the mode of the active session
        "permission_mode" => Some(SettingValue::Enum(pager.default_permission_mode)),
        // remember_tool_approvals: reflects the user-config layer the modal toggles
        // None falls back to the resolver-shared default
        "remember_tool_approvals" => Some(SettingValue::Bool(
            ui.remember_tool_approvals
                .unwrap_or(xai_grok_shell::util::config::DEFAULT_REMEMBER_TOOL_APPROVALS),
        )),
        // ask_user_question timeout: reflects the effective TOML merge
        // The toggle writes the user layer, and the env and remote settings tiers feed the final gate at agent build
        // None falls back to the resolver-shared default (ON)
        "toolset.ask_user_question.timeout_enabled" => Some(SettingValue::Bool(
            pager
                .ask_user_question_timeout_enabled
                .unwrap_or(ask_user_question::DEFAULT_ASK_USER_QUESTION_TIMEOUT_ENABLED),
        )),
        "memory.embedding.model" => Some(SettingValue::String(
            pager
                .memory_settings
                .embedding_model
                .clone()
                .unwrap_or_default(),
        )),
        // The value the shell latches at the next start, every tier included; the detail text separates the saved key from it
        "subagent_model_inheritance" => Some(SettingValue::Bool(
            pager.subagent_model_inheritance.resolve().value,
        )),
        "two_pass_compaction" => Some(SettingValue::Bool(
            pager.two_pass_compaction.resolve().value,
        )),
        "compact_on_model_switch" => Some(SettingValue::Bool(
            pager.compact_on_model_switch.resolve().value,
        )),
        "session_recap" => Some(SettingValue::Bool(pager.session_recap.resolve().value)),
        // default_selected_permission: maps `[ui].default_selected_permission` onto one of the four registry canonicals
        // `None` or an unrecognised value on disk falls back to `always_allow_all_sessions`, the effective default
        // The cursor lands on the "Always allow on all sessions" row, picked explicitly in `enqueue_permission`
        "default_selected_permission" => Some(SettingValue::Enum(
            crate::appearance::permission_cursor::DefaultSelectedPermission::from_config_value(
                ui.default_selected_permission
                    .as_deref()
                    .unwrap_or_default(),
            )
            .as_canonical(),
        )),
        // default_model: reads from the pager snapshot (not UiConfig)
        // None (no catalog yet) renders as the empty string
        "default_model" => Some(SettingValue::String(
            pager.current_model_id.clone().unwrap_or_else(|| {
                pager
                    .current_model_name
                    .as_deref()
                    .map(|name| pager.model_setting_value(name))
                    .unwrap_or_default()
            }),
        )),
        // max_thoughts_width: `u16` widened to `i64`.
        "max_thoughts_width" => Some(SettingValue::Int(ui.max_thoughts_width as i64)),
        // The output-rate floor and its grace period: `Option<u32>` resolved
        // through their defaults, then widened to `i64`.
        "min_output_tokens_per_sec" => Some(SettingValue::Int(i64::from(
            ui.min_output_tokens_per_sec_value(),
        ))),
        "output_rate_sustained_secs" => Some(SettingValue::Int(i64::from(
            ui.output_rate_sustained_secs_value(),
        ))),
        "output_rate_window_secs" => Some(SettingValue::Int(i64::from(
            ui.output_rate_window_secs_value(),
        ))),
        "output_rate_max_retries" => Some(SettingValue::Int(
            xai_grok_shell::util::config::output_rate_max_retries_to_setting(
                ui.output_rate_max_retries_value(),
            ),
        )),
        "ttft_timeout_secs" => Some(SettingValue::Int(i64::from(ui.ttft_timeout_secs_value()))),
        "request_priority" => Some(SettingValue::Enum(
            request_priority_of(ui, RequestLane::Main).as_canonical(),
        )),
        "background_request_priority" => Some(SettingValue::Enum(
            request_priority_of(ui, RequestLane::Background).as_canonical(),
        )),
        // CLI batch: snapshot mirrors; `None` means the effective default `true`
        "show_tips" => Some(SettingValue::Bool(pager.show_tips.unwrap_or(true))),
        // Harness model slots. An absent slot is "(no override)", the empty
        // canonical. A set one persists a model id, which is the canonical.
        key if xai_grok_models::slot_for_setting_key(key).is_some() => {
            let slot = xai_grok_models::slot_for_setting_key(key)?;
            Some(SettingValue::String(match ui.harness_models.get(slot.id) {
                None => String::new(),
                Some(id) => pager.model_setting_value(id),
            }))
        }
        // Model groups read the same way, from `[model_groups.<id>] model`.
        key if crate::settings::model_groups::group_for_setting_key(key).is_some() => {
            let group = crate::settings::model_groups::group_for_setting_key(key)?;
            Some(SettingValue::String(
                match ui.model_group_models.get(group.id) {
                    None => String::new(),
                    Some(id) => pager.model_setting_value(id),
                },
            ))
        }
        // A summary of the configured context window limits. Empty means none.
        crate::settings::context_limits::CONTEXT_WINDOW_LIMIT_KEY => Some(SettingValue::String(
            crate::settings::context_limits::summary(pager),
        )),
        // A subagent type's pin reads from `[subagents.models].<type>`.
        key if crate::settings::subagent_models::type_for_setting_key(key).is_some() => {
            let name = crate::settings::subagent_models::type_for_setting_key(key)?;
            Some(SettingValue::String(match ui.subagent_models.get(name) {
                None => String::new(),
                Some(id) => pager.model_setting_value(id),
            }))
        }
        // Every generic config-file row reads its own key.
        key if crate::settings::config_rows::is_generic_row(key) => {
            crate::settings::config_rows::current_value(key, ui, pager)
        }

        _ => None,
    }
}

/// Default value for `key`, derived from the registry metadata.
pub fn default_value_for(meta: &SettingMeta) -> SettingValue {
    match &meta.kind {
        SettingKind::Bool { default } => SettingValue::Bool(*default),
        SettingKind::String { default, .. } => SettingValue::String((*default).to_string()),
        SettingKind::Enum { default, .. } => SettingValue::Enum(default),
        SettingKind::Int { default, .. } => SettingValue::Int(*default),
        // `DynamicEnum` widens to `String` for runtime catalog values.
        SettingKind::DynamicEnum { default, .. } => SettingValue::String((*default).to_string()),
        // Group rows carry no scalar value; the render and reset paths special-case them first, so the returned value is never observed
        // No configured limit is the default.
        SettingKind::ModelContextLimits => SettingValue::String(String::new()),
        SettingKind::Group { .. } => SettingValue::Bool(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every SHELL/SHARED setting's default must match `UiConfig::default()`.
    /// PAGER-owned settings are covered by `defaults_match_pager_state`.
    #[test]
    fn defaults_match_ui_config_default() {
        let reg = SettingsRegistry::defaults();
        let ui = UiConfig::default();
        for meta in reg.all() {
            if meta.owner == SettingOwner::Pager {
                continue;
            }
            // Group rows have no scalar default to compare.
            if matches!(meta.kind, SettingKind::Group { .. }) {
                continue;
            }
            match (meta.key, &meta.kind) {
                ("compact_mode", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default, ui.compact_mode,
                        "compact_mode default drifts from UiConfig::default()"
                    );
                }
                // Per-tip contextual hints: `None` (inherit) reads as the default ON
                ("contextual_hints.undo", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.undo.unwrap_or(true),
                        "contextual_hints.undo default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.plan_mode", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.plan_mode.unwrap_or(true),
                        "contextual_hints.plan_mode default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.image_input", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.image_input.unwrap_or(true),
                        "contextual_hints.image_input default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.send_now", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.send_now.unwrap_or(true),
                        "contextual_hints.send_now default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.small_screen", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.small_screen.unwrap_or(true),
                        "contextual_hints.small_screen default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.word_select", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.word_select.unwrap_or(true),
                        "contextual_hints.word_select default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.export_copy", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.export_copy.unwrap_or(true),
                        "contextual_hints.export_copy default drifts from UiConfig::default()"
                    );
                }
                ("contextual_hints.ssh_wrap", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.contextual_hints.ssh_wrap.unwrap_or(true),
                        "contextual_hints.ssh_wrap default drifts from UiConfig::default()"
                    );
                }
                ("show_timestamps", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.show_timestamps.unwrap_or(true),
                        "show_timestamps default drifts from UiConfig::default()"
                    );
                }
                ("show_timeline", SettingKind::Bool { default }) => {
                    // Single-sourced via UiConfig::show_timeline_enabled(); this guards that defs.rs wired the resolver, not a stray literal
                    assert_eq!(
                        *default,
                        ui.show_timeline_enabled(),
                        "show_timeline default drifts from UiConfig::default()"
                    );
                }
                ("dashboard_preview", SettingKind::Bool { default }) => {
                    assert_eq!(ui.dashboard_preview_enabled(), *default);
                }
                ("page_flip_on_send", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.page_flip_on_send_enabled(),
                        "page_flip_on_send default drifts from UiConfig::default()"
                    );
                }
                ("confirm_before_rewind", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.confirm_before_rewind_enabled(),
                        "confirm_before_rewind default drifts from UiConfig::default()"
                    );
                }
                ("stop_gate_unfinished_todos", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.stop_gate_unfinished_todos_enabled(),
                        "stop_gate_unfinished_todos default drifts from UiConfig::default()"
                    );
                }
                ("required_answer", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.required_answer_enabled(),
                        "required_answer default drifts from UiConfig::default()"
                    );
                }
                ("todo_structure", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.todo_structure_enabled(),
                        "todo_structure default drifts from UiConfig::default()"
                    );
                }
                ("peer_messaging", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.peer_messaging_enabled(),
                        "peer_messaging default drifts from UiConfig::default()"
                    );
                }
                ("stop_gate_ci_failing", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.stop_gate_ci_failing_enabled(),
                        "stop_gate_ci_failing default drifts from UiConfig::default()"
                    );
                }
                ("split_and_tee_commands", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.split_and_tee_commands_enabled(),
                        "split_and_tee_commands default drifts from UiConfig::default()"
                    );
                }
                ("combine_queued_prompts", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.combine_queued_prompts.unwrap_or(false),
                        "combine_queued_prompts default drifts from UiConfig::default()"
                    );
                }
                ("follow_up_behavior", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        *default,
                        ui.follow_up_behavior(),
                        "follow_up_behavior default drifts from UiConfig::default()"
                    );
                }
                (
                    "request_priority" | "background_request_priority",
                    SettingKind::Enum {
                        default, choices, ..
                    },
                ) => {
                    assert_eq!(*default, RequestPriority::default().as_canonical());
                    let listed: Vec<_> = choices.iter().map(|c| c.canonical).collect();
                    assert_eq!(
                        listed,
                        RequestPriority::ALL.map(RequestPriority::as_canonical)
                    );
                }
                ("theme", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.theme, None,
                        "test assumes UiConfig::default().theme is None",
                    );
                    let expected = ui
                        .theme
                        .as_deref()
                        .and_then(crate::theme::canonical_name)
                        .unwrap_or("groknight");
                    assert_eq!(
                        *default, expected,
                        "theme default drifts from UiConfig::default()",
                    );
                }
                ("auto_dark_theme", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.auto_dark_theme, None,
                        "test assumes UiConfig::default().auto_dark_theme is None",
                    );
                    let expected = ui
                        .auto_dark_theme
                        .as_deref()
                        .and_then(crate::theme::canonical_name)
                        .filter(|s| *s != "auto")
                        .unwrap_or("groknight");
                    assert_eq!(
                        *default, expected,
                        "auto_dark_theme default drifts from UiConfig::default()",
                    );
                }
                ("auto_light_theme", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.auto_light_theme, None,
                        "test assumes UiConfig::default().auto_light_theme is None",
                    );
                    let expected = ui
                        .auto_light_theme
                        .as_deref()
                        .and_then(crate::theme::canonical_name)
                        .filter(|s| *s != "auto")
                        .unwrap_or("grokday");
                    assert_eq!(
                        *default, expected,
                        "auto_light_theme default drifts from UiConfig::default()",
                    );
                }
                // permission_mode: None on disk falls back to "ask"
                ("permission_mode", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.permission_mode, None,
                        "test assumes UiConfig::default().permission_mode is None",
                    );
                    let expected = "ask";
                    assert_eq!(
                        *default, expected,
                        "permission_mode default drifts from UiConfig::default()'s \
                         None → 'ask' fallback (load_permission_mode contract)",
                    );
                }
                // default_model: no UiConfig mirror, resolved dynamically.
                // The registry default is the empty string ("no opinion")
                ("default_model", SettingKind::DynamicEnum { default, .. }) => {
                    assert_eq!(
                        *default, "",
                        "default_model registry default must be empty string — \
                         the live default is resolved dynamically from \
                         cfg.models.default at session start",
                    );
                }
                // max_thoughts_width: `u16` widened to `i64`.
                ("max_thoughts_width", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default, ui.max_thoughts_width as i64,
                        "max_thoughts_width default drifts from UiConfig::default()",
                    );
                }
                ("min_output_tokens_per_sec", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.min_output_tokens_per_sec_value()),
                        "min_output_tokens_per_sec default drifts from UiConfig::default()",
                    );
                }
                ("output_rate_sustained_secs", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.output_rate_sustained_secs_value()),
                        "output_rate_sustained_secs default drifts from UiConfig::default()",
                    );
                }
                ("output_rate_window_secs", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.output_rate_window_secs_value()),
                        "output_rate_window_secs default drifts from UiConfig::default()",
                    );
                }
                ("output_rate_max_retries", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.output_rate_max_retries_value()),
                        "output_rate_max_retries default drifts from UiConfig::default()",
                    );
                }
                ("ttft_timeout_secs", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.ttft_timeout_secs_value()),
                        "ttft_timeout_secs default drifts from UiConfig::default()",
                    );
                }
                // CLI batch: fields live on CliConfig, not UiConfig.
                // The defaults are pinned literally
                ("show_tips", SettingKind::Bool { default }) => {
                    assert!(*default, "show_tips registry default must be true");
                }
                // remember_tool_approvals: anchored on the resolver-shared const so the modal cannot drift from the gate
                ("remember_tool_approvals", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        xai_grok_shell::util::config::DEFAULT_REMEMBER_TOOL_APPROVALS,
                        "remember_tool_approvals default drifts from the shared \
                         resolver const in xai-grok-shell"
                    );
                }
                // subagent_model_inheritance: no UiConfig mirror (a `[features]` row); anchored on the FEATURES row
                ("subagent_model_inheritance", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        Feature::SubagentModelInheritance.default_enabled(),
                        "subagent_model_inheritance default drifts from the FEATURES row"
                    );
                }
                // two_pass_compaction: no UiConfig mirror (a `[features]` row); anchored on the FEATURES row
                ("two_pass_compaction", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        Feature::TwoPassCompaction.default_enabled(),
                        "two_pass_compaction default drifts from the FEATURES row"
                    );
                }
                // compact_on_model_switch: no UiConfig mirror (a `[features]` row); anchored on the FEATURES row
                ("compact_on_model_switch", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        Feature::CompactOnModelSwitch.default_enabled(),
                        "compact_on_model_switch default drifts from the FEATURES row"
                    );
                }
                // session_recap: no UiConfig mirror (a `[features]` row); anchored on the FEATURES row
                ("session_recap", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        Feature::SessionRecap.default_enabled(),
                        "session_recap default drifts from the FEATURES row"
                    );
                }
                // ask_user_question timeout: no UiConfig mirror (lives under `[toolset]`); the default is anchored on the resolver-shared const
                ("toolset.ask_user_question.timeout_enabled", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ask_user_question::DEFAULT_ASK_USER_QUESTION_TIMEOUT_ENABLED,
                        "toolset.ask_user_question.timeout_enabled default drifts from the \
                         shared resolver const in xai-grok-tools"
                    );
                }
                // show_thinking_blocks: Option<bool>; None reads as true (client default)
                ("show_thinking_blocks", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.show_thinking_blocks.unwrap_or(true),
                        "show_thinking_blocks default drifts from UiConfig::default()"
                    );
                }
                // thinking_summaries: Option<bool>; None = on (the resolver const is the only home for that default).
                ("thinking_summaries", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.thinking_summaries_enabled(),
                        "thinking_summaries default drifts from UiConfig::default()"
                    );
                    assert!(*default, "thinking_summaries must default ON");
                }
                ("thinking_summary_history_window_secs", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.thinking_summary_history_window_secs_value()),
                        "thinking_summary_history_window_secs default drifts from UiConfig::default()",
                    );
                }
                ("thinking_summary_history_min_count", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        i64::from(ui.thinking_summary_history_min_count_value()),
                        "thinking_summary_history_min_count default drifts from UiConfig::default()",
                    );
                }
                // group_tool_verbs: Option<bool>; None reads as true (client default)
                ("group_tool_verbs", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.group_tool_verbs.unwrap_or(true),
                        "group_tool_verbs default drifts from UiConfig::default()"
                    );
                }
                // collapsed_edit_blocks: Option<bool>; None reads as false
                // The rollout flag ships OFF; the cache const is pinned in cache.rs
                ("collapsed_edit_blocks", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.collapsed_edit_blocks.unwrap_or(false),
                        "collapsed_edit_blocks default drifts from UiConfig::default()"
                    );
                    assert!(!*default, "collapsed_edit_blocks must default OFF");
                }
                // prompt_suggestions: Option<bool>; None reads as true (client default)
                ("prompt_suggestions", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.prompt_suggestions.unwrap_or(true),
                        "prompt_suggestions default drifts from UiConfig::default()"
                    );
                }
                ("keep_text_selection", SettingKind::Enum { default, .. }) => {
                    // The compile-time default is flash
                    // The `word_select` default is a remote rollout flag applied at startup, not part of this static registry default
                    let expected = if ui.keep_text_selection_enabled() {
                        "hold"
                    } else {
                        "flash"
                    };
                    assert_eq!(*default, expected);
                }
                // copy_format: Option<String>; None reads as "markdown"
                ("copy_format", SettingKind::Enum { default, .. }) => {
                    let expected = ui
                        .copy_format
                        .as_deref()
                        .and_then(crate::appearance::CopyFormat::from_canonical)
                        .unwrap_or_default()
                        .as_canonical();
                    assert_eq!(
                        *default, expected,
                        "copy_format default drifts from UiConfig::default()",
                    );
                }
                // voice_keybind_enabled: Option<bool>; None reads as true
                ("voice_keybind_enabled", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.voice_keybind_enabled.unwrap_or(true),
                        "voice_keybind_enabled default drifts from UiConfig::default()",
                    );
                }
                // voice_capture_mode: Option<String>; None reads as "hold"
                ("voice_capture_mode", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.voice_capture_mode, None,
                        "test assumes UiConfig::default().voice_capture_mode is None",
                    );
                    assert_eq!(
                        *default,
                        canonical_voice_capture_mode(ui.voice_capture_mode.as_deref()),
                        "voice_capture_mode default drifts from UiConfig::default()",
                    );
                }
                // voice_stt_language: Option<String>; None reads as "en"
                ("voice_stt_language", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.voice_stt_language, None,
                        "test assumes UiConfig::default().voice_stt_language is None",
                    );
                    assert_eq!(
                        *default,
                        canonical_voice_stt_language(ui.voice_stt_language.as_deref()),
                        "voice_stt_language default drifts from UiConfig::default()",
                    );
                }
                // hunk_tracker_mode: Option<String>; None reads as "off"
                ("hunk_tracker_mode", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.hunk_tracker_mode, None,
                        "test assumes UiConfig::default().hunk_tracker_mode is None",
                    );
                    assert_eq!(
                        *default,
                        canonical_hunk_tracker_mode(ui.hunk_tracker_mode.as_deref()),
                        "hunk_tracker_mode default drifts from UiConfig::default()",
                    );
                }
                // render_mermaid: Option<String>; None reads as "auto"
                ("render_mermaid", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.render_mermaid, None,
                        "test assumes UiConfig::default().render_mermaid is None",
                    );
                    let expected = ui
                        .render_mermaid
                        .as_deref()
                        .and_then(crate::appearance::RenderMermaid::from_canonical)
                        .map(|k| k.as_canonical())
                        .unwrap_or("auto");
                    assert_eq!(
                        *default, expected,
                        "render_mermaid default drifts from UiConfig::default()",
                    );
                }
                // model_input_display: Option<String>; None reads as "collapsed"
                ("model_input_display", SettingKind::Enum { default, .. }) => {
                    let expected = ui
                        .model_input_display
                        .as_deref()
                        .and_then(crate::appearance::ModelInputDisplay::from_canonical)
                        .unwrap_or_default()
                        .as_canonical();
                    assert_eq!(
                        *default, expected,
                        "model_input_display default drifts from UiConfig::default()",
                    );
                }
                // scroll_speed: Option<u8>; None reads as 50
                ("scroll_speed", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        ui.scroll_speed.unwrap_or(50) as i64,
                        "scroll_speed default drifts from UiConfig::default()"
                    );
                }
                // scroll_mode: Option<String>; None reads as "auto"
                ("scroll_mode", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.scroll_mode, None,
                        "test assumes UiConfig::default().scroll_mode is None",
                    );
                    assert_eq!(
                        *default,
                        crate::appearance::ScrollMode::default().as_canonical(),
                        "scroll_mode default drifts from UiConfig::default()",
                    );
                }
                // invert_scroll: Option<bool>; None reads as false
                ("invert_scroll", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.invert_scroll.unwrap_or(false),
                        "invert_scroll default drifts from UiConfig::default()"
                    );
                }
                // display_refresh.auto_cadence_enabled: Option<bool>; None reads as DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED
                ("display_refresh_auto_cadence", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default,
                        ui.display_refresh
                            .auto_cadence_enabled
                            .unwrap_or(DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED),
                        "display_refresh_auto_cadence default drifts from resolve default"
                    );
                }
                // scroll_lines: Option<u8>; None reads as the registry default 3 (the display value while the per-terminal profile is in charge)
                ("scroll_lines", SettingKind::Int { default, .. }) => {
                    assert_eq!(
                        *default,
                        ui.scroll_lines.map(i64::from).unwrap_or(3),
                        "scroll_lines default drifts from UiConfig::default()"
                    );
                }
                // default_selected_permission: Option<String>; None reads as "always_allow_all_sessions", the effective default
                // The first prompt's cursor lands on the "Always allow on all sessions" row, picked explicitly in `enqueue_permission`
                ("default_selected_permission", SettingKind::Enum { default, .. }) => {
                    assert_eq!(
                        ui.default_selected_permission, None,
                        "test assumes UiConfig::default().default_selected_permission is None",
                    );
                    assert_eq!(
                        *default,
                        crate::appearance::permission_cursor::DefaultSelectedPermission::AlwaysAllowAllSessions
                            .as_canonical(),
                        "default_selected_permission registry default must be \
                         `always_allow_all_sessions` — the on-disk source of truth is \
                         `UiConfig::default_selected_permission: Option<String>` (defaults to \
                         None, mapped to the `always_allow_all_sessions` canonical)",
                    );
                }
                // A harness model slot has no UiConfig field of its own: it lives in `[models]` and reaches the modal through the `harness_models` projection.
                (key, SettingKind::DynamicEnum { default, .. })
                    if xai_grok_models::slot_for_setting_key(key).is_some() =>
                {
                    assert!(
                        default.is_empty(),
                        "`{key}` default must be the empty inherit sentinel"
                    );
                    assert!(
                        ui.harness_models.is_empty(),
                        "UiConfig::default() must pin no harness model slot"
                    );
                }
                // A model group lives in `[model_groups]` and reaches the modal through `model_group_models`.
                (key, SettingKind::DynamicEnum { default, .. })
                    if crate::settings::model_groups::group_for_setting_key(key).is_some() =>
                {
                    assert!(
                        default.is_empty(),
                        "`{key}` default must be the empty inherit sentinel"
                    );
                    assert!(
                        ui.model_group_models.is_empty(),
                        "UiConfig::default() must pin no model group"
                    );
                }
                // A subagent type's pin lives in `[subagents.models]` and reaches the modal through `subagent_models`.
                (key, SettingKind::DynamicEnum { default, .. })
                    if crate::settings::subagent_models::row_for_setting_key(key).is_some() =>
                {
                    assert!(
                        default.is_empty(),
                        "`{key}` default must be the empty inherit sentinel"
                    );
                    assert!(
                        ui.subagent_models.is_empty(),
                        "UiConfig::default() must pin no subagent model"
                    );
                }
                // The limits live in `[model."<id>"]`, outside `UiConfig`. None is the default.
                (
                    crate::settings::context_limits::CONTEXT_WINDOW_LIMIT_KEY,
                    SettingKind::ModelContextLimits,
                ) => {
                    assert!(PagerLocalSnapshot::default().context_limits.is_empty());
                }
                // The memory options live outside `UiConfig`: an absent key reads as the row default.
                (key, _)
                    if key.starts_with("memory.")
                        && !crate::settings::config_rows::is_generic_row(key) =>
                {
                    let value = current_value_for(key, &ui, &PagerLocalSnapshot::default());
                    assert_eq!(
                        value,
                        Some(default_value_for(meta)),
                        "`{key}` default drifts from the value an empty config reads as"
                    );
                }
                // A generic config-file row: the registry default is the table default, and an
                // empty config reads that same value.
                (key, _) if crate::settings::config_rows::is_generic_row(key) => {
                    let def = crate::settings::config_rows::row_def(key).expect("guard matched");
                    let expected = crate::settings::config_rows::default_value(def);
                    assert_eq!(
                        default_value_for(meta),
                        expected,
                        "`{key}` default drifts from its config-row default"
                    );
                    assert_eq!(
                        current_value_for(key, &ui, &PagerLocalSnapshot::default()),
                        Some(expected),
                        "`{key}` reads another value than its default from an empty config"
                    );
                }
                _ => panic!(
                    "settings::defs::default_settings() contains entry `{}` with no \
                     matching arm in defaults_match_ui_config_default. Add an arm.",
                    meta.key
                ),
            }
        }
    }

    /// Every PAGER-owned setting's default must match `PagerLocalSnapshot::default()`.
    /// Three-way alignment (registry, snapshot, `AgentView::new`) is enforced across multiple tests.
    #[test]
    fn defaults_match_pager_state() {
        let reg = SettingsRegistry::defaults();
        let pager = PagerLocalSnapshot::default();
        for meta in reg.all() {
            if meta.owner != SettingOwner::Pager {
                continue;
            }
            match (meta.key, &meta.kind) {
                ("multiline_mode", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default, pager.multiline_mode,
                        "multiline_mode default drifts from PagerLocalSnapshot::default()"
                    );
                }
                ("keep_awake", SettingKind::Enum { default, .. }) => {
                    assert_eq!(*default, pager.keep_awake.as_canonical());
                    assert_eq!(
                        pager.keep_awake,
                        crate::notifications::NotificationConfig::default().keep_awake,
                        "keep_awake default drifts from NotificationConfig::default()"
                    );
                }
                ("respect_manual_folds", SettingKind::Bool { default }) => {
                    assert_eq!(
                        *default, pager.respect_manual_folds,
                        "respect_manual_folds default drifts from PagerLocalSnapshot::default()"
                    );
                    assert_eq!(
                        *default,
                        crate::appearance::ScrollConfig::default().respect_manual_folds,
                        "respect_manual_folds default drifts from ScrollConfig::default() — \
                         the appearance config is the source of truth"
                    );
                }
                _ => panic!(
                    "settings::defs::default_settings() contains PAGER entry `{}` with no \
                     matching arm in defaults_match_pager_state. Add an arm.",
                    meta.key
                ),
            }
        }
    }

    /// Every registered setting must resolve to `Some(_)` with a
    /// variant matching its `SettingKind`. Catches registry/dispatch skew.
    #[test]
    fn every_setting_has_dispatch_arm() {
        let reg = SettingsRegistry::defaults();
        let ui = UiConfig::default();
        let pager = PagerLocalSnapshot::default();
        for meta in reg.all() {
            // Group rows carry no scalar value; they are not read via this path.
            if matches!(meta.kind, SettingKind::Group { .. }) {
                continue;
            }
            let value = current_value_for(meta.key, &ui, &pager).unwrap_or_else(|| {
                panic!(
                    "current_value_for(`{}`) returned None. Add a match arm.",
                    meta.key
                )
            });
            let kind_matches = matches!(
                (&meta.kind, &value),
                (SettingKind::Bool { .. }, SettingValue::Bool(_))
                    | (SettingKind::String { .. }, SettingValue::String(_))
                    | (SettingKind::Enum { .. }, SettingValue::Enum(_))
                    | (SettingKind::Int { .. }, SettingValue::Int(_))
                    // `DynamicEnum` uses `SettingValue::String`.
                    | (SettingKind::DynamicEnum { .. }, SettingValue::String(_))
                    | (SettingKind::ModelContextLimits, SettingValue::String(_))
            );
            assert!(
                kind_matches,
                "current_value_for(`{}`) returned {value:?} which doesn't match the \
                 registered SettingKind. Wrong variant in the match arm.",
                meta.key
            );
        }
    }

    #[test]
    fn memory_setting_rows_read_the_mirror_and_default_when_unset() {
        let ui = UiConfig::default();
        let empty = PagerLocalSnapshot::default();
        let read = |key, pager: &PagerLocalSnapshot| current_value_for(key, &ui, pager);
        assert_eq!(
            read("memory.v2.recall_enabled", &empty),
            None,
            "memory has no switch row"
        );
        assert_eq!(
            read("memory.embedding.model", &empty),
            Some(SettingValue::String(String::new()))
        );
        for key in ["memory.embedding.base_url", "memory.embedding.api_key_env"] {
            assert_eq!(read(key, &empty), None, "`{key}` must have no row");
        }
        assert_eq!(
            read("memory.embedding.dimensions", &empty),
            None,
            "memory.embedding.dimensions has no row"
        );

        let pager = PagerLocalSnapshot {
            memory_settings: xai_grok_shell::util::config::MemorySettingsMirror {
                embedding_model: Some("ollama/nomic-embed-text".into()),
                embedding_base_url: None,
            },
            ..PagerLocalSnapshot::default()
        };
        assert_eq!(
            read("memory.embedding.model", &pager),
            Some(SettingValue::String("ollama/nomic-embed-text".into()))
        );

        let reg = SettingsRegistry::defaults();
        let group = reg.find("memory").expect("the Memory group row");
        let SettingKind::Group { children } = &group.kind else {
            panic!("memory must be a Group");
        };
        assert_eq!(*children, crate::settings::defs::MEMORY_CHILDREN);
        assert_eq!(*children, ["memory.embedding.model"]);
        for &key in *children {
            let meta = reg.find(key).expect("every Memory child is registered");
            assert_eq!(meta.owner, SettingOwner::Shell);
        }
        assert!(
            reg.find("memory.v2.recall_enabled").is_none(),
            "memory has no switch row"
        );
        assert!(matches!(
            reg.find("memory.embedding.model").map(|meta| &meta.kind),
            Some(SettingKind::DynamicEnum {
                source: DynamicEnumSource::EmbeddingModels,
                ..
            })
        ));
    }

    fn embedding_choice(
        provider: &str,
        model: &str,
        local: bool,
    ) -> xai_grok_shell::extensions::memory::EmbeddingModelChoice {
        xai_grok_shell::extensions::memory::EmbeddingModelChoice {
            id: format!("{provider}/{model}"),
            model: model.into(),
            provider: provider.into(),
            endpoint: format!("{provider}.test"),
            local,
        }
    }

    fn embedding_provider(
        id: &str,
        local: bool,
    ) -> xai_grok_shell::extensions::memory::EmbeddingProviderChoice {
        xai_grok_shell::extensions::memory::EmbeddingProviderChoice {
            id: id.into(),
            endpoint: format!("{id}.test"),
            local,
        }
    }

    fn embedding_catalog(
        models: Vec<xai_grok_shell::extensions::memory::EmbeddingModelChoice>,
    ) -> xai_grok_shell::extensions::memory::EmbeddingCatalog {
        xai_grok_shell::extensions::memory::EmbeddingCatalog {
            models,
            providers: vec![
                embedding_provider("ollama", true),
                embedding_provider("gateway", false),
            ],
        }
    }

    /// A typed name that no listing carries gets one row for each provider. A model the
    /// listing leaves out can still be used on an endpoint that is already configured.
    #[test]
    fn a_typed_embedding_model_can_go_to_each_configured_provider() {
        let snapshot = PagerLocalSnapshot {
            embedding: embedding_catalog(vec![embedding_choice("ollama", "bge-m3", true)]),
            ..PagerLocalSnapshot::default()
        };
        let rows = |query: &str| -> Vec<(String, String)> {
            typed_embedding_model_choices(query, &snapshot)
                .into_iter()
                .map(|choice| (choice.canonical, choice.description))
                .collect()
        };
        assert_eq!(
            rows(" voyage-3 "),
            vec![
                (
                    "ollama/voyage-3".to_owned(),
                    "ollama \u{00B7} ollama.test \u{00B7} local \u{00B7} not in its listing"
                        .to_owned()
                ),
                (
                    "gateway/voyage-3".to_owned(),
                    "gateway \u{00B7} gateway.test \u{00B7} not in its listing".to_owned()
                ),
            ]
        );
        // The listed model keeps its own row. The other provider still gets one.
        assert_eq!(
            rows("bge-m3")
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec!["gateway/bge-m3"]
        );
        assert!(rows("").is_empty());
        assert!(rows("two words").is_empty(), "a space is a search");
    }

    /// The picker lists every embedding model the providers serve, after the automatic choice.
    #[test]
    fn the_embedding_picker_lists_the_models_of_the_configured_providers() {
        let snapshot = PagerLocalSnapshot {
            embedding: embedding_catalog(vec![
                embedding_choice("ollama", "nomic-embed-text", true),
                embedding_choice("gateway", "text-embedding-3-small", false),
            ]),
            ..PagerLocalSnapshot::default()
        };
        let choices = dynamic_enum_choices(DynamicEnumSource::EmbeddingModels, &snapshot);
        let rows: Vec<(&str, &str, &str)> = choices
            .iter()
            .map(|c| {
                (
                    c.canonical.as_str(),
                    c.display.as_str(),
                    c.description.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "",
                    "Automatic",
                    "Uses nomic-embed-text from ollama (ollama.test)."
                ),
                (
                    "ollama/nomic-embed-text",
                    "nomic-embed-text",
                    "ollama \u{00B7} ollama.test \u{00B7} local"
                ),
                (
                    "gateway/text-embedding-3-small",
                    "text-embedding-3-small",
                    "gateway \u{00B7} gateway.test"
                ),
            ]
        );
        assert_eq!(
            embedding_model_value_text("", &snapshot),
            "automatic \u{00B7} nomic-embed-text"
        );
        assert_eq!(
            embedding_model_value_text("gateway/text-embedding-3-small", &snapshot),
            "gateway/text-embedding-3-small"
        );
    }

    /// With no listed model the automatic choice says that recall matches on words.
    /// A model that only the config file names keeps a row, so the picker opens on it.
    #[test]
    fn the_embedding_picker_keeps_a_model_that_only_the_config_names() {
        let empty = PagerLocalSnapshot::default();
        let choices = dynamic_enum_choices(DynamicEnumSource::EmbeddingModels, &empty);
        assert_eq!(choices.len(), 1);
        assert!(
            choices[0].description.contains("words alone"),
            "{}",
            choices[0].description
        );
        assert_eq!(
            embedding_model_value_text("", &empty),
            "automatic \u{00B7} words only"
        );

        let by_hand = PagerLocalSnapshot {
            embedding: embedding_catalog(vec![embedding_choice(
                "ollama",
                "nomic-embed-text",
                true,
            )]),
            memory_settings: xai_grok_shell::util::config::MemorySettingsMirror {
                embedding_model: Some("bge-m3".into()),
                embedding_base_url: Some("http://embed.test/v1".into()),
            },
            ..PagerLocalSnapshot::default()
        };
        let choices = dynamic_enum_choices(DynamicEnumSource::EmbeddingModels, &by_hand);
        let last = choices.last().expect("the config row");
        assert_eq!(last.canonical, "bge-m3");
        assert_eq!(
            last.description,
            "from config.json \u{00B7} http://embed.test/v1"
        );
        assert_eq!(choices.len(), 3);
    }

    /// Unregistered keys return `None`.
    #[test]
    fn unmapped_key_returns_none() {
        let ui = UiConfig::default();
        let pager = PagerLocalSnapshot::default();
        assert!(current_value_for("never-registered-key-xyzzy", &ui, &pager).is_none());
    }

    #[test]
    fn canonical_voice_capture_mode_maps_unknowns_to_hold() {
        assert_eq!(canonical_voice_capture_mode(Some("toggle")), "toggle");
        assert_eq!(canonical_voice_capture_mode(Some("hold")), "hold");
        // Case-insensitive and whitespace-tolerant
        assert_eq!(canonical_voice_capture_mode(Some("  TOGGLE ")), "toggle");
        // Unknown, blank, and None all fall back to the default `hold`
        assert_eq!(canonical_voice_capture_mode(Some("hold_send")), "hold");
        assert_eq!(canonical_voice_capture_mode(Some("")), "hold");
        assert_eq!(canonical_voice_capture_mode(None), "hold");
    }

    /// With the UI key unset, `current_value_for` shows the live language.
    /// That is the snapshot mirror of `voice_config.language`, e.g. an explicit `[voice].language`.
    /// A set UI key wins.
    #[test]
    fn voice_stt_language_current_value_falls_back_to_live_config() {
        let pager = PagerLocalSnapshot {
            voice_stt_language: "es".into(),
            ..Default::default()
        };
        let ui = UiConfig::default();
        assert_eq!(
            current_value_for("voice_stt_language", &ui, &pager),
            Some(SettingValue::Enum("es")),
        );
        let ui_set = UiConfig {
            voice_stt_language: Some("ja".into()),
            ..Default::default()
        };
        assert_eq!(
            current_value_for("voice_stt_language", &ui_set, &pager),
            Some(SettingValue::Enum("ja")),
        );
    }

    /// Spot-check the delegation to `xai_grok_voice::canonicalize_stt_language`.
    /// Exhaustive alias and locale coverage lives in the voice crate's tests.
    #[test]
    fn canonical_voice_stt_language_delegates_to_voice_crate() {
        assert_eq!(canonical_voice_stt_language(Some("auto")), "auto");
        assert_eq!(canonical_voice_stt_language(Some("tl")), "fil");
        assert_eq!(canonical_voice_stt_language(None), "en");
    }

    /// Settings enum choices (minus the client-only `auto`) must equal the voice crate's official STT catalog.
    /// This prevents offering unsupported codes or omitting newly documented languages.
    #[test]
    fn voice_stt_language_settings_match_voice_crate_catalog() {
        use std::collections::HashSet;

        let reg = SettingsRegistry::defaults();
        let meta = reg
            .find("voice_stt_language")
            .expect("voice_stt_language must be registered");
        let SettingKind::Enum {
            choices, default, ..
        } = &meta.kind
        else {
            panic!("voice_stt_language must be Enum");
        };
        assert_eq!(*default, "en");

        let mut setting_codes: HashSet<&str> = HashSet::new();
        let mut saw_auto = false;
        for c in choices.iter() {
            if c.canonical == "auto" {
                saw_auto = true;
                assert_eq!(c.display, "System");
                continue;
            }
            assert!(
                setting_codes.insert(c.canonical),
                "duplicate settings language code {}",
                c.canonical
            );
            let lang = xai_grok_voice::stt_language_by_code(c.canonical)
                .unwrap_or_else(|| panic!("settings offers unsupported STT code {}", c.canonical));
            assert_eq!(
                c.display, lang.name,
                "display name for {} must match voice crate",
                c.canonical
            );
        }
        assert!(saw_auto, "settings must offer System (auto)");

        let crate_codes: HashSet<&str> = xai_grok_voice::STT_LANGUAGES
            .iter()
            .map(|l| l.code)
            .collect();
        assert_eq!(
            setting_codes, crate_codes,
            "settings concrete languages must match xai_grok_voice::STT_LANGUAGES exactly"
        );
    }

    #[test]
    fn canonical_hunk_tracker_mode_maps_aliases_and_unknowns() {
        assert_eq!(
            canonical_hunk_tracker_mode(Some("agent_only")),
            "agent_only"
        );
        assert_eq!(canonical_hunk_tracker_mode(Some("all_dirty")), "all_dirty");
        assert_eq!(canonical_hunk_tracker_mode(Some("off")), "off");
        // `disabled` is an accepted alias for `off`.
        assert_eq!(canonical_hunk_tracker_mode(Some("disabled")), "off");
        // Case-insensitive and whitespace-tolerant
        assert_eq!(canonical_hunk_tracker_mode(Some("  OFF  ")), "off");
        assert_eq!(canonical_hunk_tracker_mode(Some("Disabled")), "off");
        assert_eq!(canonical_hunk_tracker_mode(Some("All_Dirty")), "all_dirty");
        assert_eq!(
            canonical_hunk_tracker_mode(Some("  Agent_Only  ")),
            "agent_only"
        );
        // Unknown, blank, and absent all fall back to the `off` default
        assert_eq!(canonical_hunk_tracker_mode(Some("bogus")), "off");
        assert_eq!(canonical_hunk_tracker_mode(Some("")), "off");
        assert_eq!(canonical_hunk_tracker_mode(None), "off");
    }

    /// Corrupted `auto_dark_theme = "auto"` (a circular reference) falls back to the canonical default.
    #[test]
    fn current_value_for_auto_dark_theme_filters_auto_value() {
        let ui = UiConfig {
            auto_dark_theme: Some("auto".into()),
            ..UiConfig::default()
        };
        let pager = PagerLocalSnapshot::default();
        let value = current_value_for("auto_dark_theme", &ui, &pager).expect("must resolve");
        assert_eq!(
            value,
            SettingValue::Enum("groknight"),
            "corrupted `auto_dark_theme = \"auto\"` must fall back to canonical default",
        );
    }

    #[test]
    fn current_value_for_auto_light_theme_filters_auto_value() {
        let ui = UiConfig {
            auto_light_theme: Some("auto".into()),
            ..UiConfig::default()
        };
        let pager = PagerLocalSnapshot::default();
        let value = current_value_for("auto_light_theme", &ui, &pager).expect("must resolve");
        assert_eq!(
            value,
            SettingValue::Enum("grokday"),
            "corrupted `auto_light_theme = \"auto\"` must fall back to canonical default",
        );
    }

    /// Unknown values in `auto_dark_theme` fall back to the default.
    #[test]
    fn current_value_for_auto_dark_theme_unknown_falls_back() {
        let ui = UiConfig {
            auto_dark_theme: Some("nonexistent-theme".into()),
            ..UiConfig::default()
        };
        let pager = PagerLocalSnapshot::default();
        let value = current_value_for("auto_dark_theme", &ui, &pager).expect("must resolve");
        assert_eq!(value, SettingValue::Enum("groknight"));
    }

    /// Every harness model slot has a row, under Models, that reads and
    /// writes as a model picker. A slot with no row is a model the user
    /// cannot change from the settings modal.
    #[test]
    fn every_harness_model_slot_has_a_settings_row() {
        let reg = SettingsRegistry::defaults();
        for slot in xai_grok_models::HARNESS_MODEL_SLOTS {
            let key = match crate::settings::model_groups::group_holding_slot(slot.id) {
                Some(group) => {
                    assert!(
                        reg.find(slot.setting_key()).is_none(),
                        "`{}` is in group `{}` and must have no row of its own",
                        slot.id,
                        group.id
                    );
                    group.setting_key
                }
                None => slot.setting_key(),
            };
            let meta = reg
                .find(key)
                .unwrap_or_else(|| panic!("slot `{}` has no settings row at `{key}`", slot.id));
            assert_eq!(
                meta.category,
                SettingCategory::Models,
                "`{key}` must live under Models"
            );
            assert_eq!(
                meta.owner,
                SettingOwner::Shell,
                "`{key}` is SHELL-owned (persisted into [models])"
            );
            assert!(
                matches!(
                    meta.kind,
                    SettingKind::DynamicEnum {
                        default: "",
                        source: DynamicEnumSource::ActiveModelCatalog,
                        ..
                    }
                ),
                "`{key}` must be a model picker whose empty default means inherit"
            );
        }
    }

    /// A group's row reads back `[model_groups.<id>] model`, and the empty
    /// sentinel when the user set nothing.
    #[test]
    fn model_group_row_reads_the_configured_value() {
        let pager = PagerLocalSnapshot::default();
        let mut ui = UiConfig::default();
        assert_eq!(
            current_value_for("models.group.summarization", &ui, &pager),
            Some(SettingValue::String(String::new()))
        );
        ui.model_group_models
            .insert("summarization".to_string(), "some-model".to_string());
        assert_eq!(
            current_value_for("models.group.summarization", &ui, &pager),
            Some(SettingValue::String("some-model".to_string()))
        );
    }

    /// A slot's row reads back the model the user set, and reads back the
    /// empty "(no override)" sentinel when the user set nothing.
    #[test]
    fn harness_model_slot_row_reads_the_configured_value() {
        let pager = PagerLocalSnapshot::default();
        let mut ui = UiConfig::default();
        assert_eq!(
            current_value_for("models.goal_skeptic", &ui, &pager),
            Some(SettingValue::String(String::new())),
            "an unset slot reads as the empty no-override sentinel"
        );
        ui.harness_models
            .insert("goal_skeptic".to_string(), "some-model".to_string());
        assert_eq!(
            current_value_for("models.goal_skeptic", &ui, &pager),
            Some(SettingValue::String("some-model".to_string())),
            "a model the catalog does not list passes through as its id"
        );
    }

    /// The row shows the next-start resolution (a saved key over remote, a pin over both) and is fixed only by a layer above the user file.
    #[test]
    fn feature_override_state_resolves_saved_over_remote_and_is_fixed_by_layers_above_the_user() {
        use xai_grok_shell::agent::config::{FeatureConfigLayer, FeatureLayerValue};
        let feature = Feature::SubagentModelInheritance;
        let mut state = FeatureOverrideState::new(feature);
        assert!(!state.resolve().value);
        assert_eq!(None, state.forced_by());

        state.other_tiers.remote = Some(true);
        assert!(state.resolve().value);
        state.config.user = Some(false);
        assert!(!state.resolve().value);
        assert_eq!(None, state.forced_by());

        // A managed layer shows through while no user key exists, but a key would decide, so it never fixes the row
        state.config.below_user = Some(FeatureLayerValue {
            layer: FeatureConfigLayer::SystemManaged,
            value: true,
        });
        assert_eq!(None, state.forced_by());
        state.config.user = None;
        assert!(state.resolve().value);
        assert_eq!(None, state.forced_by());

        // The overlay beats a user key, so it fixes the row even with one saved
        state.config.user = Some(true);
        state.config.above_user = Some(FeatureLayerValue {
            layer: FeatureConfigLayer::Overlay,
            value: false,
        });
        assert!(!state.resolve().value);
        assert_eq!(
            Some(FeatureConfigLayer::Overlay.label().to_owned()),
            state.forced_by()
        );

        state.config.pin = Some(true);
        assert!(state.resolve().value);
        assert_eq!(
            Some(feature.source_label(ConfigSource::Requirement)),
            state.forced_by()
        );

        let pager = PagerLocalSnapshot {
            subagent_model_inheritance: state,
            ..Default::default()
        };
        assert_eq!(
            Some(SettingValue::Bool(true)),
            current_value_for("subagent_model_inheritance", &UiConfig::default(), &pager)
        );
    }

    /// Every row applies to a running pager and its running sessions, so no row tells the user to restart.
    #[test]
    fn no_setting_description_asks_for_a_restart() {
        let reg = SettingsRegistry::defaults();
        for meta in reg.all() {
            let description = meta.description.to_lowercase();
            assert!(
                !description.contains("restart") && !description.contains("new sessions only"),
                "`{}` tells the user to restart: {}",
                meta.key,
                meta.description
            );
        }
    }

    /// Keywords must be lowercase and non-empty.
    #[test]
    fn keywords_lowercase_and_non_empty() {
        let reg = SettingsRegistry::defaults();
        for meta in reg.all() {
            for kw in meta.keywords {
                assert!(
                    !kw.is_empty(),
                    "setting `{}` has an empty keyword",
                    meta.key
                );
                assert_eq!(
                    *kw,
                    kw.to_lowercase(),
                    "setting `{}` keyword `{kw}` is not lowercase",
                    meta.key
                );
            }
        }
    }

    /// Keys are globally unique (Vec preserves declaration order).
    #[test]
    fn unique_keys() {
        use std::collections::HashMap;
        let reg = SettingsRegistry::defaults();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for m in reg.all() {
            *counts.entry(m.key).or_insert(0) += 1;
        }
        let dupes: Vec<&&str> = counts
            .iter()
            .filter(|(_, n)| **n > 1)
            .map(|(k, _)| k)
            .collect();
        assert!(
            dupes.is_empty(),
            "duplicate setting keys in default_settings(): {dupes:?}",
        );
    }

    /// `from_entries` panics on duplicate keys.
    #[test]
    #[should_panic(expected = "duplicate setting keys in registry")]
    fn from_entries_panics_on_duplicate_keys() {
        let dup_meta = SettingMeta {
            key: "synthetic_int",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shared,
            label: "Synthetic Int",
            description: "Test fixture.",
            keywords: &["test"],
            kind: SettingKind::Int {
                default: 50,
                min: 0,
                max: 200,
            },
        };
        // The same key registered twice panics
        let _ = SettingsRegistry::from_entries(vec![dup_meta.clone(), dup_meta]);
    }

    /// Search is a literal substring multi-word AND match.
    /// Search keeps the registry order, so a row above that says "memory" would take the Enter.
    #[test]
    fn a_search_for_memory_finds_the_memory_group_first() {
        let first = SettingsRegistry::defaults()
            .search("memory")
            .first()
            .map(|meta| meta.key);
        // The sheet draws a match on a child row as its group.
        assert_eq!(first, Some("memory.embedding.model"));
    }

    #[test]
    fn search_multi_word_and() {
        let reg = SettingsRegistry::defaults();
        let hits = reg.search("compact density");
        assert_eq!(hits.len(), 1, "expected 1 match for 'compact density'");
        assert_eq!(hits.first().map(|h| h.key), Some("compact_mode"));

        let empty = reg.search("xyzzy-no-match");
        assert!(empty.is_empty(), "expected no match for 'xyzzy-no-match'");

        // Empty query returns everything.
        let all = reg.search("");
        assert_eq!(all.len(), reg.all().len());
    }

    /// `default_value_for` returns the registered default verbatim.
    #[test]
    fn default_value_for_returns_kind_default() {
        let reg = SettingsRegistry::defaults();
        for meta in reg.all() {
            // Group rows have no meaningful scalar default (sentinel only).
            if matches!(meta.kind, SettingKind::Group { .. }) {
                continue;
            }
            let v = default_value_for(meta);
            match (&meta.kind, &v) {
                (SettingKind::Bool { default }, SettingValue::Bool(b)) => assert_eq!(b, default),
                (SettingKind::String { default, .. }, SettingValue::String(s)) => {
                    assert_eq!(s, default);
                }
                (SettingKind::Enum { default, .. }, SettingValue::Enum(e)) => {
                    assert_eq!(e, default);
                }
                (SettingKind::Int { default, .. }, SettingValue::Int(i)) => {
                    assert_eq!(i, default);
                }
                // `DynamicEnum` widens to `String`.
                (SettingKind::DynamicEnum { default, .. }, SettingValue::String(s)) => {
                    assert_eq!(s, default);
                }
                // No configured limit is the default.
                (SettingKind::ModelContextLimits, SettingValue::String(s)) => assert!(s.is_empty()),
                _ => panic!("default_value_for kind mismatch for `{}`", meta.key),
            }
        }
    }

    #[test]
    fn category_label_round_trip() {
        // Check the canonical labels (used as section headers in the modal and as filter keywords)
        for cat in SettingCategory::ALL {
            let label = cat.label();
            assert!(!label.is_empty(), "category label cannot be empty");
        }
    }

    /// The contextual-hints group is registered with its child Bool settings, each defaulting ON.
    /// The children read from `[ui.contextual_hints]`; None inherits the ON default, and a user opt-out flips it.
    #[test]
    fn contextual_hints_group_and_children_registered() {
        let reg = SettingsRegistry::defaults();
        let group = reg.find("contextual_hints").expect("group registered");
        let SettingKind::Group { children } = &group.kind else {
            panic!("contextual_hints must be a Group");
        };
        assert_eq!(
            *children,
            &[
                "contextual_hints.undo",
                "contextual_hints.plan_mode",
                "contextual_hints.image_input",
                "contextual_hints.send_now",
                "contextual_hints.small_screen",
                "contextual_hints.word_select",
                "contextual_hints.export_copy",
                "contextual_hints.ssh_wrap",
            ],
        );
        for &key in *children {
            let child = reg
                .find(key)
                .unwrap_or_else(|| panic!("child `{key}` must be registered"));
            assert!(
                matches!(child.kind, SettingKind::Bool { default: true }),
                "child `{key}` must be a Bool defaulting ON",
            );
        }

        let pager = PagerLocalSnapshot::default();
        // Default (inherit) reads as ON.
        assert_eq!(
            current_value_for("contextual_hints.undo", &UiConfig::default(), &pager),
            Some(SettingValue::Bool(true)),
        );
        // A user opt-out flips the read for that tip only.
        let ui = UiConfig {
            contextual_hints: xai_grok_shell::agent::config::ContextualHints {
                undo: Some(false),
                ..Default::default()
            },
            ..UiConfig::default()
        };
        assert_eq!(
            current_value_for("contextual_hints.undo", &ui, &pager),
            Some(SettingValue::Bool(false)),
        );
        assert_eq!(
            current_value_for("contextual_hints.plan_mode", &ui, &pager),
            Some(SettingValue::Bool(true)),
        );
    }

    /// The `compact_mode` description's row count must track the auto-compact threshold (`AUTO_COMPACT_MAX_ROWS`).
    /// `description` is a static string, so a threshold move would otherwise silently lie in the settings copy.
    /// This is the same drift class the default-drift assertions above guard.
    #[test]
    fn compact_mode_description_tracks_auto_compact_threshold() {
        let reg = SettingsRegistry::defaults();
        let meta = reg.find("compact_mode").expect("compact_mode registered");
        let expected = format!("{} rows", crate::views::agent::AUTO_COMPACT_MAX_ROWS);
        assert!(
            meta.description.contains(&expected),
            "compact_mode description must mention the `{expected}` auto-compact \
             threshold; got {:?}",
            meta.description
        );
    }

    /// Every static Enum's choice count must stay within `MAX_PICKER_CHOICES`
    /// (product guard; the chooser already scrolls within the viewport).
    #[test]
    fn enum_choice_counts_are_bounded() {
        let reg = SettingsRegistry::defaults();
        for meta in reg.all() {
            let SettingKind::Enum { choices, .. } = &meta.kind else {
                continue;
            };
            assert!(
                choices.len() <= crate::views::settings_modal::MAX_PICKER_CHOICES,
                "Enum setting `{}` has {} choices, exceeds MAX_PICKER_CHOICES \
                 ({}). Raise the cap deliberately for a larger curated catalog \
                 (picker already scrolls).",
                meta.key,
                choices.len(),
                crate::views::settings_modal::MAX_PICKER_CHOICES,
            );
        }
    }

    /// Every spawnable subagent type gets its own model row, and no shared
    /// "default" row exists to fall back on.
    #[test]
    fn each_subagent_type_has_its_own_model_row() {
        use crate::settings::subagent_models::{SubagentModelRow, SubagentType, rows_from};
        let types = vec![
            SubagentType {
                name: "general-purpose".into(),
                description: String::new(),
            },
            SubagentType {
                name: "explore".into(),
                description: String::new(),
            },
            SubagentType {
                name: "plan".into(),
                description: String::new(),
            },
            SubagentType {
                name: "seeded-agent".into(),
                description: String::new(),
            },
        ];
        let seeded: Vec<SubagentModelRow> = rows_from(&types);
        let reg = SettingsRegistry::with_subagent_rows(&seeded);

        for name in ["general-purpose", "explore", "plan", "seeded-agent"] {
            let key = format!("subagents.models.{name}");
            let meta = reg
                .find(Box::leak(key.clone().into_boxed_str()))
                .unwrap_or_else(|| panic!("no model row for subagent type {name}"));
            assert!(matches!(meta.kind, SettingKind::DynamicEnum { .. }));
            assert!(
                crate::settings::subagent_models::type_for_setting_key(meta.key)
                    .is_some_and(|listed| listed == name),
                "row key {} must name type {name}",
                meta.key
            );
        }
        assert!(
            reg.find("models.subagent_default").is_none(),
            "the shared subagent default row must not exist"
        );
        assert!(
            !reg.all()
                .iter()
                .any(|m| m.key.starts_with("subagents.models.default")),
            "no default subagent model row"
        );

        let mut ui = UiConfig::default();
        ui.subagent_models
            .insert("seeded-agent".to_string(), "seeded-model".to_string());
        assert_eq!(
            current_value_for(
                seeded
                    .iter()
                    .find(|row| row.name == "seeded-agent")
                    .map(|row| row.setting_key)
                    .expect("seeded row"),
                &ui,
                &PagerLocalSnapshot::default(),
            ),
            Some(SettingValue::String("seeded-model".to_string())),
            "a seeded discovered type reads its own [subagents.models] key"
        );
    }

    /// A subagent row reads `[subagents.models].<type>` and nothing else.
    #[test]
    fn a_subagent_row_reads_its_own_type_pin() {
        use crate::settings::subagent_models::{SubagentModelRow, SubagentType, rows_from};
        let rows: Vec<SubagentModelRow> = rows_from(&[
            SubagentType {
                name: "explore".into(),
                description: String::new(),
            },
            SubagentType {
                name: "plan".into(),
                description: String::new(),
            },
        ]);
        let reg = SettingsRegistry::with_subagent_rows(&rows);
        let mut ui = UiConfig::default();
        ui.subagent_models
            .insert("explore".to_string(), "fast-model".to_string());
        let pager = PagerLocalSnapshot::default();

        let key = rows
            .iter()
            .find(|row| row.name == "explore")
            .map(|row| row.setting_key)
            .expect("explore row");
        assert_eq!(
            current_value_for(key, &ui, &pager),
            Some(SettingValue::String("fast-model".to_string())),
        );
        let plan_key = rows
            .iter()
            .find(|row| row.name == "plan")
            .map(|row| row.setting_key)
            .expect("plan row");
        assert_eq!(
            current_value_for(plan_key, &ui, &pager),
            Some(SettingValue::String(String::new())),
            "another type's pin must not be shown"
        );
        assert!(reg.find(key).is_some());
    }

    /// The model picker keeps "(no override)" first, puts a family's newest version
    /// before the older ones. It drops a model with neither a name nor an id.
    #[test]
    fn model_catalog_choices_are_sorted_and_never_blank() {
        let model = |name: &str, id: &str| {
            (
                name.to_string(),
                acp::ModelId::new(std::sync::Arc::from(id)),
            )
        };
        let snapshot = PagerLocalSnapshot {
            available_models: vec![
                model("zeta", "z"),
                model("IncoAI/glm-10", "g10"),
                model("", ""),
                model("incoai/glm-4.7", "g47"),
                model("", "alpha-id"),
                model("   ", "  "),
                model("Beta", "b"),
            ],
            ..PagerLocalSnapshot::default()
        };
        let labels: Vec<String> =
            dynamic_enum_choices(DynamicEnumSource::ActiveModelCatalog, &snapshot)
                .into_iter()
                .map(|c| c.display)
                .collect();
        assert_eq!(
            labels,
            [
                "(no override)",
                "alpha-id",
                "Beta",
                "IncoAI/glm-10",
                "incoai/glm-4.7",
                "zeta",
            ]
        );
    }

    /// A stored display name still reads as its model.
    #[test]
    fn a_stored_model_name_reads_as_its_id() {
        let snapshot = PagerLocalSnapshot {
            available_models: vec![(
                "Small".to_owned(),
                acp::ModelId::new(std::sync::Arc::from("gw/small")),
            )],
            ..PagerLocalSnapshot::default()
        };
        assert_eq!(snapshot.model_setting_value("small"), "gw/small");
        assert_eq!(snapshot.model_setting_value("gw/small"), "gw/small");
        assert_eq!(snapshot.model_setting_value("gone"), "gone");
        assert_eq!(snapshot.model_label("gw/small"), "Small");
    }

    #[test]
    fn natural_cmp_orders_digit_runs_as_numbers() {
        use std::cmp::Ordering::*;
        assert_eq!(natural_cmp_ignore_case("glm-4.7", "glm-10"), Less);
        assert_eq!(natural_cmp_ignore_case("Qwen 3.8", "qwen 3.8"), Equal);
        assert_eq!(natural_cmp_ignore_case("k3", "k3:fast"), Less);
        assert_eq!(natural_cmp_ignore_case("v007", "v7"), Equal);
    }
}
