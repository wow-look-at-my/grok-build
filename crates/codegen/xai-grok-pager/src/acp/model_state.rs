use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use agent_client_protocol as acp;
use indexmap::IndexMap;
use xai_grok_shell::sampling::types::{
    FAVORITE_META_KEY, ModelNotice, REASONING_EFFORTS_META_KEY, ReasoningEffort,
    ReasoningEffortMetaState, ReasoningEffortOption, endpoint_meta, favorite_meta,
    loaded_in_vram_meta, parse_canonical_effort_token, parse_context_window_meta,
    parse_context_windows_meta, parse_model_notice_meta, parse_reasoning_effort_meta,
    parse_reasoning_efforts_meta, provider_meta, reasoning_effort_meta_state,
    supports_reasoning_effort_meta,
};

use xai_grok_sampling_types::model_endpoint::{
    ModelEndpoint, ModelEndpointCatalog, pin_model, split_pinned_model,
};

use super::model_tree::ModelTree;
use crate::slash::commands::effort_levels::legacy_effort_options;

fn canonical_effort_if_offered(
    options: &[ReasoningEffortOption],
    token: &str,
) -> Option<ReasoningEffort> {
    parse_canonical_effort_token(token)
        .filter(|value| options.iter().any(|opt| opt.value == *value))
}

/// Why an effort token could not be applied to a model.
/// Shared by `/effort`, the CLI deferred switch, and headless so they classify the same input identically and differ only in how they report the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffortTokenError {
    /// The target model does not advertise `supportsReasoningEffort`.
    Unsupported(Box<UnsupportedEffortDiagnosis>),
    /// The token is neither a menu id nor a canonical value offered by this model's menu.
    UnknownToken { token: String, offered: Vec<String> },
    /// No active model to resolve the effort against.
    NoActiveModel,
}

/// Everything the effort gate saw when it refused a model, so the refusal can
/// name its own basis instead of asserting a conclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsupportedEffortDiagnosis {
    /// The catalog key the gate looked up — what `[model.<key>]` must be named.
    pub(crate) model_id: String,
    /// False when the id is not in this session's catalog at all, which is a different fault from a model that is there and unflagged.
    pub(crate) in_catalog: bool,
    /// How many models the session's catalog holds, so an empty catalog.
    pub(crate) catalog_len: usize,
    /// What the gate read at `meta.supportsReasoningEffort`.
    pub(crate) meta_state: ReasoningEffortMetaState,
    /// Whether the entry carries a `reasoningEfforts` menu.
    pub(crate) efforts_menu_len: Option<usize>,
}

impl UnsupportedEffortDiagnosis {
    fn message(&self) -> String {
        let id = &self.model_id;
        let mut out = format!(
            "effort refused: '{id}' is not flagged as supporting reasoning effort.\n\
             Mechanism: the only thing consulted is `meta.supportsReasoningEffort` \
             on this session's ACP model-catalog entry for '{id}'. No request is \
             made, and the model itself is never asked.\n"
        );
        if !self.in_catalog {
            out.push_str(&format!(
                "Basis: '{id}' is not in that catalog at all ({} model(s) known), \
                 so the gate had nothing to read and defaulted to no.\n",
                self.catalog_len
            ));
        } else {
            out.push_str(&format!("Basis: {}.\n", self.meta_state.describe()));
            match self.efforts_menu_len {
                Some(n) => out.push_str(&format!(
                    "Contradiction worth reporting: the same entry DOES carry a \
                     `meta.{REASONING_EFFORTS_META_KEY}` menu of {n} option(s). \
                     A menu with no gate flag is a catalog bug, not a model that \
                     lacks effort.\n"
                )),
                None => out.push_str(&format!(
                    "The entry also carries no `meta.{REASONING_EFFORTS_META_KEY}` menu.\n"
                )),
            }
        }
        out.push_str(&format!(
            "Where that flag comes from: the shell writes the key only when \
             `ModelInfo.supports_reasoning_effort` is true, which is set by, in \
             precedence order — `models.definitions.{id}.supports_reasoning_effort` in \
             config.json; a non-empty `models.definitions.{id}.reasoning_efforts` menu; \
             `supports_reasoning_effort` (or `supportsReasoningEffort`) on the \
             entry the `/v1/models` catalog returned; or `api_backend = \
             \"messages\"`, which defaults it on.\n\
             If the model does take an effort, force it:\n\
             \x20 \"models\": {{ \"force_reasoning_effort_models\": [\"{id}\"] }}\n\
             Globs match the catalog key or the model id. The per-model spelling \
             `models.definitions.{id}.supports_reasoning_effort` set to `true` also works, but its \
             member name must equal the CATALOG KEY — a name that matches nothing \
             adds a second model instead of overriding this one."
        ));
        out
    }
}

impl EffortTokenError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Unsupported(diagnosis) => diagnosis.message(),
            Self::UnknownToken { token, offered } => {
                if offered.is_empty() {
                    format!(
                        "unknown effort level '{token}'; this model has no selectable effort levels"
                    )
                } else {
                    format!(
                        "unknown effort level '{token}'; use one of: {}",
                        offered.join(", ")
                    )
                }
            }
            Self::NoActiveModel => "no active model to apply effort to".to_string(),
        }
    }
}

