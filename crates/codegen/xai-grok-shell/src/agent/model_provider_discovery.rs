//! Model autodetection for `[model_providers.<id>]`.

use indexmap::IndexMap;
use xai_grok_sampling_types::model_endpoint::{endpoint_url_key, same_endpoint_url};

use crate::agent::config::{self, ConfigModelOverride, ModelEntry};
use crate::agent::model_providers::{ContextWindowSource, ModelProviderConfig, ModelsListDialect};

/// Deadline for one provider's listing.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Catalog key for a discovered model: the provider id, then the routing
/// slug.
pub(crate) fn discovered_model_key(provider_id: &str, slug: &str) -> String {
    format!("{provider_id}/{slug}")
}

/// Whether a catalog entry is a listed model that no `[model.<id>]` block claims.
pub(crate) fn is_unclaimed_listing(key: &str, info: &config::ModelInfo) -> bool {
    info.model_provider
        .as_deref()
        .is_some_and(|provider| key == discovered_model_key(provider, &info.model))
}

/// Pick the entry for a bare model id. Several entries can send that id.
/// An entry from the user's config wins over an unclaimed listing.
/// restart never moves a session off the block the user wrote.
pub(crate) fn pick_by_model_id<'a>(
    mut matches: impl Iterator<Item = (&'a String, &'a ModelEntry)>,
) -> Option<(&'a String, &'a ModelEntry)> {
    let mut listing = None;
    for (key, entry) in matches.by_ref() {
        if !is_unclaimed_listing(key, &entry.info) {
            return Some((key, entry));
        }
        listing.get_or_insert((key, entry));
    }
    listing
}

/// One model a provider's listing named, before any config is merged into it.
#[derive(Clone, Debug)]
pub(crate) struct DiscoveredModel {
    pub(crate) provider_id: String,
    /// What the listing says, with the provider's own window.
    pub(crate) listed: ConfigModelOverride,
    /// Runtime state, not config. The residency poll writes it here.
    pub(crate) loaded_in_vram: Option<bool>,
    /// Where the provider lists the upstream endpoints of this model.
    pub(crate) endpoints_url: Option<String>,
}

impl DiscoveredModel {
    pub(crate) fn slug(&self) -> &str {
        self.listed.model.as_deref().unwrap_or_default()
    }
}

/// Build the catalog entries for what discovery found. A `[model.<id>]` block
/// that routes to a listed model is merged with it, under the block's own
/// key. Every field the block sets wins. The listing fills only the fields
/// the block left unset. A block that only renames a model still gets the
/// window and capabilities the runtime reported.
pub(crate) fn resolve_discovered_models(
    cfg: &config::Config,
    discovered: &IndexMap<String, DiscoveredModel>,
) -> ResolvedDiscovery {
    let mut entries = IndexMap::with_capacity(discovered.len());
    let mut catalog_keys = IndexMap::new();
    let mut claimed = std::collections::HashSet::new();
    for (discovered_key, model) in discovered {
        let Some(provider) = cfg.model_providers.get(&model.provider_id) else {
            // A reload removed the provider. Its models go with it.
            tracing::debug!(
                provider = %model.provider_id,
                model = %model.slug(),
                "provider no longer configured; dropping its discovered model"
            );
            continue;
        };
        let claim = claiming_block(cfg, &model.provider_id, model.slug())
            .filter(|claim| claimed.insert(claim.key.clone()));
        let on_provider = claim.as_ref().is_none_or(|claim| claim.routes_to_provider);
        let (key, mut entry) = match claim {
            Some(Claim {
                key,
                block,
                routes_to_provider: true,
            }) => {
                let merged = block.laid_over(&model.listed);
                let entry = config::entry_for_provider_model(
                    cfg,
                    key,
                    &model.provider_id,
                    provider,
                    &merged,
                );
                (key.clone(), entry)
            }
            Some(Claim { key, block, .. }) => {
                // The block sends to its own URL. The listing adds only facts
                // about the model; the provider's URL and key must not apply.
                let listed = ConfigModelOverride {
                    model_provider: None,
                    ..model.listed.clone()
                };
                let merged = block.laid_over(&listed);
                (
                    key.clone(),
                    config::entry_for_unrouted_block(cfg, key, &merged),
                )
            }
            None => {
                let entry = config::entry_for_provider_model(
                    cfg,
                    discovered_key,
                    &model.provider_id,
                    provider,
                    &model.listed,
                );
                (discovered_key.clone(), entry)
            }
        };
        entry.info.loaded_in_vram = model.loaded_in_vram;
        if on_provider {
            catalog_keys.insert(discovered_key.clone(), key.clone());
        }
        entries.insert(key, entry);
    }
    ResolvedDiscovery {
        entries,
        catalog_keys,
    }
}

/// What the listings give the catalog.
pub(crate) struct ResolvedDiscovery {
    pub(crate) entries: IndexMap<String, ModelEntry>,
    /// The catalog key of each listed model that sends to its provider, by `<provider>/<slug>`.
    pub(crate) catalog_keys: IndexMap<String, String>,
}

