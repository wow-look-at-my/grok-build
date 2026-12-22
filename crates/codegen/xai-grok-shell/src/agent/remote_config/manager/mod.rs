//! In-memory model catalog: fetch, refresh, resolution, and selection.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use indexmap::IndexMap;
use parking_lot::RwLock;

use agent_client_protocol as acp;

use super::{
    CatalogSource, HttpModelsEndpoint, ModelFetchAuth, ModelsCacheManager, ModelsCacheScope,
    ModelsEndpoint, allowlist_excludes_all_message, allowlist_matches_nothing, apply_favorites,
    available_models, fallback_model_id, is_campaign_only_flip, merge_additive_catalog,
    models_endpoint_empty_message, models_fetch_enabled, resolve_catalog_key,
    resolve_default_model, resolve_model_catalog, resolve_models_cache_scope,
    resolve_route_catalog_key, task_model_error_for_catalog, validate_selectable,
};
use crate::agent::config::{self, ModelEntry, resolve_credentials, sampling_config_for_model};
use crate::agent::remote_config::task_model_policy::{
    CatalogAuthority, EligibleTaskModel, TaskModelCatalogSnapshot,
};
use crate::sampling::SamplerConfig as SamplingConfig;
use xai_grok_login::{AuthManager, GrokAuth, GrokComConfig};
use xai_grok_sampling_types::{ReasoningEffort, ReasoningEffortOption};

#[derive(Clone)]
pub struct ModelsManager {
    inner: Arc<Inner>,
}

/// Progress of the first real-catalog load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogProgress {
    Pending,
    Failed,
    Ready,
}

use crate::agent::model_endpoints::{self, EndpointsByModel};
use crate::agent::model_provider_discovery::ConfiguredEmbedding;
use xai_grok_sampling_types::model_endpoint::{
    ModelEndpointCatalog, pin_model, split_pinned_model,
};

/// Catalog fields written together under one lock, so readers never see a torn mix.
#[derive(Default)]
struct CatalogState {
    prefetched: Option<IndexMap<String, ModelEntry>>,
    models: IndexMap<String, ModelEntry>,
    etag: Option<String>,
    /// Gates whether the apply path reselects the default (first real catalog)
    has_fetched_real_catalog: bool,
    /// `allowed_models` matched nothing; the prompt path blocks instead.
    allowlist_excludes_all: bool,
    /// Bumped on identity change; a fetch captured before it must not apply.
    generation: u64,
}

struct Inner {
    catalog: RwLock<CatalogState>,
    /// Models autodetected from each `[model_providers.<id>]` listing.
    provider_models:
        RwLock<IndexMap<String, crate::agent::model_provider_discovery::DiscoveredModel>>,
    /// The upstream endpoints of those models, by `<provider>/<slug>`.
    model_endpoints: RwLock<EndpointsByModel>,
    /// Set once no endpoint listing is in flight or to come.
    model_endpoints_complete: AtomicBool,
    /// Pinned ids a client or a session asked for. A config reload keeps them.
    pins: RwLock<BTreeSet<String>>,
    /// The embedding models those listings named. They are in no chat catalog.
    embedding_models: RwLock<Vec<crate::agent::model_provider_discovery::ListedEmbeddingModel>>,
    /// `[memory.embedding]` as a config reload last read it. `None` until the first reload.
    configured_embedding: RwLock<Option<ConfiguredEmbedding>>,
    /// The model of that reload, shared with the memory backend of every session.
    reloaded_embedding_model: xai_grok_memory::ReloadedEmbeddingModel,
    current_model_id: RwLock<acp::ModelId>,
    current_reasoning_effort: RwLock<Option<ReasoningEffort>>,
    auth_manager: Arc<AuthManager>,
    cfg: RwLock<config::Config>,
    fetch_auth: RwLock<ModelFetchAuth>,
    gateway: RwLock<Option<xai_acp_lib::AcpAgentGatewaySender>>,
    cache: ModelsCacheManager,
    endpoint: Arc<dyn ModelsEndpoint>,
    /// Guard to prevent overlapping retry loops.
    retry_in_flight: AtomicBool,
    /// Single-flight for the etag-triggered background refresh (`spawn_fetch`).
    refresh_in_flight: AtomicBool,
    fetches_in_flight: AtomicUsize,
    /// Model-switch signal: a generation counter bumped when the current model id changes.
    model_switch_watch: tokio::sync::watch::Sender<u64>,
    /// Progress of the first real-catalog load, watched by bounded waits.
    catalog_progress: tokio::sync::watch::Sender<CatalogProgress>,
    /// False while the `[model_providers.*]` listings are in flight.
    provider_discovery_settled: tokio::sync::watch::Sender<bool>,
    /// Set once the user explicitly picks a model (`/model`).
    user_selected_model: AtomicBool,
}

/// Clears an in-flight flag on drop so a panicking task can't wedge future refreshes.
struct RetryInFlightGuard(Arc<Inner>);
impl Drop for RetryInFlightGuard {
    fn drop(&mut self) {
        self.0.retry_in_flight.store(false, Ordering::Release);
    }
}
/// Settles the provider discovery on drop, so a panic cannot hold sessions.
pub(crate) struct ProviderDiscoveryGuard(Arc<Inner>);
impl Drop for ProviderDiscoveryGuard {
    fn drop(&mut self) {
        self.0.provider_discovery_settled.send_replace(true);
    }
}
struct RefreshInFlightGuard(Arc<Inner>);
impl Drop for RefreshInFlightGuard {
    fn drop(&mut self) {
        self.0.refresh_in_flight.store(false, Ordering::Release);
    }
}

/// One fetch attempt (or retry sequence), counted for bounded waiters.
/// Begin before spawning the task; beginning supersedes an earlier `Failed`.
struct FetchAttemptGuard {
    inner: Arc<Inner>,
    generation: u64,
}
impl FetchAttemptGuard {
    fn begin(inner: &Arc<Inner>) -> Self {
        // Count first: a waiter that sees `Pending` must also see the attempt.
        inner.fetches_in_flight.fetch_add(1, Ordering::AcqRel);
        inner.catalog_progress.send_if_modified(|p| {
            let supersede = *p == CatalogProgress::Failed;
            if supersede {
                *p = CatalogProgress::Pending;
            }
            supersede
        });
        let generation = inner.catalog.read().generation;
        Self {
            inner: inner.clone(),
            generation,
        }
    }
}
impl Drop for FetchAttemptGuard {
    fn drop(&mut self) {
        if self.inner.fetches_in_flight.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        // Last attempt out with no outcome: latch so waiters return
        // The lock makes the generation check atomic against `clear()`
        let cat = self.inner.catalog.read();
        if cat.generation != self.generation
            || self.inner.fetches_in_flight.load(Ordering::Acquire) > 0
        {
            return;
        }
        self.inner.catalog_progress.send_if_modified(|p| {
            let unresolved = *p == CatalogProgress::Pending;
            if unresolved {
                *p = CatalogProgress::Failed;
            }
            unresolved
        });
    }
}

impl Default for ModelsManager {
    fn default() -> Self {
        let grok_home = crate::util::grok_home::grok_home();
        let auth_manager = Arc::new(AuthManager::new_with_proxy_base_url(
            &grok_home,
            GrokComConfig::default(),
            crate::agent::config::EndpointsConfig::from_effective_config().proxy_url(),
        ));
        Self::new(
            None,
            IndexMap::new(),
            acp::ModelId::new("default"),
            auth_manager,
            config::Config::default(),
        )
    }
}

/// Builder for [`ModelsManager`]; transport and disk cache default to production (tests override them).
pub(crate) struct ModelsManagerBuilder {
    prefetched: Option<IndexMap<String, ModelEntry>>,
    models: IndexMap<String, ModelEntry>,
    current_model_id: acp::ModelId,
    auth_manager: Arc<AuthManager>,
    cfg: config::Config,
    endpoint: Arc<dyn ModelsEndpoint>,
    cache: ModelsCacheManager,
}