/// Per-agent model state.
#[derive(Debug, Clone, Default)]
pub struct ModelState {
    pub available: IndexMap<acp::ModelId, acp::ModelInfo>,
    pub current: Option<acp::ModelId>,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// External override for the context window size (tokens).
    /// When set, `get_context_window()` returns this instead of reading from the current model's metadata.
    /// Used for subagent views where SubagentProgress reports the actual window size.
    context_window_override: Option<u64>,
    pub(crate) context_window_selection: Option<u64>,
    /// Set when a `ModelChanged` arrives while a local switch is in flight, so its completion keeps the broadcast selection.
    pub(crate) model_changed_during_switch: bool,
    /// The model the backend routed the current turn to, when it named one other than `current`.
    /// Footer only; `current` stays the user's selection.
    served_model_name: Option<String>,
    /// The embedding models of the configured providers, and those providers. No chat model is in it.
    pub embedding: xai_grok_shell::extensions::memory::EmbeddingCatalog,
    /// The upstream endpoints the shell listed, by the catalog key of the plain model.
    pub endpoints: Arc<ModelEndpointCatalog>,
    /// The shell still reads endpoint listings.
    pub endpoints_pending: bool,
    /// The last tree built, with a fingerprint of what it was built from.
    tree_cache: Arc<Mutex<Option<(u64, Arc<ModelTree>)>>>,
}

impl ModelState {
    pub fn is_empty(&self) -> bool {
        self.available.is_empty()
    }

    /// The service tiers that the endpoints of the selected model offer.
    /// `None` when no listing names its endpoints. A pinned model has the tier of its one endpoint.
    pub fn current_tiers(&self) -> Option<crate::settings::ModelTiers> {
        let id = self.current.as_ref()?.0.as_ref();
        let (key, pin) = match split_pinned_model(id) {
            Some((key, tag)) => (key, Some(tag)),
            None => (id, None),
        };
        let endpoints = self.endpoints.endpoints.get(key)?;
        let mut listed = endpoints
            .iter()
            .filter(|endpoint| pin.is_none_or(|tag| endpoint.tag == tag))
            .peekable();
        listed.peek()?;
        Some(crate::settings::ModelTiers {
            model: self.current_model_name().unwrap_or_else(|| key.to_owned()),
            tiers: listed
                .filter_map(|endpoint| endpoint.service_tier.as_deref())
                .map(|tier| if tier == "fast" { "priority" } else { tier }.to_owned())
                .collect(),
        })
    }

    /// The catalog as model, provider and tier. It is built again only when its input changed.
    pub fn tree(&self) -> Arc<ModelTree> {
        let mut hasher = DefaultHasher::new();
        Arc::as_ptr(&self.endpoints).hash(&mut hasher);
        self.current
            .as_ref()
            .map(|id| id.0.as_ref())
            .hash(&mut hasher);
        for (id, info) in &self.available {
            id.0.as_ref().hash(&mut hasher);
            info.name.hash(&mut hasher);
            let meta = info.meta.as_ref();
            provider_meta(meta).hash(&mut hasher);
            endpoint_meta(meta).hash(&mut hasher);
            favorite_meta(meta).hash(&mut hasher);
            loaded_in_vram_meta(meta).hash(&mut hasher);
            meta.and_then(|meta| meta.get("pricing"))
                .map(ToString::to_string)
                .hash(&mut hasher);
        }
        let fingerprint = hasher.finish();
        let mut cache = self
            .tree_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((built_from, tree)) = cache.as_ref()
            && *built_from == fingerprint
        {
            return tree.clone();
        }
        let tree = Arc::new(ModelTree::build(
            &self.available,
            &self.endpoints,
            self.current.as_ref(),
        ));
        *cache = Some((fingerprint, tree.clone()));
        tree
    }

    /// The listed endpoint that a pinned id names.
    pub fn endpoint_for(&self, id: &str) -> Option<&ModelEndpoint> {
        let (plain, tag) = split_pinned_model(id)?;
        self.endpoints
            .endpoints
            .get(plain)?
            .iter()
            .find(|endpoint| endpoint.tag.eq_ignore_ascii_case(tag))
    }

    /// The catalog entry of `id`, or of the model that `id` pins to an endpoint.
    fn entry(&self, id: &acp::ModelId) -> Option<&acp::ModelInfo> {
        self.available.get(id).or_else(|| {
            let (plain, _) = split_pinned_model(id.0.as_ref())?;
            self.available.get(&acp::ModelId::new(plain.to_owned()))
        })
    }

    /// The pinned id that `query` spells. `None` when its model is not in the
    /// catalog, or when that model's listing has no such endpoint.
    fn resolve_pinned(&self, query: &str) -> Option<acp::ModelId> {
        let (plain, tag) = split_pinned_model(query)?;
        let plain = self
            .available
            .keys()
            .find(|id| id.0.as_ref().eq_ignore_ascii_case(plain))?;
        let tag = match self.endpoints.endpoints.get(plain.0.as_ref()) {
            Some(listed) => listed
                .iter()
                .find(|endpoint| endpoint.tag.eq_ignore_ascii_case(tag))?
                .tag
                .as_str(),
            // The shell knows the listing and refuses a tag it does not have.
            None => tag,
        };
        Some(acp::ModelId::new(pin_model(plain.0.as_ref(), tag)))
    }

    /// Put a pinned model in the local catalog, so a pick shows before the
    /// shell's next listing arrives. True when the catalog holds `id` now.
    pub fn adopt_pinned(&mut self, id: &acp::ModelId) -> bool {
        if self.available.contains_key(id) {
            return true;
        }
        if self.resolve_pinned(id.0.as_ref()).is_none() {
            return false;
        }
        let Some(plain) = self.entry(id) else {
            return false;
        };
        let mut info = plain.clone();
        info.model_id = id.clone();
        let endpoint = self.endpoint_for(id.0.as_ref());
        let tag = split_pinned_model(id.0.as_ref()).map_or("", |(_, tag)| tag);
        info.name = match endpoint {
            Some(endpoint) => match endpoint.variant() {
                Some(variant) => {
                    format!("{} \u{00B7} {} {variant}", plain.name, endpoint.upstream)
                }
                None => format!("{} \u{00B7} {}", plain.name, endpoint.upstream),
            },
            None => format!("{} \u{00B7} {tag}", plain.name),
        };
        if let Some(meta) = info.meta.as_mut() {
            // Neither the plain model's price nor its mark belongs to one endpoint.
            meta.remove("pricing");
            meta.remove(FAVORITE_META_KEY);
            if let Some(window) = endpoint.and_then(|endpoint| endpoint.context_window) {
                meta.insert("totalContextTokens".to_owned(), window.into());
            }
        }
        self.available.insert(id.clone(), info);
        true
    }