impl ConfigModelOverride {
    /// `self` over `base`, field by field: every value `self` sets wins, and
    /// `base` fills the rest. Maps merge per key. Credentials move as one set,
    /// for the reason `with_provider_defaults` gives.
    pub(crate) fn laid_over(&self, base: &ConfigModelOverride) -> ConfigModelOverride {
        let ConfigModelOverride {
            model,
            model_family,
            base_url,
            mtls_cert_dir,
            name,
            description,
            api_key,
            env_key,
            auth_provider,
            model_provider,
            api_base_url,
            max_completion_tokens,
            temperature,
            top_p,
            api_backend,
            extra_headers,
            query_params,
            env_http_headers,
            context_window,
            context_windows,
            notice,
            max_request_bytes,
            auto_compact_threshold_percent,
            system_prompt_label,
            use_concise,
            agent_type,
            inference_idle_timeout_secs,
            max_retries,
            rate_limit_retry_threshold,
            subagent_rate_limit_max_attempts,
            hidden,
            supported_in_api,
            reasoning_effort,
            supports_reasoning_effort,
            reasoning_efforts,
            supports_backend_search,
            compactions_remaining,
            compaction_at_tokens,
            show_model_fingerprint,
            stream_tool_calls,
            strict_message_schema,
            pricing,
            min_output_tokens_per_sec,
            ttft_timeout_secs,
            extra_body,
            pricing_lookup_enabled,
            reasoning_summary,
        } = self.clone();

        let sets_own_auth = api_key.as_deref().is_some_and(|k| !k.trim().is_empty())
            || env_key
                .as_ref()
                .and_then(config::EnvKeys::primary)
                .is_some()
            || auth_provider.is_some();
        let (api_key, env_key, auth_provider) = if sets_own_auth {
            (api_key, env_key, auth_provider)
        } else {
            (
                base.api_key.clone(),
                base.env_key.clone(),
                base.auth_provider.clone(),
            )
        };

        let mut merged_headers = extra_headers;
        crate::agent::model_providers::inherit_headers(&mut merged_headers, &base.extra_headers);
        let mut merged_env_headers = env_http_headers;
        crate::agent::model_providers::inherit_headers(
            &mut merged_env_headers,
            &base.env_http_headers,
        );
        let mut merged_query = query_params;
        for (k, v) in &base.query_params {
            merged_query.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let mut merged_body = extra_body;
        for (k, v) in &base.extra_body {
            merged_body.entry(k.clone()).or_insert_with(|| v.clone());
        }

        ConfigModelOverride {
            model: model.or_else(|| base.model.clone()),
            model_family: model_family.or_else(|| base.model_family.clone()),
            base_url: base_url.or_else(|| base.base_url.clone()),
            mtls_cert_dir: mtls_cert_dir.or_else(|| base.mtls_cert_dir.clone()),
            name: name.or_else(|| base.name.clone()),
            description: description.or_else(|| base.description.clone()),
            api_key,
            env_key,
            auth_provider,
            model_provider: model_provider.or_else(|| base.model_provider.clone()),
            api_base_url: api_base_url.or_else(|| base.api_base_url.clone()),
            max_completion_tokens: max_completion_tokens.or(base.max_completion_tokens),
            temperature: temperature.or(base.temperature),
            top_p: top_p.or(base.top_p),
            api_backend: api_backend.or_else(|| base.api_backend.clone()),
            extra_headers: merged_headers,
            query_params: merged_query,
            env_http_headers: merged_env_headers,
            context_window: context_window.or(base.context_window),
            context_windows: context_windows.or_else(|| base.context_windows.clone()),
            notice: notice.or_else(|| base.notice.clone()),
            max_request_bytes: max_request_bytes.or(base.max_request_bytes),
            auto_compact_threshold_percent: auto_compact_threshold_percent
                .or(base.auto_compact_threshold_percent),
            system_prompt_label: system_prompt_label.or_else(|| base.system_prompt_label.clone()),
            use_concise: use_concise.or(base.use_concise),
            agent_type: agent_type.or_else(|| base.agent_type.clone()),
            inference_idle_timeout_secs: inference_idle_timeout_secs
                .or(base.inference_idle_timeout_secs),
            max_retries: max_retries.or(base.max_retries),
            rate_limit_retry_threshold: rate_limit_retry_threshold
                .or(base.rate_limit_retry_threshold),
            subagent_rate_limit_max_attempts: subagent_rate_limit_max_attempts
                .or(base.subagent_rate_limit_max_attempts),
            hidden: hidden.or(base.hidden),
            supported_in_api: supported_in_api.or(base.supported_in_api),
            reasoning_effort: reasoning_effort.or(base.reasoning_effort),
            supports_reasoning_effort: supports_reasoning_effort.or(base.supports_reasoning_effort),
            // A menu turns support on (`derive_reasoning_effort_fields`). So a
            // block that turns support off must not inherit the base's menu.
            reasoning_efforts: if !reasoning_efforts.is_empty()
                || supports_reasoning_effort == Some(false)
            {
                reasoning_efforts
            } else {
                base.reasoning_efforts.clone()
            },
            supports_backend_search: supports_backend_search.or(base.supports_backend_search),
            compactions_remaining: compactions_remaining.or(base.compactions_remaining),
            compaction_at_tokens: compaction_at_tokens.or(base.compaction_at_tokens),
            show_model_fingerprint: show_model_fingerprint.or(base.show_model_fingerprint),
            stream_tool_calls: stream_tool_calls.or(base.stream_tool_calls),
            strict_message_schema: strict_message_schema.or(base.strict_message_schema),
            pricing: pricing.or_else(|| base.pricing.clone()),
            min_output_tokens_per_sec: min_output_tokens_per_sec.or(base.min_output_tokens_per_sec),
            ttft_timeout_secs: ttft_timeout_secs.or(base.ttft_timeout_secs),
            extra_body: merged_body,
            pricing_lookup_enabled: pricing_lookup_enabled.or(base.pricing_lookup_enabled),
            reasoning_summary: reasoning_summary.or(base.reasoning_summary),
        }
    }
}

/// The chat models of [`discover_provider_listings`].
#[cfg(test)]
pub(crate) async fn discover_provider_models(
    cfg: &config::Config,
) -> IndexMap<String, DiscoveredModel> {
    discover_provider_listings(cfg).await.models
}

/// An embedding model that a configured provider's listing names. It is no
/// chat model, so the catalog leaves it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedEmbeddingModel {
    pub(crate) provider_id: String,
    /// The slug the embeddings endpoint takes.
    pub(crate) model: String,
    /// The OpenAI-compatible base URL that serves `/embeddings`.
    pub(crate) base_url: String,
    /// A local runtime charges nothing. The automatic choice takes one first.
    pub(crate) local: bool,
}

impl ListedEmbeddingModel {
    /// `<provider id>/<slug>`, the form `[memory.embedding].model` stores.
    pub(crate) fn key(&self) -> String {
        discovered_model_key(&self.provider_id, &self.model)
    }
}

/// The embedding choice of `[memory.embedding]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfiguredEmbedding {
    /// `None` takes the automatic model.
    pub(crate) model: Option<String>,
    /// The config names an endpoint of its own, so its model goes there as written.
    pub(crate) own_endpoint: bool,
}

/// The OpenAI-compatible base of a provider, which serves `/embeddings`. A local runtime
/// serves it under `/v1` at its host root. `None` for a provider with no endpoint.
pub(crate) fn embedding_base_url(provider: &ModelProviderConfig) -> Option<String> {
    let base = provider
        .base_url
        .as_deref()
        .or(provider.api_base_url.as_deref())?;
    Some(if provider.dialect().is_local_runtime() {
        format!("{}/v1", crate::remote::local_runtime::host_root(base))
    } else {
        base.trim().trim_end_matches('/').to_owned()
    })
}

/// What the provider listings named: chat models, and embedding models apart from them.
#[derive(Default)]
pub(crate) struct ProviderDiscovery {
    pub(crate) models: IndexMap<String, DiscoveredModel>,
    /// Local runtimes first, then each provider in config order.
    pub(crate) embedding_models: Vec<ListedEmbeddingModel>,
}

/// Remove the embedding rows from a provider's listing and return them.
fn take_embedding_models(
    provider_id: &str,
    provider: &ModelProviderConfig,
    listing: &mut Vec<config::ModelEntryConfig>,
) -> Vec<ListedEmbeddingModel> {
    let local = provider.dialect().is_local_runtime();
    let (embedding, chat): (Vec<_>, Vec<_>) = std::mem::take(listing)
        .into_iter()
        .partition(|row| row.listed_embedding);
    *listing = chat;
    embedding
        .into_iter()
        .map(|row| ListedEmbeddingModel {
            provider_id: provider_id.to_owned(),
            model: row.model,
            base_url: row.base_url.trim_end_matches('/').to_owned(),
            local,
        })
        .collect()
}

/// Ask every autodetecting provider for its models. Returns what every
/// listing named, keyed `<provider>/<slug>`. A provider that declares no
/// endpoint, that cannot be reached, or that answers with an empty listing
/// contributes nothing and never fails the others.
pub(crate) async fn discover_provider_listings(cfg: &config::Config) -> ProviderDiscovery {
    let mut embedding_models = Vec::new();
    let mut listings = Vec::new();
    for (id, provider) in &cfg.model_providers {
        if !provider.autodetect_enabled() {
            tracing::debug!(provider = %id, "model autodetection is off for this provider");
            continue;
        }
        let Some(url) = provider.resolve_models_list_url() else {
            tracing::debug!(
                provider = %id,
                "no base_url, api_base_url or models_list_url: nothing to ask for a model list"
            );
            continue;
        };
        if let Some(mut models) = fetch_provider_listing(cfg, id, provider, &url).await {
            embedding_models.extend(take_embedding_models(id, provider, &mut models));
            listings.push(ProviderListing {
                id,
                provider,
                url,
                models,
            });
        }
    }
    leave_out_models_of_another_api(&mut listings);
    let mut discovered = IndexMap::new();
    for listing in listings {
        discovered.extend(build_provider_entries(listing));
    }
    // Several providers on one gateway get the same listing. One row for each endpoint is enough.
    let mut seen = std::collections::HashSet::new();
    embedding_models
        .retain(|found| seen.insert((endpoint_url_key(&found.base_url), found.model.clone())));
    // A stable sort keeps the config order inside each group.
    embedding_models.sort_by_key(|found| !found.local);
    ProviderDiscovery {
        models: discovered,
        embedding_models,
    }
}