impl ModelsManagerBuilder {
    pub(crate) fn new(
        prefetched: Option<IndexMap<String, ModelEntry>>,
        models: IndexMap<String, ModelEntry>,
        current_model_id: acp::ModelId,
        auth_manager: Arc<AuthManager>,
        cfg: config::Config,
    ) -> Self {
        Self {
            prefetched,
            models,
            current_model_id,
            auth_manager,
            cfg,
            endpoint: Arc::new(HttpModelsEndpoint),
            cache: ModelsCacheManager::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn endpoint(mut self, endpoint: Arc<dyn ModelsEndpoint>) -> Self {
        self.endpoint = endpoint;
        self
    }

    #[cfg(test)]
    pub(crate) fn cache(mut self, cache: ModelsCacheManager) -> Self {
        self.cache = cache;
        self
    }

    pub(crate) fn build(self) -> ModelsManager {
        let has_session = self.auth_manager.current_or_expired().is_some();
        let fetch_auth = ModelFetchAuth::resolve(&self.cfg.endpoints, has_session);
        let current_reasoning_effort = self.cfg.models.default_reasoning_effort;
        ModelsManager {
            inner: Arc::new(Inner {
                catalog: RwLock::new(CatalogState {
                    prefetched: self.prefetched,
                    allowlist_excludes_all: allowlist_matches_nothing(&self.cfg, &self.models),
                    models: self.models,
                    ..Default::default()
                }),
                provider_models: RwLock::new(IndexMap::new()),
                model_endpoints: RwLock::new(EndpointsByModel::new()),
                model_endpoints_complete: AtomicBool::new(false),
                pins: RwLock::new(BTreeSet::new()),
                embedding_models: RwLock::new(Vec::new()),
                configured_embedding: RwLock::new(None),
                reloaded_embedding_model: Default::default(),
                current_model_id: RwLock::new(self.current_model_id),
                current_reasoning_effort: RwLock::new(current_reasoning_effort),
                auth_manager: self.auth_manager,
                cfg: RwLock::new(self.cfg),
                fetch_auth: RwLock::new(fetch_auth),
                gateway: RwLock::new(None),
                cache: self.cache,
                endpoint: self.endpoint,
                retry_in_flight: AtomicBool::new(false),
                refresh_in_flight: AtomicBool::new(false),
                fetches_in_flight: AtomicUsize::new(0),
                model_switch_watch: tokio::sync::watch::channel(0u64).0,
                catalog_progress: tokio::sync::watch::channel(CatalogProgress::Pending).0,
                provider_discovery_settled: tokio::sync::watch::channel(true).0,
                user_selected_model: AtomicBool::new(false),
            }),
        }
    }
}

impl ModelsManager {
    pub(crate) fn new(
        prefetched: Option<IndexMap<String, ModelEntry>>,
        models: IndexMap<String, ModelEntry>,
        current_model_id: acp::ModelId,
        auth_manager: Arc<AuthManager>,
        cfg: config::Config,
    ) -> Self {
        ModelsManagerBuilder::new(prefetched, models, current_model_id, auth_manager, cfg).build()
    }

    pub(crate) fn subscribe_model_switch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.model_switch_watch.subscribe()
    }

    /// Cheap snapshot of the current model-switch generation, for the laziness-check poll loop.
    pub(crate) fn model_switch_generation(&self) -> u64 {
        *self.inner.model_switch_watch.borrow()
    }

    /// With no models available, the current model is [`fallback_model_id`].
    pub(crate) fn from_config(
        cfg: &config::Config,
        prefetched_models: Option<IndexMap<String, ModelEntry>>,
        auth_manager: Arc<AuthManager>,
    ) -> Result<Self, String> {
        let has_session = auth_manager.current_or_expired().is_some();
        let is_session_auth = auth_manager
            .current_or_expired()
            .is_some_and(|a| a.is_session_auth());
        let fetch_auth = ModelFetchAuth::resolve(&cfg.endpoints, has_session);
        let scope = resolve_models_cache_scope(
            &cfg.endpoints,
            fetch_auth,
            auth_manager.current_or_expired().as_ref(),
        );
        let mut cached_etag = None;
        let prefetched_models = prefetched_models.or_else(|| {
            let cache = ModelsCacheManager::new();
            cache.load_fresh(&scope).map(|c| {
                cached_etag = c.etag;
                c.models
            })
        });
        let has_prefetched = prefetched_models.is_some();
        let mut catalog = resolve_model_catalog(cfg, prefetched_models.clone());
        model_endpoints::add_pinned_entries(
            cfg,
            &mut catalog,
            &BTreeSet::new(),
            &EndpointsByModel::new(),
        );

        // Only against a real catalog. A fleet pin on built-ins-only (custom endpoint, cold cache) would reject a valid policy before the first fetch. The catalog still marks unselectable entries; this check runs after prefetch / cache.
        if has_prefetched {
            validate_selectable(cfg, &catalog)?;
        }

        let (current_model_key, current_model, model_source) =
            resolve_default_model(cfg, &catalog, is_session_auth);

        tracing::info!(
            model_id = %current_model.model,
            source = %model_source,
            "default model resolved"
        );

        let current_model_id = acp::ModelId::new(Arc::from(current_model_key));

        let mgr = Self::new(
            prefetched_models,
            catalog,
            current_model_id,
            auth_manager,
            cfg.clone(),
        );
        if has_prefetched {
            let mut cat = mgr.inner.catalog.write();
            cat.has_fetched_real_catalog = true;
            // With the etag, the first check renews instead of refetching.
            cat.etag = cached_etag;
            mgr.inner
                .catalog_progress
                .send_replace(CatalogProgress::Ready);
        }
        Ok(mgr)
    }

    pub(crate) fn set_gateway(&self, gateway: xai_acp_lib::AcpAgentGatewaySender) {
        *self.inner.gateway.write() = Some(gateway);
    }

    /// Swap config, rebuild catalog, and reselect the model.
    pub(crate) fn apply_config(&self, new_config: config::Config) {
        if let Err(e) = new_config.validate_model_filters() {
            tracing::error!(error = %e, "ignoring config reload: invalid model filters");
            return;
        }
        let prefetched = self.inner.catalog.read().prefetched.clone();
        let new_catalog = self
            .with_additive_catalogs(&new_config, resolve_model_catalog(&new_config, prefetched));
        let has_real_catalog = self.inner.catalog.read().has_fetched_real_catalog;
        if has_real_catalog && let Err(e) = validate_selectable(&new_config, &new_catalog) {
            tracing::error!(error = %e, "ignoring config reload: allowed_models excludes all models");
            return;
        }

        let (old_preferred, old_default_is_campaign) = {
            let cfg = self.inner.cfg.read();
            (
                cfg.models.default.clone(),
                cfg.models.default_is_campaign_driven,
            )
        };
        let new_preferred = new_config.models.default.clone();
        let has_session = self.inner.auth_manager.current_or_expired().is_some();
        *self.inner.fetch_auth.write() =
            ModelFetchAuth::resolve(&new_config.endpoints, has_session);
        *self.inner.cfg.write() = new_config.clone();
        {
            let mut cat = self.inner.catalog.write();
            if has_real_catalog {
                cat.allowlist_excludes_all = allowlist_matches_nothing(&new_config, &new_catalog);
            }
            cat.models = new_catalog;
        }

        let preferred_changed = new_preferred != old_preferred && new_preferred.is_some();
        let mut campaign_defaults = std::collections::HashSet::new();
        if new_config.models.default_is_campaign_driven
            && let Some(d) = &new_preferred
        {
            campaign_defaults.insert(d.clone());
        }
        if old_default_is_campaign && let Some(d) = &old_preferred {
            campaign_defaults.insert(d.clone());
        }
        let campaign_only_flip =
            is_campaign_only_flip(&old_preferred, &new_preferred, &campaign_defaults);
        let current_still_ok = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            let cur = self.inner.current_model_id.read();
            models
                .get(cur.0.as_ref())
                .is_some_and(|e| e.info.user_selectable)
        };
        if preferred_changed && !(campaign_only_flip && current_still_ok) {
            self.reselect_default_model(&new_config);
        } else {
            self.reselect_current_model_if_missing(&new_config);
        }

        self.notify_models_updated();
    }