    /// Take the shell's new state and keep the endpoint listing, which arrives on its own.
    pub fn replace(&mut self, state: Option<acp::SessionModelState>) {
        let endpoints = std::mem::take(&mut self.endpoints);
        let endpoints_pending = self.endpoints_pending;
        *self = Self::from(state);
        self.endpoints_pending = endpoints_pending;
        self.endpoints = endpoints;
    }

    /// Display name for the current model.
    pub fn current_model_name(&self) -> Option<String> {
        let current = self.current.as_ref()?;
        Some(self.display_name_for(current))
    }

    /// The footer's model label: the served model for a routed turn, else the current model's name.
    pub fn footer_model_name(&self) -> Option<String> {
        self.served_model_name
            .clone()
            .or_else(|| self.current_model_name())
    }

    /// `footer_model_name` with the reasoning effort, which binds to the name rather than the flag row.
    pub fn footer_label(&self) -> Option<String> {
        let name = self.footer_model_name()?;
        Some(match self.reasoning_effort {
            Some(effort) => format!("{name} ({effort})"),
            None => name,
        })
    }

    pub fn set_served_model_name(&mut self, display_name: Option<String>) {
        self.served_model_name = display_name;
    }

    /// Machine-readable model ID string for the current model (e.g. "grok-4.5").
    pub fn current_model_id_str(&self) -> Option<&str> {
        Some(self.current.as_ref()?.0.as_ref())
    }

    /// The `[model_providers.<id>]` the current model routes through, if the
    /// shell tagged it with one.
    pub fn current_model_provider(&self) -> Option<&str> {
        let current = self.current.as_ref()?;
        provider_meta(self.available.get(current)?.meta.as_ref())
    }

    /// The host and port the current model's requests go to, if the shell sent it.
    pub fn current_model_endpoint(&self) -> Option<&str> {
        let current = self.current.as_ref()?;
        endpoint_meta(self.available.get(current)?.meta.as_ref())
    }

    /// Whether the current model accepts image input, read from the model's `meta` (the ACP extension point, same
    /// source as `totalContextTokens`). Honors an explicit `acceptsImages` bool, else an `inputModalities` array
    /// containing `"image"`. Once the ACP server populates the key, non-vision models get suppressed.
    pub fn current_model_accepts_images(&self) -> bool {
        let Some(meta) = self
            .current
            .as_ref()
            .and_then(|id| self.available.get(id))
            .and_then(|info| info.meta.as_ref())
        else {
            return true;
        };
        if let Some(accepts) = meta.get("acceptsImages").and_then(|v| v.as_bool()) {
            return accepts;
        }
        if let Some(modalities) = meta.get("inputModalities").and_then(|v| v.as_array()) {
            return modalities
                .iter()
                .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")));
        }
        true
    }

    /// The notice the current model carries in `meta.notice`, if any.
    pub fn current_notice(&self) -> Option<ModelNotice> {
        let info = self.available.get(self.current.as_ref()?)?;
        parse_model_notice_meta(info.meta.as_ref())
    }

    /// Returns the override, else the selection if the current model supports it, else the model default.
    pub fn get_context_window(&self) -> Option<u64> {
        if let Some(window) = self.context_window_override {
            return Some(window);
        }

        let id = self.current.as_ref()?;
        let default = self.model_default_window(id);
        match self.context_window_selection {
            Some(selection)
                if default == Some(selection)
                    || self.context_window_options_for(id).contains(&selection) =>
            {
                Some(selection)
            }
            _ => default,
        }
    }

    /// The window a switch to `id` uses without a pick: the selection if `id` lists it, else its default.
    pub(crate) fn window_after_switch_to(&self, id: &acp::ModelId) -> Option<u64> {
        self.context_window_selection
            .filter(|selection| self.context_window_options_for(id).contains(selection))
            .or_else(|| self.model_default_window(id))
    }

    /// The model's catalog default (`totalContextTokens`).
    pub(crate) fn model_default_window(&self, id: &acp::ModelId) -> Option<u64> {
        self.entry(id)
            .and_then(|info| info.meta.as_ref())
            .and_then(|meta| meta.get("totalContextTokens"))
            .and_then(|value| value.as_u64())
    }

    /// The selectable windows for the current model, empty when the catalog lists none.
    pub fn context_window_options(&self) -> Vec<u64> {
        match self.current.as_ref() {
            Some(id) => self.context_window_options_for(id),
            None => Vec::new(),
        }
    }

    pub(crate) fn context_window_options_for(&self, id: &acp::ModelId) -> Vec<u64> {
        self.entry(id)
            .and_then(|info| parse_context_windows_meta(info.meta.as_ref()))
            .map(|windows| windows.into_iter().map(|w| w.get()).collect())
            .unwrap_or_default()
    }

    /// Used for subagent views where SubagentProgress reports an actual window that may differ from the inherited model's metadata.
    pub fn override_context_window(&mut self, tokens: u64) {
        self.context_window_override = Some(tokens);
    }