/// One provider's parsed listing.
struct ProviderListing<'a> {
    id: &'a str,
    provider: &'a ModelProviderConfig,
    url: String,
    models: Vec<config::ModelEntryConfig>,
}

/// Remove each model from a provider pinned to an API that does not serve it.
/// Nothing is requested: the listing rows are the evidence. Providers on one
/// gateway URL with different `api_backend` values get the same listing, so
/// without this both show every model and half of them fail.
fn leave_out_models_of_another_api(listings: &mut [ProviderListing<'_>]) {
    use std::collections::HashSet;
    // Each provider's pin, listing URL and listed slugs.
    let facts: Vec<(Option<crate::sampling::ApiBackend>, String, HashSet<String>)> = listings
        .iter()
        .map(|l| {
            (
                l.provider.api_backend.clone(),
                endpoint_url_key(&l.url),
                l.models.iter().map(|m| m.model.clone()).collect(),
            )
        })
        .collect();
    for (listing, (pin, url, _)) in listings.iter_mut().zip(&facts) {
        let Some(pinned) = pin else {
            // An unpinned provider sends each model to its own API, and falls back to the others.
            continue;
        };
        let mut left_out = Vec::new();
        listing.models.retain(|m| {
            // The APIs that sibling providers on the same URL are pinned to,
            // when their listing also names this model.
            let others: Vec<&crate::sampling::ApiBackend> = facts
                .iter()
                .filter(|(other_pin, other_url, other_slugs)| {
                    other_url == url
                        && other_pin.as_ref() != Some(pinned)
                        && other_slugs.contains(&m.model)
                })
                .filter_map(|(other_pin, _, _)| other_pin.as_ref())
                .collect();
            let keep = api_serves(&m.listed_apis, pinned, &others);
            if !keep {
                left_out.push(m.model.clone());
            }
            keep
        });
        if !left_out.is_empty() {
            tracing::info!(
                provider = %listing.id,
                api = ?pinned,
                count = left_out.len(),
                models = ?left_out,
                "left out listed models that this provider's API does not serve"
            );
        }
    }
}

/// Whether the `pinned` API serves a model with this listing evidence.
/// `others` are the APIs that sibling providers on the same URL are pinned to.
fn api_serves(
    apis: &config::ListedApis,
    pinned: &crate::sampling::ApiBackend,
    others: &[&crate::sampling::ApiBackend],
) -> bool {
    use crate::sampling::ApiBackend;
    match apis {
        // The row lists every API that serves the model.
        config::ListedApis::Exactly(served) => served.contains(pinned),
        // A sibling pinned to the model's own API takes it.
        config::ListedApis::Native(native) => native == pinned || !others.contains(&native),
        // A row with no Anthropic mark is not a Messages model. A Messages
        // sibling keeps it only when no sibling speaks another API.
        config::ListedApis::Unknown => {
            *pinned != ApiBackend::Messages || others.iter().all(|o| **o == ApiBackend::Messages)
        }
    }
}

/// The credential of a listing request, from the provider's own fields.
pub(crate) async fn listing_credential(
    cfg: &config::Config,
    provider_id: &str,
    provider: &ModelProviderConfig,
) -> Option<String> {
    let probe = config::provider_probe_entry(cfg, provider_id, provider);
    if let Some(key) = probe.own_credential() {
        return Some(key);
    }
    let auth = probe.effective_auth_provider()?;
    // The mint writes the token into the provider's own slot.
    let _ = auth.ensure_fresh_token(None).await;
    auth.cached_token()
}

/// One provider's listing, or `None` when the provider cannot be reached.
async fn fetch_provider_listing(
    cfg: &config::Config,
    provider_id: &str,
    provider: &ModelProviderConfig,
    url: &str,
) -> Option<Vec<config::ModelEntryConfig>> {
    let api_key = listing_credential(cfg, provider_id, provider).await;

    let dialect = provider.dialect();
    let window_source = provider.window_source();
    let inference_base = provider
        .base_url
        .as_deref()
        .or(provider.api_base_url.as_deref())
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_owned();
    let listing = fetch_listing(
        dialect,
        url,
        &inference_base,
        api_key.as_deref(),
        listing_headers(provider),
        window_source,
    )
    .await;
    let listing = match listing {
        Ok(models) => models,
        Err(error) => {
            // Name the URL.
            tracing::warn!(
                provider = %provider_id,
                url = %url,
                %error,
                "model autodetection failed; this provider contributes no models"
            );
            return None;
        }
    };
    Some(listing)
}

/// One provider's listing, resolved into catalog entries.
fn build_provider_entries(listing: ProviderListing<'_>) -> IndexMap<String, DiscoveredModel> {
    let ProviderListing {
        id: provider_id,
        provider,
        url,
        models: listing,
    } = listing;
    let dialect = provider.dialect();
    crate::agent::model_pricing::register_listed_prices(
        listing
            .iter()
            .map(|listed| (listed.model.clone(), listed.pricing.clone())),
    );
    let mut entries = IndexMap::with_capacity(listing.len());
    for listed in listing {
        let key = discovered_model_key(provider_id, &listed.model);
        let override_for_listed = ConfigModelOverride {
            model: Some(listed.model.clone()),
            name: listed.name.as_deref().map(strip_vendor_prefix),
            // A hosted listing's description is vendor copy that wraps to
            // several picker lines.
            description: if dialect.is_local_runtime() {
                listed.description.clone()
            } else {
                None
            },
            // A value the user wrote on the provider is the value.
            api_backend: provider
                .api_backend
                .clone()
                .or_else(|| Some(listed.api_backend.clone())),
            context_window: provider
                .context_window
                .or_else(|| Some(listed.context_window.get())),
            model_provider: Some(provider_id.to_owned()),
            max_completion_tokens: listed.max_completion_tokens,
            pricing: (!listed.pricing.is_unusable()).then(|| listed.pricing.clone()),
            reasoning_efforts: listed.reasoning_efforts.clone(),
            supports_reasoning_effort: listed.supports_reasoning_effort.then_some(true),
            // A local runtime charges nothing and its model names are in no
            // catalog, so the price lookup there is a request that can only
            // fail.
            pricing_lookup_enabled: provider
                .pricing_lookup_enabled
                .or_else(|| dialect.is_local_runtime().then_some(false)),
            ..Default::default()
        };
        entries.insert(
            key,
            DiscoveredModel {
                provider_id: provider_id.to_owned(),
                listed: override_for_listed,
                loaded_in_vram: listed.loaded_in_vram,
                endpoints_url: listed
                    .endpoints_link
                    .as_deref()
                    .and_then(|link| super::model_endpoints::endpoints_url(&url, link)),
            },
        );
    }
    if dialect.is_local_runtime() {
        crate::agent::model_pricing::suppress_lookup_for(
            entries.values().map(|m| m.slug().to_owned()),
        );
    }
    tracing::info!(
        provider = %provider_id,
        url = %url,
        count = entries.len(),
        "autodetected models from the provider's listing"
    );
    entries
}

/// How long a residency answer is good for.
pub(crate) const RESIDENCY_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether any configured provider can report residency at all. Nothing polls
/// for a session with only remote providers.
pub(crate) fn has_local_runtime(cfg: &config::Config) -> bool {
    cfg.model_providers
        .values()
        .any(|p| p.autodetect_enabled() && p.dialect().is_local_runtime())
}

/// Re-read which of every local provider's models are resident, keyed by the
/// catalog key discovery gave them. Only residency: the window, the
/// capabilities and the price do not change while the runtime is up.
/// Re-reading them costs an `/api/show` per model.
pub(crate) async fn refresh_local_residency(cfg: &config::Config) -> IndexMap<String, bool> {
    let mut out = IndexMap::new();
    for (id, provider) in &cfg.model_providers {
        let dialect = provider.dialect();
        if !provider.autodetect_enabled() || !dialect.is_local_runtime() {
            continue;
        }
        let Some(base) = provider
            .base_url
            .clone()
            .or_else(|| provider.api_base_url.clone())
        else {
            continue;
        };
        let probe = config::provider_probe_entry(cfg, id, provider);
        let api_key = probe.own_credential();
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let result =
                crate::remote::fetch_residency_blocking(dialect, &base, api_key.as_deref());
            let _ = tx.send(result);
        });
        let answer = match tokio::time::timeout(FETCH_TIMEOUT, rx).await {
            Ok(Ok(Ok(map))) => map,
            // An unreachable runtime leaves the dots as they were. Reporting
            // every model cold would claim an unload nothing observed.
            other => {
                tracing::debug!(provider = %id, "no residency answer: {other:?}");
                continue;
            }
        };
        for (slug, loaded) in answer {
            out.insert(discovered_model_key(id, &slug), loaded);
        }
    }
    out
}