    /// [`Self::apply_config`] plus an unconditional default re-resolve, for remote-settings arrival while no session exists.
    pub(crate) fn apply_config_reselecting_default(&self, new_config: config::Config) {
        self.apply_config(new_config.clone());
        self.reselect_default_model(&new_config);
        self.notify_models_updated();
    }

    pub fn models(&self) -> IndexMap<String, ModelEntry> {
        self.inner.catalog.read().models.clone()
    }

    /// One name without cloning the catalog, for callers on a hot path.
    pub fn display_name(&self, id: &str) -> Option<String> {
        self.inner
            .catalog
            .read()
            .models
            .get(id)
            .and_then(|entry| entry.info.name.clone())
    }

    pub fn endpoints(&self) -> config::EndpointsConfig {
        self.inner.cfg.read().endpoints.clone()
    }

    /// [`models_fetch_enabled`] for this manager's endpoints and current login.
    pub(crate) fn is_models_fetch_enabled(&self) -> bool {
        models_fetch_enabled(
            &self.inner.cfg.read().endpoints,
            self.inner.auth_manager.current_or_expired().as_ref(),
        )
    }

    /// Does the current credential grant access to OAuth-only models?
    fn is_session_auth(&self) -> bool {
        self.inner
            .auth_manager
            .current_or_expired()
            .is_some_and(|a| a.is_session_auth())
    }

    /// The picker projection of the catalog (`ModelInfo::is_picker_eligible`) in ACP wire form.
    pub fn available(&self) -> IndexMap<acp::ModelId, acp::ModelInfo> {
        let is_session_auth = self.is_session_auth();
        available_models(&self.inner.catalog.read().models, is_session_auth)
    }

    pub(crate) fn task_model_error(&self, requested: &str) -> Option<String> {
        let is_session_auth = self.is_session_auth();
        let cat = self.inner.catalog.read();
        let models = &cat.models;
        task_model_error_for_catalog(requested, models, is_session_auth)
    }

    /// One lock read, so ids, families, and the fetch state come from one catalog generation.
    pub(crate) fn task_model_catalog_snapshot(
        &self,
        remote_fetch_enabled: bool,
    ) -> TaskModelCatalogSnapshot {
        let is_session_auth = self.is_session_auth();
        let cat = self.inner.catalog.read();
        TaskModelCatalogSnapshot {
            eligible: cat
                .models
                .iter()
                .filter(|(_, e)| e.info.is_picker_eligible(is_session_auth))
                .map(|(id, e)| EligibleTaskModel {
                    id: id.clone(),
                    model_family: e.info.model_family.clone(),
                })
                .collect(),
            authority: if cat.has_fetched_real_catalog || !remote_fetch_enabled {
                CatalogAuthority::Complete
            } else {
                CatalogAuthority::Provisional
            },
        }
    }

    /// Whether a catalog fetch or a catalog retry sequence runs now.
    pub(crate) fn catalog_fetch_running(&self) -> bool {
        self.inner.fetches_in_flight.load(Ordering::Acquire) > 0
            || self.inner.retry_in_flight.load(Ordering::Acquire)
    }

    pub fn current_model_id(&self) -> acp::ModelId {
        self.inner.current_model_id.read().clone()
    }

    pub(crate) fn set_current_model_id(&self, id: acp::ModelId) {
        self.inner
            .user_selected_model
            .store(true, Ordering::Relaxed);
        self.set_current_model_id_internal(id);
    }