    /// Replace the available-model list.
    /// Leaves `current` and `reasoning_effort` alone; those change only via `/model`, create, or load.
    pub fn update_catalog(&mut self, new_available: IndexMap<acp::ModelId, acp::ModelInfo>) {
        self.available = new_available;
        // A listing that predates the pick does not name the pinned model yet.
        if let Some(current) = self.current.clone() {
            self.adopt_pinned(&current);
        }
    }

    /// Set the current model and resolve reasoning effort from catalog meta.
    pub fn set_current(
        &mut self,
        model_id: acp::ModelId,
        effort_override: Option<ReasoningEffort>,
    ) {
        self.current = Some(model_id.clone());
        self.served_model_name = None;
        self.reasoning_effort = effort_override.or_else(|| {
            self.available
                .get(&model_id)
                .and_then(|info| parse_reasoning_effort_meta(info.meta.as_ref()))
        });
    }

    /// The reasoning-effort menu for the current model. An unset or unsupported model yields no menu.
    /// A supported model uses the server list when present, else the built-in fallback.
    pub fn reasoning_effort_options(&self) -> Vec<ReasoningEffortOption> {
        match self.current.as_ref() {
            Some(id) => self.reasoning_effort_options_for(id),
            None => Vec::new(),
        }
    }

    /// Menu for a specific catalog model id (used by `/model`'s effort phase).
    /// `parse_reasoning_efforts_meta` returns `None` when the list is absent, not an array, or present but unusable.
    /// All of those fall back to the built-in menu, exactly as the shell's session picker does.
    pub(crate) fn reasoning_effort_options_for(
        &self,
        id: &acp::ModelId,
    ) -> Vec<ReasoningEffortOption> {
        let Some(info) = self.entry(id) else {
            return Vec::new();
        };
        if !supports_reasoning_effort_meta(info.meta.as_ref()) {
            return Vec::new();
        }
        let mut options =
            parse_reasoning_efforts_meta(info.meta.as_ref()).unwrap_or_else(legacy_effort_options);
        // Every model lists its levels in one order, whatever order the provider sent.
        xai_grok_shell::sampling::types::order_effort_options(&mut options);
        options
    }

    /// The effort row the pickers highlight when the menu for `id` opens. `None` only for a model with no menu.
    /// Precedence: the session's live effort when `id` is the current model, else the model's `meta.reasoningEffort`,
    /// else the menu's default level (`default_reasoning_effort`). A candidate counts only if the menu offers its
    /// value. The first row is never the fallback: the menu lists strongest first.
    pub(crate) fn preselected_effort_option_for(
        &self,
        id: &acp::ModelId,
    ) -> Option<ReasoningEffortOption> {
        let options = self.reasoning_effort_options_for(id);
        let offered = |effort: ReasoningEffort| options.iter().find(|opt| opt.value == effort);
        let live = self
            .reasoning_effort
            .filter(|_| self.current.as_ref() == Some(id));
        let meta_default = self
            .entry(id)
            .and_then(|info| parse_reasoning_effort_meta(info.meta.as_ref()));
        live.and_then(offered)
            .or_else(|| meta_default.and_then(offered))
            .or_else(|| {
                xai_grok_shell::sampling::types::default_reasoning_effort(&options)
                    .and_then(offered)
            })
            .cloned()
    }

    /// Menu id or label for the current model. No current model: a canonical level only.
    pub fn resolve_effort_token(&self, token: &str) -> Option<ReasoningEffort> {
        match self.current.as_ref() {
            Some(id) => self.resolve_effort_token_for(id, token),
            None => parse_canonical_effort_token(token),
        }
    }