struct Claim<'a> {
    key: &'a String,
    block: &'a ConfigModelOverride,
    /// The block sends to this provider, so the provider's URL and key apply.
    routes_to_provider: bool,
}

/// The `[model.<id>]` block that owns a listed model. The model id decides. A
/// block that names another provider does not claim. A block that names no
/// provider claims the listing of the provider on its URL. its URL, it claims
/// the first listing of its model id. The caller lets one block claim one
/// listing only. A block keyed by the listed id (`<provider>/<slug>`) claims
/// that listing first: the picker shows that id, so users write it.
fn claiming_block<'a>(cfg: &'a config::Config, provider_id: &str, slug: &str) -> Option<Claim<'a>> {
    let provider = cfg.model_providers.get(provider_id)?;
    let listed_key = discovered_model_key(provider_id, slug);
    if let Some((key, block)) = cfg.config_models.get_key_value(&listed_key)
        && block.model.as_deref().is_none_or(|m| m == slug)
        && block
            .model_provider
            .as_deref()
            .is_none_or(|named| named == provider_id)
    {
        return Some(Claim {
            key,
            block,
            routes_to_provider: true,
        });
    }
    cfg.config_models
        .iter()
        .filter(|(key, block)| block.model.as_deref().unwrap_or(key.as_str()) == slug)
        .find_map(|(key, block)| {
            let routes_to_provider = match block.model_provider.as_deref() {
                Some(named) if named == provider_id => true,
                Some(_) => return None,
                None if same_endpoint(block, provider) => true,
                None if cfg
                    .model_providers
                    .values()
                    .any(|other| same_endpoint(block, other)) =>
                {
                    return None;
                }
                None => false,
            };
            Some(Claim {
                key,
                block,
                routes_to_provider,
            })
        })
}

/// Whether a block with no provider points at this provider's endpoint.
fn same_endpoint(block: &ConfigModelOverride, provider: &ModelProviderConfig) -> bool {
    let block_urls = [block.base_url.as_deref(), block.api_base_url.as_deref()];
    let provider_urls = [
        provider.base_url.as_deref(),
        provider.api_base_url.as_deref(),
    ];
    block_urls.into_iter().flatten().any(|b| {
        provider_urls
            .into_iter()
            .flatten()
            .any(|p| same_endpoint_url(b, p))
    })
}

/// The provider's static headers, then each `env_http_headers` header whose variable is set.
pub(crate) fn listing_headers(provider: &ModelProviderConfig) -> Vec<(String, String)> {
    crate::remote::provider_headers(&provider.extra_headers, &provider.env_http_headers)
}

/// `Anthropic: Claude Fable 5` becomes `Claude Fable 5`. An aggregator puts
/// the vendor before every model name, and the name already says it.
fn strip_vendor_prefix(name: &str) -> String {
    match name.split_once(": ") {
        Some((vendor, rest))
            if !vendor.is_empty()
                && !vendor.contains(':')
                && vendor.len() <= 32
                && !rest.trim().is_empty() =>
        {
            rest.trim().to_owned()
        }
        _ => name.to_owned(),
    }
}