    fn set_current_model_id_internal(&self, id: acp::ModelId) {
        let changed = {
            let mut cur = self.inner.current_model_id.write();
            let changed = *cur != id;
            *cur = id;
            changed
        };
        if changed {
            self.inner
                .model_switch_watch
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Per-model Layer-3 LazinessDetector config for `model_id` (disabled default when absent).
    pub(crate) fn laziness_detector_for(
        &self,
        model_id: &str,
    ) -> config::LazinessDetectorPerModelConfig {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .map(|e| e.info().laziness_detector.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn insert_test_entry(&self, id: impl Into<String>, entry: ModelEntry) {
        self.inner.catalog.write().models.insert(id.into(), entry);
    }

    /// Replace the models autodetected from the `[model_providers.*]` listings
    /// and notify every connected model selector. The xAI catalog is untouched,
    /// so a provider's listing expands the picker rather than replacing it.
    pub(crate) fn set_provider_models(
        &self,
        models: IndexMap<String, crate::agent::model_provider_discovery::DiscoveredModel>,
    ) {
        *self.inner.provider_models.write() = models;
        let cfg = self.inner.cfg.read().clone();
        let prefetched = self.inner.catalog.read().prefetched.clone();
        self.rebuild(&cfg, prefetched);
        // The default resolved at startup could not see these models. A
        // configured default that names one of them fell back to another model.
        if self.inner.user_selected_model.load(Ordering::Relaxed) {
            self.reselect_current_model_if_missing(&cfg);
        } else {
            self.reselect_default_model(&cfg);
        }
        self.notify_models_updated();
    }

    /// Replace the embedding models the provider listings named. `true` when the list changed.
    /// It notifies nobody: the caller pushes the model state.
    pub(crate) fn set_embedding_models(
        &self,
        models: Vec<crate::agent::model_provider_discovery::ListedEmbeddingModel>,
    ) -> bool {
        let mut known = self.inner.embedding_models.write();
        let changed = *known != models;
        *known = models;
        changed
    }

    /// The embedding models of the configured providers, the automatic choice first.
    /// A provider that a config reload removed gives none.
    pub(crate) fn embedding_models(
        &self,
    ) -> Vec<crate::agent::model_provider_discovery::ListedEmbeddingModel> {
        let cfg = self.inner.cfg.read();
        self.inner
            .embedding_models
            .read()
            .iter()
            .filter(|model| cfg.model_providers.contains_key(&model.provider_id))
            .cloned()
            .collect()
    }

    /// Read the config this manager resolves models against, with no clone of it.
    pub(crate) fn with_config<T>(&self, read: impl FnOnce(&config::Config) -> T) -> T {
        read(&self.inner.cfg.read())
    }

    /// Record the embedding choice of a reloaded memory config. Each running session reads
    /// it at its next recall, so a model picked in the settings applies with no restart.
    pub(crate) fn set_configured_embedding(
        &self,
        embedding: &crate::config::MemoryEmbeddingConfig,
    ) {
        let model = embedding.model.clone().filter(|model| !model.is_empty());
        self.inner.reloaded_embedding_model.set(model.clone());
        *self.inner.configured_embedding.write() = Some(ConfiguredEmbedding {
            model,
            own_endpoint: embedding.base_url.is_some(),
        });
    }

    /// The model of the last memory config reload, for a memory backend to read at each
    /// embedding call.
    pub(crate) fn reloaded_embedding_model(&self) -> xai_grok_memory::ReloadedEmbeddingModel {
        self.inner.reloaded_embedding_model.clone()
    }

    /// The embedding choice of the last config reload.
    pub(crate) fn configured_embedding(&self) -> Option<ConfiguredEmbedding> {
        self.inner.configured_embedding.read().clone()
    }

    /// What the memory settings picker offers: the listed embedding models, and each provider
    /// that can take a model by name.
    pub(crate) fn embedding_catalog(&self) -> crate::extensions::memory::EmbeddingCatalog {
        use crate::agent::model_provider_discovery::embedding_base_url;
        use crate::extensions::memory::{EmbeddingModelChoice, EmbeddingProviderChoice};
        let host = |base_url: &str| {
            xai_grok_sampling_types::endpoint_host(base_url).unwrap_or_else(|| base_url.to_owned())
        };
        let models = self
            .embedding_models()
            .into_iter()
            .map(|found| EmbeddingModelChoice {
                id: found.key(),
                endpoint: host(&found.base_url),
                model: found.model,
                provider: found.provider_id,
                local: found.local,
            })
            .collect();
        let cfg = self.inner.cfg.read();
        let providers = cfg
            .model_providers
            .iter()
            .filter_map(|(id, provider)| {
                Some(EmbeddingProviderChoice {
                    id: id.clone(),
                    endpoint: host(&embedding_base_url(provider)?),
                    local: provider.dialect().is_local_runtime(),
                })
            })
            .collect();
        crate::extensions::memory::EmbeddingCatalog { models, providers }
    }

    /// `state`, with the embedding catalog in its `_meta`. The memory settings picker reads it.
    pub(crate) fn with_embedding_models(
        &self,
        mut state: acp::SessionModelState,
    ) -> acp::SessionModelState {
        let catalog = self.embedding_catalog();
        if catalog.is_empty() {
            return state;
        }
        if let Ok(value) = serde_json::to_value(catalog) {
            state.meta.get_or_insert_with(Default::default).insert(
                crate::extensions::memory::EMBEDDING_CATALOG_META_KEY.to_owned(),
                value,
            );
        }
        state
    }

    /// Mark the provider listings as in flight, until the returned guard drops.
    pub(crate) fn begin_provider_discovery(&self) -> ProviderDiscoveryGuard {
        self.inner.provider_discovery_settled.send_replace(false);
        ProviderDiscoveryGuard(self.inner.clone())
    }

    /// Wait until the provider listings are in the catalog. Each listing has
    /// its own fetch timeout, so this wait ends.
    pub(crate) async fn wait_for_provider_discovery(&self) {
        let mut settled = self.inner.provider_discovery_settled.subscribe();
        let _ = settled.wait_for(|s| *s).await;
    }

    /// Update which provider-discovered models are resident in VRAM. Writes
    /// through `provider_models` so a later catalog rebuild keeps the answer.
    /// Pushes to the client ONLY when a dot changed: the poll runs every few
    /// seconds. A models-updated push per tick would redraw the picker of
    /// every connected client for nothing.
    pub(crate) fn apply_local_residency(&self, residency: &IndexMap<String, bool>) {
        if residency.is_empty() {
            return;
        }
        let changed = {
            let mut provider_models = self.inner.provider_models.write();
            let mut changed = false;
            for (key, loaded) in residency {
                if let Some(model) = provider_models.get_mut(key)
                    && model.loaded_in_vram != Some(*loaded)
                {
                    model.loaded_in_vram = Some(*loaded);
                    changed = true;
                }
            }
            changed
        };
        if !changed {
            return;
        }
        let cfg = self.inner.cfg.read().clone();
        let prefetched = self.inner.catalog.read().prefetched.clone();
        self.rebuild(&cfg, prefetched);
        self.notify_models_updated();
    }

    #[cfg(test)]
    pub(crate) fn settle_first_catalog_for_tests(&self, ready: bool) {
        self.inner.catalog_progress.send_replace(if ready {
            CatalogProgress::Ready
        } else {
            CatalogProgress::Failed
        });
    }

    pub(crate) fn current_reasoning_effort(&self) -> Option<ReasoningEffort> {
        *self.inner.current_reasoning_effort.read()
    }

    pub(crate) fn set_current_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        *self.inner.current_reasoning_effort.write() = effort;
    }

    /// Run `f` on the [`ModelEntry`] for `model_id` (catalog key or wire name); `None` if absent.
    fn with_catalog_entry<T>(&self, model_id: &str, f: impl FnOnce(&ModelEntry) -> T) -> Option<T> {
        let cat = self.inner.catalog.read();
        let models = &cat.models;
        let key = resolve_catalog_key(models, &acp::ModelId::new(model_id))?;
        models.get(key.0.as_ref()).map(f)
    }

    /// The catalog key of the entry a session sends to. See
    /// [`resolve_route_catalog_key`].
    pub(crate) fn route_catalog_key(&self, model: &str, base_url: &str) -> Option<acp::ModelId> {
        resolve_route_catalog_key(&self.inner.catalog.read().models, model, base_url)
    }

    /// The catalog window of the entry a session sends to, and whether config
    /// or a listing pinned it. `model` is the id the session sends and
    /// `base_url` is where it sends it. The model id alone can name another
    /// provider's entry, with that provider's limit.
    pub(crate) fn route_context_window(
        &self,
        model: &str,
        base_url: &str,
    ) -> Option<(std::num::NonZeroU64, bool)> {
        let cat = self.inner.catalog.read();
        let key = resolve_route_catalog_key(&cat.models, model, base_url)?;
        cat.models
            .get(key.0.as_ref())
            .map(|e| (e.info().context_window, e.info().context_window_pinned))
    }

    /// The window a config block or a listing set for the entry a session sends
    /// to. A guess at run time must not replace it.
    pub(crate) fn pinned_route_context_window(
        &self,
        model: &str,
        base_url: &str,
    ) -> Option<std::num::NonZeroU64> {
        self.route_context_window(model, base_url)
            .and_then(|(cw, pinned)| pinned.then_some(cw))
    }

    /// Whether `model_id` is served by the same endpoint, backend, and session auth as a config already built for another model.
    /// Only then can a request swap in `model_id` without rebuilding the client.
    pub(crate) fn model_shares_route(
        &self,
        model_id: &str,
        base_url: &str,
        api_backend: &xai_grok_sampling_types::ApiBackend,
    ) -> bool {
        let base_url = base_url.trim_end_matches('/');
        self.with_catalog_entry(model_id, |e| {
            !e.has_own_credentials()
                && e.info().api_backend == *api_backend
                && (e.info().base_url.trim_end_matches('/') == base_url
                    || e.api_base_url
                        .as_deref()
                        .is_some_and(|u| u.trim_end_matches('/') == base_url))
        })
        .unwrap_or(false)
    }

    pub(crate) fn model_supports_reasoning_effort(&self, model_id: &str) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().supports_reasoning_effort)
            .unwrap_or(false)
    }

    /// Looks `model_id` up in the catalog, then returns the id that model sends at this effort.
    pub(crate) fn model_for_effort(
        &self,
        model_id: &str,
        effort: ReasoningEffort,
    ) -> Option<String> {
        self.with_catalog_entry(model_id, |e| e.info().model_at(effort).to_string())
    }

    pub(crate) fn model_default_reasoning_effort(&self, model_id: &str) -> Option<ReasoningEffort> {
        self.with_catalog_entry(model_id, |e| e.info().reasoning_effort)
            .flatten()
    }

    /// The raw catalog `reasoning_efforts` list for `model_id` with no fallback.
    pub(crate) fn model_reasoning_efforts(&self, model_id: &str) -> Vec<ReasoningEffortOption> {
        self.with_catalog_entry(model_id, |e| e.info().reasoning_efforts.clone())
            .unwrap_or_default()
    }

    pub(crate) fn model_supports_reasoning_effort_value(
        &self,
        model_id: &str,
        effort: ReasoningEffort,
    ) -> bool {
        let options = self.model_reasoning_efforts(model_id);
        if options.is_empty() {
            return self.model_supports_reasoning_effort(model_id)
                && matches!(
                    effort,
                    ReasoningEffort::Low
                        | ReasoningEffort::Medium
                        | ReasoningEffort::High
                        | ReasoningEffort::Xhigh
                );
        }
        options.iter().any(|option| option.value == effort)
    }

    pub(crate) fn model_supports_context_window(
        &self,
        model_id: &str,
        window: std::num::NonZeroU64,
    ) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().supports_context_window(window))
            .unwrap_or(false)
    }

    pub(crate) fn model_supports_backend_search(&self, model_id: &str) -> bool {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .map(|e| e.info().supports_backend_search)
            .unwrap_or(false)
    }

    pub(crate) fn model_compactions_remaining(
        &self,
        model_id: &str,
    ) -> Option<xai_grok_sampling_types::CompactionsRemaining> {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .and_then(|e| e.info().compactions_remaining)
    }

    pub(crate) fn model_compaction_at_tokens(
        &self,
        model_id: &str,
    ) -> Option<xai_grok_sampling_types::CompactionAtTokens> {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .and_then(|e| e.info().compaction_at_tokens)
    }

    /// Catalog opt-in to display the served-checkpoint fingerprint for this model.
    pub(crate) fn model_show_model_fingerprint(&self, model_id: &str) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().show_model_fingerprint)
            .unwrap_or(false)
    }

    pub(crate) fn prompt_suggest_model_pin(&self) -> crate::config::PromptSuggestModelPin {
        self.inner.cfg.read().prompt_suggest_model_pin.clone()
    }

    /// The catalog key `model_id` resolves to, as a config key or a routing slug.
    pub(crate) fn catalog_key(&self, model_id: &str) -> Option<acp::ModelId> {
        resolve_catalog_key(
            &self.inner.catalog.read().models,
            &acp::ModelId::new(model_id),
        )
    }

    /// Whether `model_id` resolves in the current catalog, as a config key or a routing slug.
    pub(crate) fn model_in_catalog(&self, model_id: &str) -> bool {
        self.catalog_key(model_id).is_some()
    }

    #[cfg(test)]
    fn prefetched(&self) -> Option<IndexMap<String, ModelEntry>> {
        self.inner.catalog.read().prefetched.clone()
    }

    #[cfg(test)]
    fn has_fetched_real_catalog(&self) -> bool {
        self.inner.catalog.read().has_fetched_real_catalog
    }

    /// Wait, bounded by one auth refresh plus one fetch, for the first fetch outcome; never triggers a fetch.
    pub(crate) async fn wait_for_first_catalog(&self, remote_fetch_enabled: bool) -> bool {
        const BUDGET: std::time::Duration = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT
            .saturating_add(crate::http::STARTUP_FETCH_TIMEOUT);
        let mut progress = self.inner.catalog_progress.subscribe();
        match *progress.borrow() {
            CatalogProgress::Ready => return true,
            CatalogProgress::Failed => return false,
            CatalogProgress::Pending => {}
        }
        if !remote_fetch_enabled {
            return false;
        }
        // Signed out with a session-only endpoint: no fetch is coming.
        if *self.inner.fetch_auth.read() == ModelFetchAuth::Session
            && self.inner.auth_manager.current_or_expired().is_none()
        {
            return false;
        }
        // Attempts latch `Failed` on exit, so pending plus idle means none started.
        if self.inner.fetches_in_flight.load(Ordering::Acquire) == 0 {
            return *progress.borrow() == CatalogProgress::Ready;
        }
        matches!(
            tokio::time::timeout(BUDGET, progress.wait_for(|p| *p != CatalogProgress::Pending))
                .await,
            Ok(Ok(p)) if *p == CatalogProgress::Ready
        )
    }

    // ── Mutations ───────────────────────────────────────────────────

    /// Fold every additive provider catalog onto `base`, in registration order.
    /// One place, so a provider cannot be merged on some paths and dropped on
    /// others.
    fn with_additive_catalogs(
        &self,
        cfg: &config::Config,
        base: IndexMap<String, ModelEntry>,
    ) -> IndexMap<String, ModelEntry> {
        // Resolved against THIS config, so a reloaded `[model.<id>]` block that
        // claims a discovered model is merged with the listing on the spot.
        let discovered = crate::agent::model_provider_discovery::resolve_discovered_models(
            cfg,
            &self.inner.provider_models.read(),
        );
        let mut catalog = merge_additive_catalog(cfg, base, &discovered.entries);
        let endpoints = self.endpoints_by_catalog_key(&discovered.catalog_keys);
        model_endpoints::add_pinned_entries(cfg, &mut catalog, &self.inner.pins.read(), &endpoints);
        apply_favorites(cfg, &mut catalog);
        catalog
    }

    fn endpoints_by_catalog_key(
        &self,
        catalog_keys: &IndexMap<String, String>,
    ) -> EndpointsByModel {
        self.inner
            .model_endpoints
            .read()
            .iter()
            .filter_map(|(listed, endpoints)| {
                Some((catalog_keys.get(listed)?.clone(), endpoints.clone()))
            })
            .collect()
    }

    /// The endpoints of every model a client can pick, by catalog key.
    pub(crate) fn endpoint_catalog(&self) -> ModelEndpointCatalog {
        let discovered = crate::agent::model_provider_discovery::resolve_discovered_models(
            &self.inner.cfg.read(),
            &self.inner.provider_models.read(),
        );
        let mut endpoints = self.endpoints_by_catalog_key(&discovered.catalog_keys);
        let cat = self.inner.catalog.read();
        endpoints.retain(|key, _| {
            cat.models
                .get(key)
                .is_some_and(|entry| entry.info.user_selectable && !entry.info.hidden)
        });
        ModelEndpointCatalog {
            endpoints,
            complete: self.inner.model_endpoints_complete.load(Ordering::Acquire),
        }
    }

    /// Read the endpoint listings of the discovered models, then tell the clients.
    pub(crate) async fn load_model_endpoints(&self, cache_path: &std::path::Path) {
        let cfg = self.inner.cfg.read().clone();
        let models = self.inner.provider_models.read().clone();
        let found = model_endpoints::fetch_endpoints(&cfg, &models, cache_path).await;
        let count = found.len();
        *self.inner.model_endpoints.write() = found;
        self.inner
            .model_endpoints_complete
            .store(true, Ordering::Release);
        if count == 0 {
            // A client that asked too early learns here that nothing more comes.
            self.notify_models_updated();
            return;
        }
        tracing::info!(
            models = count,
            "read the upstream endpoints of listed models"
        );
        // The config can change while the requests run.
        let cfg = self.inner.cfg.read().clone();
        let prefetched = self.inner.catalog.read().prefetched.clone();
        self.rebuild(&cfg, prefetched);
        self.reselect_current_model_if_missing(&cfg);
        self.notify_models_updated();
    }

    /// Put the entry of a pinned id in the catalog. Returns whether `id` names an entry now.
    /// A plain id needs none, so it gives `false`.
    pub(crate) fn ensure_pinned(&self, id: &str) -> bool {
        let Some((plain, tag)) = split_pinned_model(id) else {
            return false;
        };
        if self.catalog_key(id).is_some() {
            return true;
        }
        let Some(plain_key) = self.catalog_key(plain) else {
            return false;
        };
        let pin = pin_model(plain_key.0.as_ref(), tag);
        self.inner.pins.write().insert(pin.clone());
        let cfg = self.inner.cfg.read().clone();
        let prefetched = self.inner.catalog.read().prefetched.clone();
        self.rebuild(&cfg, prefetched);
        if self.catalog_key(&pin).is_none() {
            self.inner.pins.write().remove(&pin);
            return false;
        }
        self.notify_models_updated();
        true
    }

    /// Why a pinned id names no entry, for the user. `None` for a plain id.
    pub(crate) fn pin_error(&self, id: &str) -> Option<String> {
        let (plain, tag) = split_pinned_model(id)?;
        let Some(plain_key) = self.catalog_key(plain) else {
            return Some(format!("unknown model id `{plain}`"));
        };
        let key = plain_key.0.as_ref();
        let listed = self.endpoint_catalog().endpoints;
        Some(
            model_endpoints::unknown_tag_error(key, tag, listed.get(key))
                .unwrap_or_else(|| format!("`{key}` has no usable endpoint `{tag}`")),
        )
    }

    fn rebuild(&self, cfg: &config::Config, prefetched: Option<IndexMap<String, ModelEntry>>) {
        let base = resolve_model_catalog(cfg, prefetched);
        self.inner.catalog.write().models = self.with_additive_catalogs(cfg, base);
    }

    /// Reset to this identity's bundled catalog and reselect a valid default.
    fn rebuild_bundled(&self, cfg: &config::Config) {
        self.rebuild(cfg, None);
        self.reselect_current_model_if_missing(cfg);
    }

    pub(crate) async fn refresh_if_new_etag(&self, etag: String) {
        let same_etag = {
            let cat = self.inner.catalog.read();
            cat.etag.as_deref() == Some(etag.as_str())
        };
        if same_etag {
            self.inner.cache.renew_ttl(&self.cache_scope()).await;
            return;
        }
        tracing::info!(etag = %etag, "models etag changed, refreshing");
        self.spawn_fetch(Some(etag));
    }

    /// Auth identity changed: invalidate the disk cache and refresh the catalog.
    pub(crate) async fn on_auth_changed(&self) {
        let config = self.inner.cfg.read().clone();
        crate::agent::init::update_telemetry_config(&config, &self.inner.auth_manager);
        self.inner.cache.invalidate();
        // Fetches and the etag from the previous identity are stale now.
        {
            let mut cat = self.inner.catalog.write();
            cat.generation += 1;
            cat.etag = None;
        }
        let has_session = self.inner.auth_manager.current_or_expired().is_some();
        let fetch_auth = ModelFetchAuth::resolve(&config.endpoints, has_session);
        *self.inner.fetch_auth.write() = fetch_auth;
        // No session but the endpoint needs one: a fetch would 401, so skip it and reset to this identity's bundled catalog
        if !has_session && fetch_auth == ModelFetchAuth::Session {
            self.clear();
            self.rebuild_bundled(&config);
            // No fetch is coming; wake parked waiters. Lock and gate like every other outcome publish.
            {
                let _cat = self.inner.catalog.read();
                self.inner.catalog_progress.send_if_modified(|p| {
                    let pending = *p == CatalogProgress::Pending;
                    if pending {
                        *p = CatalogProgress::Failed;
                    }
                    pending
                });
            }
            self.notify_models_updated();
            return;
        }

        let remote_fetch_enabled = self.is_models_fetch_enabled();
        self.fetch_and_apply_inner(remote_fetch_enabled).await;

        let needs_bundled_fallback = {
            let cat = self.inner.catalog.read();
            !cat.has_fetched_real_catalog && cat.prefetched.is_none()
        };
        if needs_bundled_fallback {
            if remote_fetch_enabled {
                xai_grok_telemetry::unified_log::warn(
                    "model catalog: falling back to bundled defaults only",
                    None,
                    Some(serde_json::json!({
                        "trigger": "on_auth_changed",
                        "had_real_catalog": false,
                    })),
                );
            } else {
                tracing::debug!("model catalog: bundled defaults in use (remote_fetch disabled)");
            }
            self.rebuild_bundled(&config);

            if remote_fetch_enabled {
                self.spawn_catalog_retry(remote_fetch_enabled);
            }
        }

        self.notify_models_updated();
    }

    pub(crate) fn notify_models_updated(&self) {
        let available = self.available();
        let current = self.current_model_id();
        let count = available.len();
        xai_grok_telemetry::unified_log::info(
            "model catalog: notifying clients",
            None,
            Some(serde_json::json!({
                "model_count": count,
                "current_model_id": current.0.as_ref(),
            })),
        );
        if let Some(ref gw) = *self.inner.gateway.read() {
            let model_state = self.with_embedding_models(acp::SessionModelState::new(
                current,
                available.values().cloned().collect(),
            ));
            if let Ok(params) = serde_json::value::to_raw_value(&model_state) {
                gw.forward_fire_and_forget(acp::ExtNotification::new(
                    "example.invalid/models/update",
                    params.into(),
                ));
            }
        }
    }

    /// Hot-reload the catalog from `~/.grok/models_cache.json` after an external write (config-watcher detected).
    pub(crate) fn reload_from_disk_cache(&self) {
        self.reload_from_cache_manager(&self.inner.cache);
    }

    fn reload_from_cache_manager(&self, cache: &ModelsCacheManager) {
        let Some(cached) = cache.load_fresh(&self.cache_scope()) else {
            tracing::debug!("models cache changed on disk but is not loadable; ignoring");
            return;
        };

        let same_content = {
            let cat = self.inner.catalog.read();
            cat.prefetched.as_ref().is_some_and(|current| {
                serde_json::to_string(current).ok() == serde_json::to_string(&cached.models).ok()
            })
        };
        if same_content {
            if cached.etag.is_some() {
                self.inner.catalog.write().etag = cached.etag;
            }
            tracing::debug!("models cache changed on disk but catalog is identical; skipping");
            return;
        }

        let cfg = self.inner.cfg.read().clone();
        let count = cached.models.len();
        self.apply_catalog(&cfg, cached.models, cached.etag);
        tracing::info!(count, "model catalog hot-reloaded from disk cache");
        xai_grok_telemetry::unified_log::info(
            "model catalog: reloaded from external disk-cache write",
            None,
            Some(serde_json::json!({ "model_count": count })),
        );
        self.notify_models_updated();
    }

    fn spawn_catalog_retry(&self, remote_fetch_enabled: bool) {
        self.spawn_catalog_retry_with_backoff(
            remote_fetch_enabled,
            crate::tools::retry::BackoffConfig::new(5, 5_000, 60_000),
        );
    }

    /// [`Self::spawn_catalog_retry`] with an injectable backoff (fast in tests).
    fn spawn_catalog_retry_with_backoff(
        &self,
        remote_fetch_enabled: bool,
        backoff: crate::tools::retry::BackoffConfig,
    ) {
        if !remote_fetch_enabled {
            return;
        }
        if self
            .inner
            .retry_in_flight
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            tracing::debug!("model catalog retry already in flight, skipping");
            return;
        }

        // The whole retry sequence is one attempt to waiters.
        let attempt = FetchAttemptGuard::begin(&self.inner);
        let mgr = self.clone();
        xai_spawn::spawn(async move {
            let _attempt = attempt;
            let _retry_guard = RetryInFlightGuard(mgr.inner.clone());
            let result = crate::tools::retry::execute_with_backoff(
                &backoff,
                || {
                    let mgr = mgr.clone();
                    async move {
                        if mgr.inner.catalog.read().has_fetched_real_catalog {
                            return Ok(());
                        }

                        mgr.fetch_and_apply().await;

                        if mgr.inner.catalog.read().has_fetched_real_catalog {
                            Ok(())
                        } else {
                            Err("model catalog fetch returned no models")
                        }
                    }
                },
                |attempt, max_retries, delay| async move {
                    xai_grok_telemetry::unified_log::warn(
                        "model catalog: retry scheduled",
                        None,
                        Some(serde_json::json!({
                            "attempt": attempt,
                            "max_retries": max_retries,
                            "delay_ms": delay.as_millis() as u64,
                        })),
                    );
                },
            )
            .await;

            match result {
                Ok(()) => {
                    let count = mgr.available().len();
                    xai_grok_telemetry::unified_log::info(
                        "model catalog: retry succeeded",
                        None,
                        Some(serde_json::json!({ "model_count": count })),
                    );
                    mgr.notify_models_updated();
                }
                Err(e) => {
                    xai_grok_telemetry::unified_log::warn(
                        "model catalog: all retries exhausted",
                        None,
                        Some(serde_json::json!({ "error": e })),
                    );
                }
            }
        });
    }

    /// One-shot background catalog refresh after readiness; no-op when a fresh disk cache already loaded a real catalog.
    pub fn spawn_background_refresh(&self) {
        self.spawn_background_refresh_inner(self.is_models_fetch_enabled());
    }

    fn spawn_background_refresh_inner(&self, remote_fetch_enabled: bool) {
        if self.inner.catalog.read().has_fetched_real_catalog {
            tracing::debug!(
                "skipping startup background model refresh: fresh cache already loaded"
            );
            return;
        }
        self.spawn_catalog_retry(remote_fetch_enabled);
    }

    /// Refresh the model catalog on every auth token refresh.
    pub fn start_auth_refresh_watcher(&self, notify: Arc<tokio::sync::Notify>) {
        let mgr = self.clone();
        let had_catalog_at_start = self.inner.catalog.read().has_fetched_real_catalog;
        xai_grok_telemetry::unified_log::info(
            "model catalog: auth refresh watcher started",
            None,
            Some(serde_json::json!({
                "had_real_catalog": had_catalog_at_start,
                "model_count": self.available().len(),
            })),
        );
        xai_spawn::spawn(async move {
            loop {
                notify.notified().await;
                if !mgr.is_models_fetch_enabled() {
                    tracing::debug!(
                        "model catalog: auth refresh watcher skipped (remote_fetch disabled)"
                    );
                    continue;
                }
                let had_catalog = mgr.inner.catalog.read().has_fetched_real_catalog;
                let old_count = mgr.available().len();
                xai_grok_telemetry::unified_log::info(
                    "model catalog: auth refresh watcher triggered",
                    None,
                    Some(serde_json::json!({
                        "had_real_catalog": had_catalog,
                        "model_count_before": old_count,
                    })),
                );
                mgr.fetch_and_apply().await;
                let has_catalog = mgr.inner.catalog.read().has_fetched_real_catalog;
                let new_count = mgr.available().len();
                if has_catalog {
                    if !had_catalog || new_count != old_count {
                        xai_grok_telemetry::unified_log::info(
                            "model catalog: auth refresh watcher updated catalog",
                            None,
                            Some(serde_json::json!({
                                "model_count_before": old_count,
                                "model_count_after": new_count,
                                "was_recovery": !had_catalog,
                            })),
                        );
                    }
                    mgr.notify_models_updated();
                } else {
                    xai_grok_telemetry::unified_log::warn(
                        "model catalog: auth refresh watcher fetch failed",
                        None,
                        Some(serde_json::json!({
                            "model_count": old_count,
                        })),
                    );
                }
            }
        });
    }

    /// Wipe in-memory state so a previous identity's catalog doesn't leak.
    fn clear(&self) {
        // The additive provider's models are not this identity's to wipe.
        let cfg = self.inner.cfg.read().clone();
        let models = self.with_additive_catalogs(&cfg, IndexMap::new());
        {
            let mut cat = self.inner.catalog.write();
            let generation = cat.generation + 1;
            *cat = CatalogState {
                models,
                ..Default::default()
            };
            cat.generation = generation;
            self.inner
                .catalog_progress
                .send_replace(CatalogProgress::Pending);
        }
        // A new identity starts fresh: drop the prior user's pick so its first catalog reselects that identity's default
        self.inner
            .user_selected_model
            .store(false, Ordering::Relaxed);
    }

    /// Build a `SamplingConfig` from the current model and auth state.
    pub fn sampling_config(&self) -> SamplingConfig {
        let config = self.inner.cfg.read().clone();
        let auth_manager = self.inner.auth_manager.as_ref();
        let current_model_id = self.current_model_id();
        let all_models = self.models();
        let missing;
        let current_model = match all_models.get(current_model_id.0.as_ref()) {
            Some(m) => m,
            None => {
                // Never swap in another model: its URL is one the user did not pick.
                tracing::error!(
                    model = %current_model_id.0,
                    "the selected model is not in the catalog; no request will be sent"
                );
                missing = ModelEntry::unreachable(current_model_id.0.as_ref());
                &missing
            }
        };

        let session_auth = auth_manager.current_or_expired();
        let credentials =
            resolve_credentials(current_model, session_auth.as_ref().map(|a| a.key.as_str()));

        sampling_config_for_model(
            current_model,
            credentials,
            config.endpoints.alpha_test_key.clone(),
            config.client_version.clone(),
            None,
        )
    }

    /// The disk-cache scope for this manager's live endpoints, fetch auth, and
    /// credential, matching the scope the prefetch wrote under.
    fn cache_scope(&self) -> ModelsCacheScope {
        let endpoints = self.inner.cfg.read().endpoints.clone();
        let fetch_auth = *self.inner.fetch_auth.read();
        resolve_models_cache_scope(
            &endpoints,
            fetch_auth,
            self.inner.auth_manager.current_or_expired().as_ref(),
        )
    }

    /// A hung IdP on a cold cache degrades to a session-less fetch instead of stalling boot; the catalog stays and the next refresh retries.
    async fn bounded_startup_auth(auth_manager: &Arc<AuthManager>) -> Option<GrokAuth> {
        Self::bounded_auth_refresh(async { auth_manager.auth().await.ok() }).await
    }

    /// Bounds an auth-refresh future to `STARTUP_AUTH_REFRESH_TIMEOUT`, yielding `None` on timeout.
    /// Split out so the timeout contract is unit-testable without a live IdP.
    async fn bounded_auth_refresh<F>(fut: F) -> Option<GrokAuth>
    where
        F: std::future::Future<Output = Option<GrokAuth>>,
    {
        match tokio::time::timeout(crate::http::STARTUP_AUTH_REFRESH_TIMEOUT, fut).await {
            Ok(auth) => auth,
            Err(_) => {
                tracing::warn!(
                    timeout_secs = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT.as_secs(),
                    "model catalog: auth refresh timed out; fetching without a fresh session"
                );
                xai_grok_telemetry::unified_log::warn(
                    "model catalog: the auth refresh timed out",
                    None,
                    Some(serde_json::json!({
                        "timeout_secs": crate::http::STARTUP_AUTH_REFRESH_TIMEOUT.as_secs(),
                    })),
                );
                None
            }
        }
    }

    fn spawn_fetch(&self, new_etag: Option<String>) {
        self.spawn_fetch_inner(new_etag, self.is_models_fetch_enabled());
    }

    fn spawn_fetch_inner(&self, new_etag: Option<String>, remote_fetch_enabled: bool) {
        if !remote_fetch_enabled {
            tracing::info!("model catalog refresh skipped: remote_fetch disabled");
            return;
        }
        if self
            .inner
            .refresh_in_flight
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            tracing::debug!("model catalog refresh already in flight, skipping");
            return;
        }
        // Generation first: an identity change after this point fails the apply fence instead of publishing an old-credential fetch
        let attempt = FetchAttemptGuard::begin(&self.inner);
        let generation = attempt.generation;
        let cfg = self.inner.cfg.read().clone();
        let endpoints = cfg.endpoints.clone();
        let fetch_auth = *self.inner.fetch_auth.read();
        let auth_manager = self.inner.auth_manager.clone();
        let endpoint = self.inner.endpoint.clone();
        let mgr = self.clone();

        xai_spawn::spawn(async move {
            let _attempt = attempt;
            let _refresh_guard = RefreshInFlightGuard(mgr.inner.clone());
            let auth = Self::bounded_startup_auth(&auth_manager).await;
            let new_prefetched = match tokio::time::timeout(
                crate::http::STARTUP_FETCH_TIMEOUT,
                endpoint.fetch_models(endpoints, auth, fetch_auth),
            )
            .await
            {
                Ok(models) => models,
                Err(_) => {
                    tracing::warn!("etag-triggered model refresh timed out");
                    None
                }
            };
            if !mgr.apply_refresh_result_fenced(&cfg, new_prefetched, new_etag, generation) {
                return;
            }
            tracing::info!("models manager refreshed");
            mgr.notify_models_updated();
        });
    }

    async fn fetch_and_apply(&self) {
        self.fetch_and_apply_inner(self.is_models_fetch_enabled())
            .await
    }

    async fn fetch_and_apply_inner(&self, remote_fetch_enabled: bool) {
        if !remote_fetch_enabled {
            tracing::info!("model catalog refresh skipped: remote_fetch disabled");
            return;
        }
        let attempt = FetchAttemptGuard::begin(&self.inner);
        let generation = attempt.generation;
        let auth = Self::bounded_startup_auth(&self.inner.auth_manager).await;
        let has_auth = auth.is_some();
        let fetch_auth = *self.inner.fetch_auth.read();
        let cfg = self.inner.cfg.read().clone();
        xai_grok_telemetry::unified_log::info(
            "model catalog: fetching",
            None,
            Some(serde_json::json!({
                "has_auth": has_auth,
                "fetch_auth": format!("{fetch_auth:?}"),
            })),
        );
        let endpoint = self.inner.endpoint.clone();
        let new_prefetched = match tokio::time::timeout(
            crate::http::STARTUP_FETCH_TIMEOUT,
            endpoint.fetch_models(cfg.endpoints.clone(), auth, fetch_auth),
        )
        .await
        {
            Ok(res) => res,
            Err(_elapsed) => {
                tracing::warn!(
                    timeout_secs = crate::http::STARTUP_FETCH_TIMEOUT.as_secs(),
                    "model catalog fetch timed out"
                );
                xai_grok_telemetry::unified_log::warn(
                    "model catalog: the fetch timed out",
                    None,
                    Some(serde_json::json!({
                        "timeout_secs": crate::http::STARTUP_FETCH_TIMEOUT.as_secs(),
                        "has_auth": has_auth,
                    })),
                );
                None
            }
        };
        let success = self.apply_refresh_result_fenced(&cfg, new_prefetched, None, generation);
        if success {
            xai_grok_telemetry::unified_log::info(
                "model catalog: fetch succeeded",
                None,
                Some(serde_json::json!({
                    "model_count": self.available().len(),
                })),
            );
        }
    }

    /// Publish a resolved catalog under one atomic write, then reselect the model (default on first real catalog, else keep current if present).
    fn apply_catalog(
        &self,
        cfg: &config::Config,
        models: IndexMap<String, ModelEntry>,
        new_etag: Option<String>,
    ) {
        let _ = self.apply_catalog_fenced(cfg, models, new_etag, None);
    }

    /// Discards a result captured before an identity change; returns whether the catalog applied.
    fn apply_catalog_fenced(
        &self,
        cfg: &config::Config,
        models: IndexMap<String, ModelEntry>,
        new_etag: Option<String>,
        generation: Option<u64>,
    ) -> bool {
        let (first_real_catalog, excludes_all) = {
            let mut cat = self.inner.catalog.write();
            if let Some(generation) = generation
                && cat.generation != generation
            {
                tracing::info!("model catalog result discarded: identity changed during fetch");
                return false;
            }
            let first_real_catalog = !cat.has_fetched_real_catalog;
            cat.has_fetched_real_catalog = true;
            cat.prefetched = Some(models);
            cat.models = self
                .with_additive_catalogs(cfg, resolve_model_catalog(cfg, cat.prefetched.clone()));
            cat.etag = new_etag;
            cat.allowlist_excludes_all = allowlist_matches_nothing(cfg, &cat.models);
            // In the lock: the flag and its mirror can't desync vs `clear()`.
            self.inner
                .catalog_progress
                .send_replace(CatalogProgress::Ready);
            (first_real_catalog, cat.allowlist_excludes_all)
        };
        if excludes_all {
            tracing::error!("allowed_models excludes all fetched models; prompts will be blocked");
        }

        // Respect an explicit pre-catalog `/model` pick: auto-select the default on the first catalog only when the user hasn't chosen
        // Either way a now-invalid selection is replaced.
        if first_real_catalog && !self.inner.user_selected_model.load(Ordering::Relaxed) {
            self.reselect_default_model(cfg);
        } else {
            self.reselect_current_model_if_missing(cfg);
        }
        true
    }

    /// A same-identity refresh, as the fetch paths see it.
    #[cfg(test)]
    fn apply_refresh_result(
        &self,
        config: &config::Config,
        new_prefetched: Option<IndexMap<String, ModelEntry>>,
        new_etag: Option<String>,
    ) -> bool {
        let generation = self.inner.catalog.read().generation;
        self.apply_refresh_result_fenced(config, new_prefetched, new_etag, generation)
    }

    fn apply_refresh_result_fenced(
        &self,
        config: &config::Config,
        new_prefetched: Option<IndexMap<String, ModelEntry>>,
        new_etag: Option<String>,
        generation: u64,
    ) -> bool {
        let Some(new_prefetched) = new_prefetched else {
            tracing::warn!("model refresh failed, leaving existing models unchanged");
            // Lock held across the send: atomic against a racing `clear()`.
            {
                let cat = self.inner.catalog.read();
                if cat.generation == generation {
                    self.inner.catalog_progress.send_if_modified(|p| {
                        let first_failure = *p == CatalogProgress::Pending;
                        if first_failure {
                            *p = CatalogProgress::Failed;
                        }
                        first_failure
                    });
                }
            }
            xai_grok_telemetry::unified_log::warn(
                "model catalog refresh failed",
                None,
                Some(serde_json::json!({
                    "had_real_catalog": self.inner.catalog.read().has_fetched_real_catalog,
                })),
            );
            return false;
        };
        self.apply_catalog_fenced(config, new_prefetched, new_etag, Some(generation))
    }

    pub fn allowlist_excludes_all(&self) -> bool {
        self.inner.catalog.read().allowlist_excludes_all
    }

    /// The message that stops a prompt because no model can serve it, or `None`.
    pub(crate) async fn prompt_block_message(&self) -> Option<String> {
        if CatalogSource::for_config(&self.inner.cfg.read()) == CatalogSource::Standard {
            return self
                .allowlist_excludes_all()
                .then(|| allowlist_excludes_all_message(&self.inner.cfg.read()));
        }
        self.models_endpoint_block_message(|| self.is_models_fetch_enabled())
            .await
    }

    /// External auth with a models endpoint fails closed.
    /// It waits for a first fetch that is still running, then blocks an empty catalog or one `allowed_models` excludes entirely.
    /// `remote_fetch_enabled` loads config, so it runs only while a fetch is pending or the catalog is empty.
    async fn models_endpoint_block_message(
        &self,
        remote_fetch_enabled: impl Fn() -> bool,
    ) -> Option<String> {
        if *self.inner.catalog_progress.borrow() == CatalogProgress::Pending {
            self.wait_for_first_catalog(remote_fetch_enabled()).await;
        }
        let empty = self.inner.catalog.read().models.is_empty();
        let cfg = self.inner.cfg.read();
        if empty {
            return Some(models_endpoint_empty_message(&cfg, remote_fetch_enabled()));
        }
        allowlist_matches_nothing(&cfg, &self.inner.catalog.read().models)
            .then(|| allowlist_excludes_all_message(&cfg))
    }

    /// Re-pick the default when the current model is gone or unselectable;
    /// auth visibility never evicts an explicit user pick. Keeps the picker
    /// and sampler aligned when an additive provider is the only signed-in
    /// provider.
    fn reselect_current_model_if_missing(&self, config: &config::Config) {
        let current = self.inner.current_model_id.read().clone();
        let user_selected = self.inner.user_selected_model.load(Ordering::Relaxed);
        let needs_reselection = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            match models.get(current.0.as_ref()) {
                None => true,
                Some(entry) => {
                    !entry.info.user_selectable
                        || (!user_selected && !entry.info.visible_for_auth(self.is_session_auth()))
                }
            }
        };
        if !needs_reselection {
            return;
        }
        let (key, _, source) = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            resolve_default_model(config, models, self.is_session_auth())
        };
        let new_id = acp::ModelId::new(Arc::from(key));
        tracing::info!(
            old = %current.0, new = %new_id.0, source = %source,
            "current model not in new catalog, reselecting default"
        );
        self.set_current_model_id_internal(new_id);
    }

    fn reselect_default_model(&self, config: &config::Config) {
        let (key, _, source) = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            resolve_default_model(config, models, self.is_session_auth())
        };
        let new_id = acp::ModelId::new(Arc::from(key));
        let current = self.inner.current_model_id.read().clone();
        if current.0.as_ref() != new_id.0.as_ref() {
            tracing::info!(
                old = %current.0, new = %new_id.0, source = %source,
                "re-resolved default model after catalog populated"
            );
            self.set_current_model_id_internal(new_id);
        }
    }
}

#[cfg(test)]
mod tests;