    /// Menu id, menu label, or a canonical level that menu offers.
    pub(crate) fn resolve_effort_token_for(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Option<ReasoningEffort> {
        let options = self.reasoning_effort_options_for(id);
        options
            .iter()
            .find(|opt| opt.id.eq_ignore_ascii_case(token) || opt.label.eq_ignore_ascii_case(token))
            .map(|opt| opt.value)
            .or_else(|| canonical_effort_if_offered(&options, token))
    }

    /// Menu id or a canonical level that menu offers.
    fn resolve_cli_effort_token_for(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Option<ReasoningEffort> {
        let options = self.reasoning_effort_options_for(id);
        options
            .iter()
            .find(|opt| opt.id.eq_ignore_ascii_case(token))
            .map(|opt| opt.value)
            .or_else(|| canonical_effort_if_offered(&options, token))
    }

    fn reject_unknown_effort(
        &self,
        id: &acp::ModelId,
        token: &str,
        resolved: Option<ReasoningEffort>,
    ) -> Result<ReasoningEffort, EffortTokenError> {
        let info = self.entry(id);
        let supports = info
            .map(|info| supports_reasoning_effort_meta(info.meta.as_ref()))
            .unwrap_or(false);
        if !supports {
            return Err(EffortTokenError::Unsupported(Box::new(
                UnsupportedEffortDiagnosis {
                    model_id: id.0.to_string(),
                    in_catalog: info.is_some(),
                    catalog_len: self.available.len(),
                    meta_state: info
                        .map(|info| reasoning_effort_meta_state(info.meta.as_ref()))
                        .unwrap_or(ReasoningEffortMetaState::NoMeta),
                    efforts_menu_len: info
                        .and_then(|info| parse_reasoning_efforts_meta(info.meta.as_ref()))
                        .map(|opts| opts.len()),
                },
            )));
        }
        resolved.ok_or_else(|| EffortTokenError::UnknownToken {
            token: token.to_string(),
            offered: self
                .reasoning_effort_options_for(id)
                .into_iter()
                .map(|opt| opt.id)
                .collect(),
        })
    }

    pub(crate) fn resolve_effort_for_model(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Result<ReasoningEffort, EffortTokenError> {
        self.reject_unknown_effort(id, token, self.resolve_effort_token_for(id, token))
    }

    pub(crate) fn resolve_cli_effort_for_model(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Result<ReasoningEffort, EffortTokenError> {
        self.reject_unknown_effort(id, token, self.resolve_cli_effort_token_for(id, token))
    }

    /// Resolve a user-supplied name to a `ModelId` via case-insensitive ASCII match against the catalog.
    pub fn resolve_by_name_or_id(&self, query: &str) -> Option<acp::ModelId> {
        // An id is unique and a name is not, so an id match wins. Otherwise a
        // model whose id is another model's name can never be picked.
        self.available
            .keys()
            .find(|id| id.0.as_ref().eq_ignore_ascii_case(query))
            .or_else(|| {
                self.available
                    .iter()
                    .find(|(_, info)| info.name.eq_ignore_ascii_case(query))
                    .map(|(id, _)| id)
            })
            .cloned()
            .or_else(|| self.resolve_pinned(query))
    }

    /// Whether `id` takes a reasoning effort.
    pub(crate) fn takes_effort(&self, id: &acp::ModelId) -> bool {
        self.entry(id)
            .is_some_and(|info| supports_reasoning_effort_meta(info.meta.as_ref()))
    }

    /// Resolve `name` against one provider, the `/model <name> <provider>`
    /// form. An id still wins outright, so a unique catalog id names its model
    /// regardless of what tag that model carries. A name shared by several
    /// models otherwise picks the one routed through `provider`.
    pub fn resolve_by_name_or_id_with_provider(
        &self,
        query: &str,
        provider: &str,
    ) -> Option<acp::ModelId> {
        self.available
            .keys()
            .find(|id| id.0.as_ref().eq_ignore_ascii_case(query))
            .or_else(|| {
                self.available
                    .iter()
                    .find(|(_, info)| {
                        info.name.eq_ignore_ascii_case(query)
                            && provider_meta(info.meta.as_ref())
                                .is_some_and(|tag| tag.eq_ignore_ascii_case(provider))
                    })
                    .map(|(id, _)| id)
            })
            .cloned()
    }

    pub fn display_name_for(&self, id: &acp::ModelId) -> String {
        self.available
            .get(id)
            .map(|info| info.name.clone())
            .or_else(|| {
                split_pinned_model(id.0.as_ref())?;
                self.tree().path_label(id.0.as_ref())
            })
            .unwrap_or_else(|| id.0.to_string())
    }

    /// The route label of some model whose provider or endpoint host matches
    /// `query`. `/model <name> <provider>` uses it to tell a real provider
    /// token from a model name that happens to end in the same word.
    pub fn route_label_for(&self, query: &str) -> Option<&acp::ModelId> {
        self.available
            .iter()
            .find(|(_, info)| {
                let meta = info.meta.as_ref();
                provider_meta(meta).is_some_and(|p| p.eq_ignore_ascii_case(query))
                    || endpoint_meta(meta).is_some_and(|h| h.eq_ignore_ascii_case(query))
            })
            .map(|(id, _)| id)
    }

    /// Cycle to the next model.
    pub fn next_model(&self) -> Option<acp::ModelId> {
        if self.available.is_empty() {
            None
        } else if let Some(ref current) = self.current {
            let idx = self.available.get_index_of(current)?;
            let idx = (idx + 1) % self.available.len();
            Some(self.available.get_index(idx)?.0.clone())
        } else {
            Some(self.available.first()?.0.clone())
        }
    }
}

impl From<Option<acp::SessionModelState>> for ModelState {
    fn from(state: Option<acp::SessionModelState>) -> Self {
        state
            .map(|state| {
                let embedding = xai_grok_shell::extensions::memory::embedding_catalog_from_meta(
                    state.meta.as_ref(),
                );
                let mut models = IndexMap::new();
                for model in state.available_models {
                    models.insert(model.model_id.clone(), model);
                }
                let current_model = models
                    .contains_key(&state.current_model_id)
                    .then_some(state.current_model_id);
                let reasoning_effort = current_model
                    .as_ref()
                    .and_then(|id| models.get(id))
                    .and_then(|info| parse_reasoning_effort_meta(info.meta.as_ref()));
                let context_window_selection = current_model
                    .as_ref()
                    .and_then(|id| models.get(id))
                    .and_then(|info| parse_context_window_meta(info.meta.as_ref()))
                    .map(std::num::NonZeroU64::get);
                Self {
                    available: models,
                    current: current_model,
                    reasoning_effort,
                    context_window_override: None,
                    context_window_selection,
                    model_changed_during_switch: false,
                    served_model_name: None,
                    embedding,
                    endpoints: Default::default(),
                    endpoints_pending: false,
                    tree_cache: Default::default(),
                }
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn sample_models() -> ModelState {
        let mut state = ModelState::default();
        let id_a = acp::ModelId::new(Arc::from("model-a"));
        let id_b = acp::ModelId::new(Arc::from("model-b"));
        state.available.insert(
            id_a.clone(),
            acp::ModelInfo::new(id_a.clone(), "Model A".to_string()),
        );
        state.available.insert(
            id_b.clone(),
            acp::ModelInfo::new(id_b.clone(), "Model B".to_string()),
        );
        state.current = Some(id_a);
        state
    }

    #[test]
    fn a_catalog_replace_keeps_the_endpoint_listing() {
        let mut state = sample_models();
        let mut catalog = ModelEndpointCatalog::default();
        catalog.endpoints.insert("model-a".into(), Vec::new());
        state.endpoints = Arc::new(catalog);
        state.replace(None);
        assert!(state.available.is_empty());
        assert!(state.endpoints.endpoints.contains_key("model-a"));
    }

    #[test]
    fn the_tiers_of_the_selected_model_come_from_its_endpoints() {
        let endpoint = |tag: &str, tier: Option<&str>| ModelEndpoint {
            tag: tag.to_owned(),
            service_tier: tier.map(str::to_owned),
            ..Default::default()
        };
        let mut state = sample_models();
        assert_eq!(state.current_tiers(), None, "no listing says nothing");

        let mut catalog = ModelEndpointCatalog::default();
        catalog.endpoints.insert(
            "model-a".into(),
            vec![endpoint("up", None), endpoint("up/flex", Some("flex"))],
        );
        state.endpoints = Arc::new(catalog);
        let tiers = state.current_tiers().unwrap();
        assert_eq!(tiers.missing_note("flex"), None);
        assert_eq!(tiers.missing_note("auto"), None);
        assert_eq!(tiers.missing_note("standard"), None);
        assert_eq!(
            tiers.missing_note("priority").as_deref(),
            Some("Not offered for Model A.")
        );

        state.current = Some(acp::ModelId::new(Arc::from("model-a#up")));
        let pinned = state.current_tiers().unwrap();
        assert!(
            pinned.missing_note("flex").is_some(),
            "a pin has one endpoint"
        );
    }

    #[test]
    fn test_current_model_name() {
        let state = sample_models();
        assert_eq!(state.current_model_name(), Some("Model A".to_string()));
    }

    #[test]
    fn current_model_provider_reads_the_meta_tag() {
        // A model tagged with a provider reports it; one with no `provider` meta
        // and a state with no current model both report none.
        assert_eq!(
            state_with_meta(Some(serde_json::json!({ "provider": "pazer" })))
                .current_model_provider(),
            Some("pazer")
        );
        assert_eq!(state_with_meta(None).current_model_provider(), None);
        assert_eq!(ModelState::default().current_model_provider(), None);
    }

    #[test]
    fn test_next_model_cycles() {
        let state = sample_models();
        let next = state.next_model().unwrap();
        assert_eq!(next.0.as_ref(), "model-b");
    }

    #[test]
    fn test_next_model_wraps() {
        let mut state = sample_models();
        state.current = Some(acp::ModelId::new(Arc::from("model-b")));
        let next = state.next_model().unwrap();
        assert_eq!(next.0.as_ref(), "model-a");
    }

    #[test]
    fn test_empty_state() {
        let state = ModelState::default();
        assert!(state.is_empty());
        assert!(state.current_model_name().is_none());
        assert!(state.next_model().is_none());
    }

    #[test]
    fn footer_shows_the_served_model_until_the_selection_changes() {
        let mut state = sample_models();
        assert_eq!(Some("Model A".to_string()), state.footer_model_name());

        state.set_served_model_name(Some("Model Z".to_string()));
        assert_eq!(
            Some("Model Z".to_string()),
            state.footer_model_name(),
            "the footer names the served model"
        );
        assert_eq!(
            Some("Model A".to_string()),
            state.current_model_name(),
            "the selection is unchanged"
        );

        state.set_current(acp::ModelId::new(Arc::from("model-b")), None);
        assert_eq!(
            Some("Model B".to_string()),
            state.footer_model_name(),
            "a model switch drops the served label"
        );
    }

    #[test]
    fn footer_label_attaches_the_effort_only_to_a_name() {
        let mut state = sample_models();
        state.reasoning_effort = Some(ReasoningEffort::High);
        assert_eq!(Some("Model A (high)".to_owned()), state.footer_label());

        state.current = None;
        assert_eq!(None, state.footer_label(), "no name, no effort");
    }

    #[test]
    fn accepts_images_defaults_true_when_meta_absent() {
        // No current model, empty meta, and a meta without the key all default to `true`; a no-op until the server populates the key
        assert!(ModelState::default().current_model_accepts_images());
        assert!(state_with_meta(None).current_model_accepts_images());
        assert!(
            state_with_meta(Some(serde_json::json!({ "totalContextTokens": 256000 })))
                .current_model_accepts_images()
        );
    }

    #[test]
    fn reasoning_effort_options_renders_server_list() {
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "id": "balanced", "value": "medium", "label": "Balanced" },
                { "id": "deep", "value": "xhigh", "label": "Deep", "description": "Max" },
            ],
        })));
        // The server's fields come through as sent; the rows are ordered strongest first.
        let opts = state.reasoning_effort_options();
        let [first, second] = opts.as_slice() else {
            panic!("expected 2 options, got {}", opts.len());
        };
        assert_eq!(first.id, "deep");
        assert_eq!(first.description.as_deref(), Some("Max"));
        assert_eq!(second.label, "Balanced");
        assert_eq!(second.value, ReasoningEffort::Medium);
    }

    #[test]
    fn reasoning_effort_options_gate_first_empty_when_unsupported() {
        // A default state has no current model, so no menu
        assert!(ModelState::default().reasoning_effort_options().is_empty());
        // A model that does not support effort gets no menu, even with a list present
        let state = state_with_meta(Some(serde_json::json!({
            "reasoningEfforts": [{ "value": "high" }],
        })));
        assert!(state.reasoning_effort_options().is_empty());
    }

    #[test]
    fn reasoning_effort_options_falls_back_to_builtin_menu() {
        // Supported but no server list falls back to today's four-row built-in menu
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
        })));
        let ids: Vec<_> = state
            .reasoning_effort_options()
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(ids, ["xhigh", "high", "medium", "low"]);
    }

    #[test]
    fn reasoning_effort_options_falls_back_when_list_present_but_unusable() {
        // An explicit empty list, and a list whose every entry was skipped as invalid under version skew, both fall back to the built-in menu
        // Falling back rather than silently vanishing matches the shell picker
        for meta in [
            serde_json::json!({ "supportsReasoningEffort": true, "reasoningEfforts": [] }),
            serde_json::json!({
                "supportsReasoningEffort": true,
                "reasoningEfforts": [{ "value": "quantum" }],
            }),
        ] {
            let ids: Vec<_> = state_with_meta(Some(meta.clone()))
                .reasoning_effort_options()
                .into_iter()
                .map(|o| o.id)
                .collect();
            assert_eq!(ids, ["xhigh", "high", "medium", "low"], "for meta {meta}");
        }
    }

    #[test]
    fn resolve_effort_token_maps_remap_id_to_canonical_value() {
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "id": "deep", "value": "xhigh", "label": "Deep" },
                { "id": "high", "value": "high", "label": "High" },
            ],
        })));
        // The typed id resolves to its canonical wire value
        assert_eq!(
            state.resolve_effort_token("deep"),
            Some(ReasoningEffort::Xhigh)
        );
        assert_eq!(
            state.resolve_effort_token("DEEP"),
            Some(ReasoningEffort::Xhigh)
        );
        // Canonical level offered by the menu is accepted by value.
        assert_eq!(
            state.resolve_effort_token("high"),
            Some(ReasoningEffort::High)
        );
        // Levels the model does not offer (none/minimal on 4.5-style menus) are rejected; better than a server-side 400
        assert!(state.resolve_effort_token("minimal").is_none());
        assert!(state.resolve_effort_token("none").is_none());
        assert!(state.resolve_effort_token("bogus").is_none());
    }

    #[test]
    fn resolve_effort_token_accepts_menu_label() {
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [{ "value": "xhigh", "label": "Extra High" }],
        })));
        assert_eq!(
            state.resolve_effort_token("Extra High"),
            Some(ReasoningEffort::Xhigh)
        );
        let id = state.current.as_ref().unwrap();
        assert!(
            state
                .resolve_cli_effort_for_model(id, "Extra High")
                .is_err()
        );
        assert_eq!(
            state.resolve_cli_effort_for_model(id, "xhigh").unwrap(),
            ReasoningEffort::Xhigh
        );
    }

    #[test]
    fn resolve_effort_token_accepts_none_only_when_menu_offers_it() {
        let with_none = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "value": "none", "label": "None", "default": true },
                { "value": "high", "label": "High" },
            ],
        })));
        assert_eq!(
            with_none.resolve_effort_token("none"),
            Some(ReasoningEffort::None)
        );

        let without_none = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "value": "high", "label": "High", "default": true },
                { "value": "low", "label": "Low" },
            ],
        })));
        assert!(without_none.resolve_effort_token("none").is_none());
        let err = without_none
            .resolve_effort_for_model(without_none.current.as_ref().unwrap(), "none")
            .unwrap_err();
        assert_eq!(
            err,
            EffortTokenError::UnknownToken {
                token: "none".to_string(),
                offered: vec!["high".to_string(), "low".to_string()],
            }
        );
        // The error copy must list only this model's options, never a hardcoded none/minimal/…
        // The rejected token may still appear quoted in "unknown effort level '…'"
        let msg = err.message();
        assert!(msg.contains("use one of: high, low"), "msg={msg}");
        let offered_half = msg
            .split_once("; ")
            .map(|(_, rest)| rest)
            .expect("message should have '; ' separator");
        assert!(
            !offered_half.contains("none"),
            "must not advertise blocked level: {msg}"
        );
        assert!(
            !offered_half.contains("minimal"),
            "must not advertise blocked level: {msg}"
        );
        assert!(
            !msg.contains("unset"),
            "unset is log-only, not a user token: {msg}"
        );
    }

    #[test]
    fn preselected_effort_option_follows_live_then_meta_then_default_flag() {
        let menu = serde_json::json!([
            { "value": "xhigh" },
            { "value": "high", "default": true },
            { "value": "medium" },
            { "value": "low" },
        ]);
        let preselected_id = |state: &ModelState| {
            state
                .preselected_effort_option_for(&acp::ModelId::new(Arc::from("m")))
                .map(|option| option.id)
        };

        let mut state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEffort": "medium",
            "reasoningEfforts": menu.clone(),
        })));
        state.reasoning_effort = Some(ReasoningEffort::Low);
        assert_eq!(Some("low".to_owned()), preselected_id(&state));

        // Not the current model: the live effort no longer applies, so meta wins
        state.current = None;
        assert_eq!(Some("medium".to_owned()), preselected_id(&state));

        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": menu,
        })));
        assert_eq!(Some("high".to_owned()), preselected_id(&state));

        // A meta level the menu does not offer is skipped. With no default flag, the menu's default level is
        // preselected, never the first (strongest) row.
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEffort": "none",
            "reasoningEfforts": [{ "value": "xhigh" }, { "value": "high" }],
        })));
        assert_eq!(Some("high".to_owned()), preselected_id(&state));

        // Built-in fallback menu: its rows never carry `default`, so meta is the only source
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEffort": "high",
        })));
        assert_eq!(Some("high".to_owned()), preselected_id(&state));
    }

    /// Every provider's menu shows strongest first, and opening it lands on the
    /// model's default level, never on `max` because the provider listed it first.
    #[test]
    fn a_provider_menu_is_reordered_and_opens_on_its_default() {
        for listed in [
            serde_json::json!(["max", "xhigh", "high", "medium", "low", "none"]),
            serde_json::json!(["none", "low", "medium", "high", "xhigh", "max"]),
            serde_json::json!(["high", "none", "max", "low", "xhigh", "medium"]),
        ] {
            let state = state_with_meta(Some(serde_json::json!({
                "supportsReasoningEffort": true,
                "reasoningEfforts": listed,
            })));
            let id = acp::ModelId::new(Arc::from("m"));
            let order: Vec<String> = state
                .reasoning_effort_options_for(&id)
                .into_iter()
                .map(|option| option.id)
                .collect();
            assert_eq!(
                order,
                ["max", "xhigh", "high", "medium", "low", "none"],
                "listed {listed}"
            );
            assert_eq!(
                state
                    .preselected_effort_option_for(&id)
                    .map(|option| option.id)
                    .as_deref(),
                Some("medium"),
                "listed {listed}"
            );
        }
    }

    #[test]
    fn resolve_effort_token_legacy_menu_rejects_none() {
        // supportsReasoningEffort without a server list means the built-in low..xhigh menu
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
        })));
        assert!(state.resolve_effort_token("none").is_none());
        assert!(state.resolve_effort_token("minimal").is_none());
        assert_eq!(
            state.resolve_effort_token("low"),
            Some(ReasoningEffort::Low)
        );
    }

    /// The refusal has to name the key it read, what was there, and the knob
    /// that overrides it. Asserting on the shape of the prose is the only way
    /// this stays a diagnosis instead of decaying back to a verdict.
    #[test]
    fn unsupported_message_names_the_key_the_state_and_the_override() {
        let state = state_with_meta(Some(serde_json::json!({ "totalContextTokens": 10 })));
        let err = state
            .resolve_effort_for_model(state.current.as_ref().unwrap(), "high")
            .unwrap_err();
        let msg = err.message();
        assert!(msg.contains("supportsReasoningEffort"), "msg={msg}");
        assert!(
            msg.contains("no `supportsReasoningEffort` key"),
            "msg={msg}"
        );
        assert!(msg.contains("'m'"), "must name the model: {msg}");
        assert!(
            msg.contains("force_reasoning_effort_models"),
            "must name the override: {msg}"
        );
        assert!(
            msg.contains("CATALOG KEY"),
            "must warn about the key-vs-id footgun: {msg}"
        );
    }

    #[test]
    fn unsupported_message_separates_explicit_false_from_an_absent_key() {
        let state = state_with_meta(Some(
            serde_json::json!({ "supportsReasoningEffort": false }),
        ));
        let msg = state
            .resolve_effort_for_model(state.current.as_ref().unwrap(), "high")
            .unwrap_err()
            .message();
        assert!(msg.contains("explicitly false"), "msg={msg}");
    }

    #[test]
    fn unsupported_message_reports_a_wrong_typed_flag_as_such() {
        let state = state_with_meta(Some(
            serde_json::json!({ "supportsReasoningEffort": "true" }),
        ));
        let msg = state
            .resolve_effort_for_model(state.current.as_ref().unwrap(), "high")
            .unwrap_err()
            .message();
        assert!(msg.contains("not a bool"), "msg={msg}");
        assert!(msg.contains("\"true\""), "must quote what was there: {msg}");
    }

    /// A menu with no gate flag is the catalog contradicting itself. That is the
    /// case a user debugging a wrong refusal most needs pointed out.
    #[test]
    fn unsupported_message_reports_a_menu_present_without_the_flag() {
        let state = state_with_meta(Some(serde_json::json!({
            "reasoningEfforts": [
                { "value": "high", "label": "High" },
                { "value": "low", "label": "Low" },
            ],
        })));
        let msg = state
            .resolve_effort_for_model(state.current.as_ref().unwrap(), "high")
            .unwrap_err()
            .message();
        assert!(msg.contains("Contradiction"), "msg={msg}");
        assert!(msg.contains("2 option(s)"), "msg={msg}");
    }

    #[test]
    fn unsupported_message_reports_a_model_missing_from_the_catalog() {
        let state = state_with_meta(Some(serde_json::json!({ "supportsReasoningEffort": true })));
        let absent = acp::ModelId::new(Arc::from("not-in-catalog"));
        let msg = state
            .resolve_effort_for_model(&absent, "high")
            .unwrap_err()
            .message();
        assert!(msg.contains("is not in that catalog at all"), "msg={msg}");
        assert!(msg.contains("1 model(s) known"), "msg={msg}");
    }

    #[test]
    fn selected_context_window_applies_only_while_supported() {
        let mut state = state_with_meta(Some(serde_json::json!({
            "totalContextTokens": 256_000,
            "contextWindows": [256_000, 500_000],
        })));

        assert_eq!(state.context_window_options(), vec![256_000, 500_000]);
        assert_eq!(state.get_context_window(), Some(256_000));

        state.context_window_selection = Some(500_000);
        assert_eq!(state.get_context_window(), Some(500_000));

        state.context_window_selection = Some(1_000_000);
        assert_eq!(state.get_context_window(), Some(256_000));

        state.override_context_window(64_000);
        assert_eq!(state.get_context_window(), Some(64_000));
    }

    #[test]
    fn accepts_images_honors_explicit_meta() {
        assert!(
            !state_with_meta(Some(serde_json::json!({ "acceptsImages": false })))
                .current_model_accepts_images()
        );
        assert!(
            state_with_meta(Some(serde_json::json!({ "acceptsImages": true })))
                .current_model_accepts_images()
        );
        // inputModalities array form.
        assert!(
            state_with_meta(Some(
                serde_json::json!({ "inputModalities": ["text", "image"] })
            ))
            .current_model_accepts_images()
        );
        assert!(
            !state_with_meta(Some(serde_json::json!({ "inputModalities": ["text"] })))
                .current_model_accepts_images()
        );
    }

    fn state_with_meta(meta: Option<serde_json::Value>) -> ModelState {
        let id = acp::ModelId::new(Arc::from("m"));
        let mut state = ModelState::default();
        state.available.insert(
            id.clone(),
            acp::ModelInfo::new(id.clone(), "M".to_string())
                .meta(meta.and_then(|v| v.as_object().cloned())),
        );
        state.current = Some(id);
        state
    }
}