/// Fetch and parse a listing off the async path. `request::blocking` builds
/// its own runtime, which panics when it is constructed inside an async
/// context, so the request runs on a dedicated OS thread. That is the same
/// reason `resolve_context_window_from_provider` spawns one.
async fn fetch_listing(
    dialect: ModelsListDialect,
    url: &str,
    inference_base_url: &str,
    api_key: Option<&str>,
    headers: Vec<(String, String)>,
    window_source: ContextWindowSource,
) -> Result<Vec<config::ModelEntryConfig>, String> {
    let (url, key) = (url.to_owned(), api_key.map(str::to_owned));
    let inference_base_url = inference_base_url.to_owned();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let result = match dialect {
            // The OpenAI dialect asks the listing URL as written, which may be
            // a `models_list_url` that lives nowhere near the inference base.
            ModelsListDialect::Openai => {
                crate::remote::fetch_models_for_list_url_blocking(&url, key.as_deref(), &headers)
            }
            local => crate::remote::fetch_local_listing_blocking(
                local,
                &inference_base_url,
                &inference_base_url,
                key.as_deref(),
                window_source,
            ),
        };
        let _ = tx.send(result.map_err(|e| e.to_string()));
    });
    match tokio::time::timeout(FETCH_TIMEOUT, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the listing thread ended without an answer".to_owned()),
        Err(_) => Err(format!("no answer within {}s", FETCH_TIMEOUT.as_secs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loopback listing at both the conventional path and a custom one, so a
    /// test can prove which URL the discovery asked for.
    async fn start_listing_server(
        body: serde_json::Value,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use axum::routing::get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let for_custom = body.clone();
        let app = axum::Router::new()
            .route("/v1/models", get(move || async move { axum::Json(body) }))
            .route(
                "/catalog.json",
                get(move || async move { axum::Json(for_custom) }),
            );
        let handle = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, handle)
    }

    fn two_model_listing() -> serde_json::Value {
        serde_json::json!({
            "data": [
                { "model": "big-one", "contextWindow": 1_000_000 },
                { "model": "small-one", "contextWindow": 128_000 },
            ]
        })
    }

    /// A loopback Ollama.
    async fn start_ollama_server() -> (String, tokio::task::JoinHandle<()>) {
        use axum::routing::{get, post};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let app = axum::Router::new()
            .route(
                "/api/tags",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [
                            {"name": "qwen3-coder:30b", "model": "qwen3-coder:30b",
                             "details": {"parameter_size": "30B", "quantization_level": "Q4_K_M"}},
                            {"name": "llama3.2:latest", "model": "llama3.2:latest"},
                        ]
                    }))
                }),
            )
            .route(
                "/api/ps",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [{
                            "name": "qwen3-coder:30b", "model": "qwen3-coder:30b",
                            "size_vram": 21_474_836_480u64, "context_length": 32768,
                        }]
                    }))
                }),
            )
            .route(
                "/api/show",
                post(|body: axum::Json<serde_json::Value>| async move {
                    let model = body.get("model").and_then(|m| m.as_str()).unwrap_or("");
                    let arch = if model.starts_with("qwen") {
                        "qwen2"
                    } else {
                        "llama"
                    };
                    axum::Json(serde_json::json!({
                        "capabilities": ["completion", "tools", "thinking"],
                        "model_info": {
                            "general.architecture": arch,
                            format!("{arch}.context_length"): 131072,
                        },
                    }))
                }),
            );
        let handle = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, handle)
    }

    /// An embedding model is no chat model. The listing keeps it for memory recall.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ollama_embedding_model_is_kept_for_recall_and_left_out_of_the_catalog() {
        use axum::routing::{get, post};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let app = axum::Router::new()
            .route(
                "/api/tags",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [
                            {"name": "llama3.2:latest", "model": "llama3.2:latest"},
                            {"name": "nomic-embed-text:latest", "model": "nomic-embed-text:latest"},
                        ]
                    }))
                }),
            )
            .route(
                "/api/ps",
                get(|| async { axum::Json(serde_json::json!({ "models": [] })) }),
            )
            .route(
                "/api/show",
                post(|body: axum::Json<serde_json::Value>| async move {
                    let embedding = body["model"] == "nomic-embed-text:latest";
                    let capabilities = if embedding {
                        serde_json::json!(["embedding"])
                    } else {
                        serde_json::json!(["completion", "tools"])
                    };
                    axum::Json(serde_json::json!({ "capabilities": capabilities }))
                }),
            );
        let server = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = config_from(&format!(
            r#"
            [model_providers.ollama]
            base_url = "{base}/v1"
            "#
        ));

        let found = discover_provider_listings(&cfg).await;
        let discovered = resolve_discovered_models(&cfg, &found.models).entries;
        server.abort();

        assert!(discovered.contains_key("ollama/llama3.2:latest"));
        assert!(
            !discovered.contains_key("ollama/nomic-embed-text:latest"),
            "an embedding model cannot chat, so the picker must not offer it"
        );
        assert_eq!(
            found.embedding_models,
            vec![ListedEmbeddingModel {
                provider_id: "ollama".to_owned(),
                model: "nomic-embed-text:latest".to_owned(),
                base_url: format!("{base}/v1"),
                local: true,
            }],
            "recall must find the embedding model of the runtime"
        );
    }

    /// A plain OpenAI listing carries ids only. The embedding ids leave the chat catalog.
    /// A local runtime's model comes first, because it charges nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_openai_listing_gives_its_embedding_models_to_recall() {
        use axum::routing::{get, post};
        let hosted = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hosted_base = format!("http://127.0.0.1:{}", hosted.local_addr().unwrap().port());
        let hosted_app = axum::Router::new().route(
            "/v1/models",
            get(|| async {
                axum::Json(serde_json::json!({
                    "object": "list",
                    "data": [
                        {"id": "gpt-5", "object": "model"},
                        {"id": "text-embedding-3-small", "object": "model"},
                        {"id": "vendor/marked", "object": "model", "type": "embedding"},
                    ]
                }))
            }),
        );
        let hosted_server =
            xai_spawn::spawn(async move { axum::serve(hosted, hosted_app).await.unwrap() });
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_base = format!("http://127.0.0.1:{}", local.local_addr().unwrap().port());
        let local_app = axum::Router::new()
            .route(
                "/api/tags",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [{"name": "nomic-embed-text", "model": "nomic-embed-text"}]
                    }))
                }),
            )
            .route(
                "/api/ps",
                get(|| async { axum::Json(serde_json::json!({ "models": [] })) }),
            )
            .route(
                "/api/show",
                post(|| async { axum::Json(serde_json::json!({ "capabilities": ["embedding"] })) }),
            );
        let local_server =
            xai_spawn::spawn(async move { axum::serve(local, local_app).await.unwrap() });
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{hosted_base}/v1"
            api_key = "k"

            [model_providers.ollama]
            base_url = "{local_base}/v1"
            "#
        ));

        let found = discover_provider_listings(&cfg).await;
        hosted_server.abort();
        local_server.abort();

        let chat: Vec<&str> = found.models.keys().map(String::as_str).collect();
        assert_eq!(chat, vec!["gateway/gpt-5"]);
        let embedding: Vec<(String, &str, bool)> = found
            .embedding_models
            .iter()
            .map(|model| (model.key(), model.base_url.as_str(), model.local))
            .collect();
        let local_url = format!("{local_base}/v1");
        let hosted_url = format!("{hosted_base}/v1");
        assert_eq!(
            embedding,
            vec![
                (
                    "ollama/nomic-embed-text".to_owned(),
                    local_url.as_str(),
                    true
                ),
                (
                    "gateway/text-embedding-3-small".to_owned(),
                    hosted_url.as_str(),
                    false
                ),
                (
                    "gateway/vendor/marked".to_owned(),
                    hosted_url.as_str(),
                    false
                ),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_ollama_dialect_reads_the_loaded_window_and_the_residency() {
        let (base, server) = start_ollama_server().await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.ollama]
            base_url = "{base}/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let loaded = discovered
            .get("ollama/qwen3-coder:30b")
            .expect("the tag listing's models are discovered");
        assert_eq!(
            loaded.info.context_window.get(),
            32768,
            "the loaded runner's window is what inference enforces, not the model's 131072 maximum"
        );
        assert_eq!(loaded.info.loaded_in_vram, Some(true));
        assert!(
            loaded.info.supports_reasoning_effort,
            "`thinking` in the capabilities opens the effort gate"
        );
        assert!(
            !loaded.info.pricing_lookup_enabled,
            "a local model is in no catalog, so its price is never looked up"
        );

        let cold = discovered
            .get("ollama/llama3.2:latest")
            .expect("an unloaded model is still listed");
        assert_eq!(cold.info.loaded_in_vram, Some(false));
        assert_eq!(
            cold.info.context_window.get(),
            131_072,
            "nothing is loaded, so the model's own maximum stands in — never the client default"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn residency_is_re_read_without_re_reading_anything_else() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let loaded = Arc::new(AtomicBool::new(false));
        // `/api/show` is the expensive call — one per model — and the poll must never make it.
        let show_calls = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let ps_loaded = Arc::clone(&loaded);
        let counted = Arc::clone(&show_calls);
        let app = axum::Router::new()
            .route(
                "/api/tags",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [{"name": "m:latest", "model": "m:latest"}]
                    }))
                }),
            )
            .route(
                "/api/ps",
                axum::routing::get(move || {
                    let loaded = Arc::clone(&ps_loaded);
                    async move {
                        let models = if loaded.load(Ordering::SeqCst) {
                            serde_json::json!([{
                                "name": "m:latest", "model": "m:latest",
                                "size_vram": 1024, "context_length": 8192
                            }])
                        } else {
                            serde_json::json!([])
                        };
                        axum::Json(serde_json::json!({ "models": models }))
                    }
                }),
            )
            .route(
                "/api/show",
                axum::routing::post(move |_: axum::Json<serde_json::Value>| {
                    let counted = Arc::clone(&counted);
                    async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        axum::Json(serde_json::json!({
                            "capabilities": ["completion"],
                            "model_info": {
                                "general.architecture": "llama",
                                "llama.context_length": 4096,
                            },
                        }))
                    }
                }),
            );
        let server = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let cfg = config_from(&format!(
            r#"
            [model_providers.ollama]
            base_url = "{base}/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        assert_eq!(
            discovered
                .get("ollama/m:latest")
                .unwrap()
                .info
                .loaded_in_vram,
            Some(false)
        );
        let show_after_discovery = show_calls.load(Ordering::SeqCst);
        assert!(show_after_discovery > 0, "discovery reads the window");

        loaded.store(true, Ordering::SeqCst);
        let residency = refresh_local_residency(&cfg).await;
        server.abort();

        assert_eq!(
            residency.get("ollama/m:latest"),
            Some(&true),
            "the poll sees the model that just loaded"
        );
        assert_eq!(
            show_calls.load(Ordering::SeqCst),
            show_after_discovery,
            "the poll re-reads residency only; /api/show is one request per model"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_runtime_reports_no_residency_rather_than_cold() {
        let cfg = config_from(
            r#"
            [model_providers.ollama]
            base_url = "http://127.0.0.1:1/v1"
            "#,
        );

        let residency = refresh_local_residency(&cfg).await;

        assert!(
            residency.is_empty(),
            "an empty answer leaves the dots alone; reporting cold claims an unload nobody saw"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_a_local_provider_is_worth_polling() {
        assert!(has_local_runtime(&config_from(
            "[model_providers.ollama]\n"
        )));
        assert!(!has_local_runtime(&config_from(
            r#"
            [model_providers.gateway]
            base_url = "https://gateway.example/v1"
            "#
        )));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_provider_id_alone_configures_a_local_runtime() {
        let cfg = config_from("[model_providers.ollama]\n");
        let provider = cfg
            .model_providers
            .get("ollama")
            .expect("the block is parsed");

        assert_eq!(
            provider.base_url.as_deref(),
            Some("http://localhost:11434/v1"),
            "a well-known id carries its own default endpoint"
        );
        assert_eq!(provider.dialect(), ModelsListDialect::Ollama);
        assert_eq!(provider.pricing_lookup_enabled, Some(false));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_written_value_beats_the_preset() {
        let cfg = config_from(
            r#"
            [model_providers.ollama]
            base_url = "http://box.local:9999/v1"
            models_list_dialect = "openai"
            "#,
        );
        let provider = cfg.model_providers.get("ollama").expect("the block");

        assert_eq!(
            provider.base_url.as_deref(),
            Some("http://box.local:9999/v1")
        );
        assert_eq!(
            provider.dialect(),
            ModelsListDialect::Openai,
            "the preset fills only what the user left unset"
        );
    }

    fn config_from(toml_text: &str) -> config::Config {
        let raw: toml::Value = toml::from_str(toml_text).expect("test config should parse");
        config::Config::new_from_toml_cfg(&raw).expect("test config should build")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_provider_contributes_the_models_its_listing_names() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            api_key = "sk-provider"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let big = discovered
            .get("gateway/big-one")
            .expect("the listing's models are keyed by provider and slug");
        assert_eq!(big.info.model, "big-one");
        assert_eq!(big.info.context_window.get(), 1_000_000);
        assert_eq!(big.info.base_url, format!("{base}/v1"));
        assert_eq!(big.info.model_provider.as_deref(), Some("gateway"));
        assert_eq!(
            config::resolve_credentials(big, Some("session-jwt"))
                .api_key
                .as_deref(),
            Some("sk-provider"),
            "a discovered model inherits the provider's credential, and the \
             session token never reaches the provider's endpoint"
        );
        assert!(discovered.contains_key("gateway/small-one"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_listed_reasoning_flag_stores_support_and_the_whole_ladder() {
        let (base, server) = start_listing_server(serde_json::json!({
            "data": [
                { "id": "deepseek-r2", "object": "model", "capabilities": { "supports_reasoning": true } },
            ]
        }))
        .await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            api_key = "sk-provider"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let model = discovered
            .get("gateway/deepseek-r2")
            .expect("the listed model is discovered");
        assert!(model.info.supports_reasoning_effort);
        use xai_grok_sampling_types::ReasoningEffort::*;
        let mut levels: Vec<_> = model
            .info
            .reasoning_efforts
            .iter()
            .map(|o| o.value)
            .collect();
        levels.sort_by_key(|l| l.strength());
        assert_eq!(levels, vec![Minimal, Low, Medium, High, Xhigh, Max]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hosted_listing_loses_its_vendor_prefix_and_its_blurb() {
        let (base, server) = start_listing_server(serde_json::json!({
            "data": [{
                "id": "anthropic/claude-fable-5",
                "name": "Anthropic: Claude Fable 5",
                "description": "Claude Fable 5 is a Mythos-class model from Anthropic, built for autonomous knowledge work.\n\nIt supports text, image, and file inputs.",
                "context_length": 200_000
            }]
        }))
        .await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            api_key = "sk-provider"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let fable = discovered
            .get("gateway/anthropic/claude-fable-5")
            .expect("the listing names the model");
        assert_eq!(fable.info.name.as_deref(), Some("Claude Fable 5"));
        assert_eq!(fable.info.description, None);
    }

    #[test]
    fn only_a_short_leading_vendor_is_stripped() {
        assert_eq!(strip_vendor_prefix("DeepSeek: DeepSeek V3"), "DeepSeek V3");
        assert_eq!(strip_vendor_prefix("Claude Fable 5"), "Claude Fable 5");
        assert_eq!(strip_vendor_prefix("Vendor: "), "Vendor: ");
        assert_eq!(strip_vendor_prefix("a:b: c"), "a:b: c");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_providers_own_window_and_backend_beat_the_listing() {
        // `small-one` names a window, `no-window-one` names none and so carries
        // the client default. The provider states both answers itself.
        let listing = serde_json::json!({
            "data": [
                { "model": "small-one", "contextWindow": 128_000 },
                { "model": "no-window-one" },
            ]
        });
        let (base, server) = start_listing_server(listing).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            context_window = 1048576
            api_backend = "messages"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        for key in ["gateway/small-one", "gateway/no-window-one"] {
            let entry = discovered.get(key).expect("the listing's models");
            assert_eq!(
                entry.info.context_window.get(),
                1_048_576,
                "{key}: the window the user wrote is the window"
            );
            assert_eq!(
                entry.info.api_backend,
                crate::sampling::ApiBackend::Messages,
                "{key}: the backend the user wrote is the backend"
            );
        }
    }

    /// A gateway that serves Claude on Messages, GPT on Chat Completions, and
    /// one model that lists both paths.
    fn mixed_api_listing() -> serde_json::Value {
        serde_json::json!({
            "data": [
                { "id": "claude-fable-5", "owned_by": "anthropic" },
                { "id": "gpt-6", "owned_by": "openai" },
                { "id": "both-ways", "supported_endpoints": ["/chat/completions", "/v1/messages"] },
                { "id": "chat-only", "owned_by": "anthropic", "supported_endpoints": ["/chat/completions"] },
            ]
        })
    }

    fn listed_keys(discovered: &IndexMap<String, ModelEntry>, provider: &str) -> Vec<String> {
        let prefix = format!("{provider}/");
        let mut keys: Vec<String> = discovered
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
            .collect();
        keys.sort();
        keys
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn providers_on_one_url_each_show_only_the_models_their_api_serves() {
        let (base, server) = start_listing_server(mixed_api_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gw-messages]
            base_url = "{base}/v1"
            api_backend = "messages"

            [model_providers.gw-chat]
            base_url = "{base}/v1/"
            api_backend = "chat_completions"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert_eq!(
            listed_keys(&discovered, "gw-messages"),
            ["both-ways", "claude-fable-5"],
            "the Messages provider keeps the Anthropic model and the one that lists /messages"
        );
        assert_eq!(
            listed_keys(&discovered, "gw-chat"),
            ["both-ways", "chat-only", "gpt-6"],
            "the Chat Completions provider keeps the rest"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_provider_alone_on_its_url_loses_only_what_the_listing_excludes() {
        let (base, server) = start_listing_server(mixed_api_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gw-messages]
            base_url = "{base}/v1"
            api_backend = "messages"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        // Nothing says that the Messages route refuses `gpt-6`. `chat-only`
        // lists its paths, and /messages is not one of them.
        assert_eq!(
            listed_keys(&discovered, "gw-messages"),
            ["both-ways", "claude-fable-5", "gpt-6"],
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unpinned_provider_keeps_the_whole_listing() {
        let (base, server) = start_listing_server(mixed_api_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gw-messages]
            base_url = "{base}/v1"
            api_backend = "messages"

            [model_providers.gw-auto]
            base_url = "{base}/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert_eq!(
            listed_keys(&discovered, "gw-auto"),
            ["both-ways", "chat-only", "claude-fable-5", "gpt-6"],
            "an unpinned provider sends each model to its own API"
        );
        assert_eq!(
            listed_keys(&discovered, "gw-messages"),
            ["both-ways", "claude-fable-5", "gpt-6"],
            "an unpinned sibling takes no model away from a pinned one"
        );
    }

    #[test]
    fn api_serves_reads_the_listing_evidence() {
        use crate::sampling::ApiBackend::{ChatCompletions, Messages, Responses};
        use config::ListedApis::{Exactly, Native, Unknown};
        let cases = [
            (Exactly(vec![ChatCompletions]), Messages, vec![], false),
            (
                Exactly(vec![Messages, ChatCompletions]),
                Messages,
                vec![ChatCompletions],
                true,
            ),
            (Exactly(vec![]), ChatCompletions, vec![], false),
            (Native(Messages), ChatCompletions, vec![], true),
            (Native(Messages), ChatCompletions, vec![Messages], false),
            (Native(Messages), Messages, vec![ChatCompletions], true),
            (Native(Responses), ChatCompletions, vec![Messages], true),
            (Unknown, Messages, vec![], true),
            (Unknown, Messages, vec![ChatCompletions], false),
            (Unknown, ChatCompletions, vec![Messages], true),
        ];
        for (apis, pinned, others, want) in cases {
            let others: Vec<&crate::sampling::ApiBackend> = others.iter().collect();
            assert_eq!(
                api_serves(&apis, &pinned, &others),
                want,
                "{apis:?} on {pinned:?} with siblings {others:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn autodetection_off_asks_for_nothing() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            models_autodetect = false
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            discovered.is_empty(),
            "a provider that flooded the picker must stay off: {:?}",
            discovered.keys().collect::<Vec<_>>()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_listing_request_carries_the_providers_headers() {
        use axum::routing::get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        // The gateway answers the listing only for the route its header names.
        let app = axum::Router::new().route(
            "/v1/models",
            get(|headers: axum::http::HeaderMap| async move {
                if headers.get("x-route").and_then(|v| v.to_str().ok()) == Some("eu") {
                    Ok(axum::Json(two_model_listing()))
                } else {
                    Err(axum::http::StatusCode::FORBIDDEN)
                }
            }),
        );
        let server = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            extra_headers = {{ "X-Route" = "eu" }}
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            discovered.contains_key("gateway/big-one"),
            "the provider's extra_headers go on the listing request too"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_custom_list_url_is_asked_verbatim() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        // The base serves no listing at all. Only the custom URL answers, so a
        // discovery that derived `<base>/models` from it finds nothing.
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/inference"
            models_list_url = "{base}/catalog.json"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            discovered.contains_key("gateway/big-one"),
            "the listing named by models_list_url is the one asked for"
        );
        assert_eq!(
            discovered["gateway/big-one"].info.base_url,
            format!("{base}/inference"),
            "the models still route to the provider's own base, not to the listing"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_provider_contributes_nothing_and_fails_no_other() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.dead]
            base_url = "http://127.0.0.1:1/v1"

            [model_providers.gateway]
            base_url = "{base}/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            !discovered.keys().any(|k| k.starts_with("dead/")),
            "an unreachable provider contributes no models"
        );
        assert!(
            discovered.contains_key("gateway/big-one"),
            "and it does not take the reachable provider down with it"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_model_the_user_wrote_a_block_for_is_not_listed_twice() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"

            [model.my-big-one]
            model = "big-one"
            model_provider = "gateway"
            context_window = 999
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            !discovered.contains_key("gateway/big-one"),
            "the user's own block owns that model"
        );
        assert!(
            discovered.contains_key("my-big-one"),
            "the merged entry keeps the block's key"
        );
        assert!(
            discovered.contains_key("gateway/small-one"),
            "the rest of the listing still arrives"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_block_keyed_by_the_listed_id_sets_the_window() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            api_key = "sk-provider"

            [model."gateway/big-one"]
            context_window = 32000
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let big = &discovered["gateway/big-one"];
        assert_eq!(
            big.info.context_window.get(),
            32_000,
            "the block the picker id names must override the listed window"
        );
        assert_eq!(big.info.model, "big-one");
        assert_eq!(big.info.base_url, format!("{base}/v1"));
        assert_eq!(big.info.model_provider.as_deref(), Some("gateway"));
        assert_eq!(
            discovered["gateway/small-one"].info.context_window.get(),
            128_000
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_block_on_the_providers_url_claims_its_model_without_naming_it() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        // The block names the provider's URL, with a different case and a
        // trailing slash, and no `model_provider`.
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"

            [model.big-build]
            model = "big-one"
            name = "Big Build"
            base_url = "{upper}/V1/"
            "#,
            upper = base.to_uppercase(),
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            !discovered.contains_key("gateway/big-one"),
            "the block routes to the same endpoint and slug, so it owns the model"
        );
        let merged = discovered
            .get("big-build")
            .expect("merged under the block's key");
        assert_eq!(merged.info.name.as_deref(), Some("Big Build"));
        assert_eq!(
            merged.info.context_window.get(),
            1_000_000,
            "the listing fills the window the block left unset"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_block_on_another_url_merges_by_model_id_and_keeps_its_route() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            api_key = "gateway-key"

            [model.big-elsewhere]
            model = "big-one"
            name = "Big Elsewhere"
            base_url = "https://elsewhere.example/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        assert!(
            !discovered.contains_key("gateway/big-one"),
            "the model id matches, so the block owns the listing"
        );
        let merged = &discovered["big-elsewhere"];
        assert_eq!(merged.info.name.as_deref(), Some("Big Elsewhere"));
        assert_eq!(merged.info.context_window.get(), 1_000_000);
        assert_eq!(merged.info.base_url, "https://elsewhere.example/v1");
        assert_eq!(
            merged.api_key, None,
            "the provider's key must never go to another URL"
        );
        assert_eq!(merged.info.model_provider, None);
    }

    /// providers on one gateway list the same id. The block names one of them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_bare_model_id_resolves_to_the_users_block() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.messages]
            base_url = "{base}/v1"

            [model_providers.chat]
            base_url = "{base}/v1/"

            [model."big-1.0"]
            model = "big-one"
            model_provider = "messages"
            context_window = 500000
            name = "Big One"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server.abort();

        let mut catalog = crate::agent::remote_config::resolve_model_catalog(&cfg, None);
        catalog.extend(discovered);
        assert!(
            catalog.contains_key("chat/big-one"),
            "the other route stays"
        );
        let key = crate::agent::remote_config::resolve_catalog_key(
            &catalog,
            &agent_client_protocol::ModelId::new("big-one"),
        )
        .expect("resolves");
        assert_eq!(key.0.as_ref(), "big-1.0");
        assert_eq!(catalog["big-1.0"].info.context_window.get(), 500_000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_block_claims_only_the_provider_on_its_url() {
        let (base_a, server_a) = start_listing_server(two_model_listing()).await;
        let (base_b, server_b) = start_listing_server(two_model_listing()).await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.alpha]
            base_url = "{base_a}/v1"

            [model_providers.beta]
            base_url = "{base_b}/v1"

            [model.big-on-alpha]
            model = "big-one"
            base_url = "{base_a}/v1"
            "#
        ));

        let discovered =
            resolve_discovered_models(&cfg, &discover_provider_models(&cfg).await).entries;
        server_a.abort();
        server_b.abort();

        assert!(!discovered.contains_key("alpha/big-one"));
        assert_eq!(
            discovered["big-on-alpha"].info.model_provider.as_deref(),
            Some("alpha")
        );
        let beta = discovered
            .get("beta/big-one")
            .expect("the other provider serving the same slug keeps its own entry");
        assert_eq!(beta.info.base_url, format!("{base_b}/v1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_user_block_is_merged_with_the_listing_and_its_fields_win() {
        let (base, server) = start_ollama_server().await;
        let cfg = config_from(&format!(
            r#"
            [model_providers.ollama]
            base_url = "{base}/v1"

            [model.coder]
            model = "qwen3-coder:30b"
            model_provider = "ollama"
            name = "My Coder"
            temperature = 0.2

            [model.llama]
            model = "llama3.2:latest"
            model_provider = "ollama"
            context_window = 4096
            supports_reasoning_effort = false
            "#
        ));

        let discovered = discover_provider_models(&cfg).await;
        server.abort();
        let resolved = resolve_discovered_models(&cfg, &discovered).entries;

        let coder = resolved
            .get("coder")
            .expect("the block's key names the merged entry");
        assert_eq!(
            coder.info.name.as_deref(),
            Some("My Coder"),
            "the block's name wins"
        );
        assert_eq!(
            coder.info.temperature,
            Some(0.2),
            "a field only the block sets is kept"
        );
        assert_eq!(
            coder.info.context_window.get(),
            32768,
            "the block set no window, so the runtime's loaded window fills it"
        );
        assert!(
            coder.info.supports_reasoning_effort,
            "the listing's `thinking` capability fills a field the block left unset"
        );
        assert_eq!(
            coder.info.loaded_in_vram,
            Some(true),
            "residency still reaches the entry"
        );
        assert!(!coder.info.pricing_lookup_enabled);

        let llama = resolved.get("llama").expect("merged entry");
        assert_eq!(
            llama.info.context_window.get(),
            4096,
            "the block's window beats the runtime's 131072"
        );
        assert!(
            !llama.info.supports_reasoning_effort,
            "the block's explicit false beats the listing's true"
        );

        assert!(!resolved.contains_key("ollama/qwen3-coder:30b"));
        assert!(!resolved.contains_key("ollama/llama3.2:latest"));
    }

    /// The merge reads the config it is given, so a reload that edits the
    /// block changes the entry without a second listing request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reloaded_block_is_merged_without_asking_the_provider_again() {
        let (base, server) = start_listing_server(two_model_listing()).await;
        let before = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"
            "#
        ));
        let discovered = discover_provider_models(&before).await;
        server.abort();

        let after = config_from(&format!(
            r#"
            [model_providers.gateway]
            base_url = "{base}/v1"

            [model.big]
            model = "big-one"
            model_provider = "gateway"
            name = "Big"
            "#
        ));
        let resolved = resolve_discovered_models(&after, &discovered).entries;

        let big = resolved
            .get("big")
            .expect("the new block claims the listed model");
        assert_eq!(big.info.name.as_deref(), Some("Big"));
        assert_eq!(
            big.info.context_window.get(),
            1_000_000,
            "the listing still supplies the window the block did not write"
        );
        assert!(!resolved.contains_key("gateway/big-one"));
    }

    #[test]
    fn laid_over_keeps_every_set_field_and_fills_the_rest() {
        let block = ConfigModelOverride {
            name: Some("mine".into()),
            context_window: Some(1000),
            extra_headers: [("X-Mine".to_owned(), "a".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let listed = ConfigModelOverride {
            model: Some("slug".into()),
            name: Some("listed".into()),
            context_window: Some(2000),
            supports_reasoning_effort: Some(true),
            extra_headers: [
                ("x-mine".to_owned(), "b".to_owned()),
                ("X-Other".to_owned(), "c".to_owned()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };

        let merged = block.laid_over(&listed);

        assert_eq!(merged.name.as_deref(), Some("mine"));
        assert_eq!(merged.context_window, Some(1000));
        assert_eq!(merged.model.as_deref(), Some("slug"));
        assert_eq!(merged.supports_reasoning_effort, Some(true));
        assert_eq!(
            merged.extra_headers.get("X-Mine").map(String::as_str),
            Some("a")
        );
        assert!(
            !merged.extra_headers.contains_key("x-mine"),
            "a header name is one header whatever its case, and the block's wins"
        );
        assert_eq!(
            merged.extra_headers.get("X-Other").map(String::as_str),
            Some("c")
        );
    }

    #[test]
    fn a_provider_with_no_endpoint_is_skipped() {
        let cfg = config_from(
            r#"
            [model_providers.nameless]
            context_window = 200000
            "#,
        );
        let provider = cfg.model_providers.get("nameless").expect("provider");
        assert!(provider.autodetect_enabled());
        assert_eq!(provider.resolve_models_list_url(), None);
    }

    #[test]
    fn a_base_that_already_names_the_listing_is_not_doubled() {
        let cfg = config_from(
            r#"
            [model_providers.gateway]
            base_url = "https://gateway.example/v1/models"
            "#,
        );
        assert_eq!(
            cfg.model_providers["gateway"].resolve_models_list_url(),
            Some("https://gateway.example/v1/models".to_owned())
        );
    }
}
