//! The upstream endpoints of each model an aggregator lists, and the catalog entries pinned to one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::Value;
use xai_grok_sampling_types::ModelPricing;
use xai_grok_sampling_types::model_endpoint::{
    ModelEndpoint, endpoint_url_key, pin_model, split_pinned_model,
};

use super::config::{self, ConfigModelOverride, ModelEntry};
use super::model_provider_discovery::{DiscoveredModel, listing_credential, listing_headers};

const CACHE_FILE: &str = "model_endpoints_cache.json";
/// How long an endpoint listing stays good.
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_IN_FLIGHT: usize = 12;
const PER_MILLION: f64 = 1_000_000.0;

/// The endpoints of each listed model, by its `<provider>/<slug>` key.
pub(crate) type EndpointsByModel = BTreeMap<String, Vec<ModelEndpoint>>;

/// The absolute URL of a listing row's `links.details`, when it names an endpoint listing.
/// `None` for a link to another origin: the request carries the provider's credential.
pub(crate) fn endpoints_url(listing_url: &str, link: &str) -> Option<String> {
    let listing = url::Url::parse(listing_url).ok()?;
    let target = listing.join(link).ok()?;
    if !target.path().ends_with("/endpoints") {
        return None;
    }
    if target.origin() != listing.origin() {
        tracing::warn!(
            listing = %listing_url,
            link = %link,
            "an endpoint link names another origin; it is not requested"
        );
        return None;
    }
    Some(target.into())
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite() && *n >= 0.0)
}

/// A number, or the median of a percentile object.
fn median(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Object(percentiles) => number(percentiles.get("p50")),
        other => number(Some(other)),
    }
    .filter(|n| *n > 0.0)
}

fn text(row: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The endpoints of one answer. `Err` when the answer has another shape.
pub(crate) fn parse_endpoints(answer: &Value) -> Result<Vec<ModelEndpoint>, String> {
    let rows = answer
        .pointer("/data/endpoints")
        .and_then(Value::as_array)
        .ok_or("the answer has no `data.endpoints` list")?;
    let mut seen = BTreeSet::new();
    let mut endpoints = Vec::with_capacity(rows.len());
    for row in rows.iter().filter_map(Value::as_object) {
        let Some(tag) = text(row, "tag") else {
            tracing::debug!("an endpoint row has no tag; it cannot be selected");
            continue;
        };
        if !seen.insert(tag.clone()) {
            continue;
        }
        let price = |key: &str| {
            number(row.get("pricing").and_then(|p| p.get(key))).map(|usd| usd * PER_MILLION)
        };
        endpoints.push(ModelEndpoint {
            upstream: text(row, "provider_name").unwrap_or_else(|| tag.clone()),
            service_tier: text(row, "service_tier"),
            quantization: text(row, "quantization").filter(|q| q != "unknown"),
            context_window: row
                .get("context_length")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0),
            max_output_tokens: row
                .get("max_completion_tokens")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0),
            input_usd_per_mtok: price("prompt"),
            output_usd_per_mtok: price("completion"),
            cache_read_usd_per_mtok: price("input_cache_read"),
            cache_write_usd_per_mtok: price("input_cache_write"),
            tokens_per_sec: median(row.get("throughput_last_30m")),
            latency_ms: median(row.get("latency_last_30m")),
            tag,
        });
    }
    Ok(endpoints)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct CacheFile {
    /// By provider and base URL, then by model slug.
    #[serde(default)]
    providers: HashMap<String, HashMap<String, CachedEndpoints>>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedEndpoints {
    endpoints: Vec<ModelEndpoint>,
    fetched_at: DateTime<Utc>,
}

impl CachedEndpoints {
    fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        now.signed_duration_since(self.fetched_at)
            .to_std()
            .is_ok_and(|age| age < CACHE_TTL)
    }
}

pub(crate) fn cache_path() -> PathBuf {
    crate::util::grok_home::grok_home().join(CACHE_FILE)
}

fn read_cache(path: &Path) -> CacheFile {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), %error, "cannot read the endpoint cache");
            }
            return CacheFile::default();
        }
    };
    serde_json::from_slice(&data).unwrap_or_else(|error| {
        tracing::warn!(path = %path.display(), %error, "the endpoint cache is not valid; it is rebuilt");
        CacheFile::default()
    })
}

/// Add `fresh` to the cache file. A new read keeps what another process wrote.
fn write_cache(path: &Path, fresh: HashMap<String, HashMap<String, CachedEndpoints>>) {
    let mut file = read_cache(path);
    for (provider, models) in fresh {
        file.providers.entry(provider).or_default().extend(models);
    }
    let now = Utc::now();
    for models in file.providers.values_mut() {
        models.retain(|_, cached| cached.is_fresh(now));
    }
    file.providers.retain(|_, models| !models.is_empty());
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| serde_json::to_vec(&file).map_err(std::io::Error::other))
        .and_then(|json| std::fs::write(&tmp, json))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(error) = written {
        tracing::warn!(path = %path.display(), %error, "cannot write the endpoint cache");
        let _ = std::fs::remove_file(&tmp);
    }
}

struct EndpointRequest {
    provider_id: String,
    cache_key: String,
    model_key: String,
    slug: String,
    url: String,
    api_key: Option<String>,
    headers: Arc<Vec<(String, String)>>,
}

fn fetch_blocking(request: &EndpointRequest) -> Result<Vec<ModelEndpoint>, String> {
    use crate::remote::client::{allow_endpoint, provider_request_auth};
    allow_endpoint(&request.url).map_err(|e| e.to_string())?;
    let (auth, plain) = provider_request_auth(request.api_key.as_deref(), &request.headers);
    let mut http = crate::http::shared_startup_blocking_client().get(&request.url, auth);
    for (name, value) in &plain {
        http = http.header(name.clone(), value.clone());
    }
    let response = http.send().map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let answer: Value = response.json().map_err(|e| e.to_string())?;
    parse_endpoints(&answer)
}

/// Ask for the endpoints of every model whose listing row links them. A model
/// that fails is left out, and the next start asks for it again.
pub(crate) async fn fetch_endpoints(
    cfg: &config::Config,
    models: &IndexMap<String, DiscoveredModel>,
    cache_path: &Path,
) -> EndpointsByModel {
    let mut found = EndpointsByModel::new();
    if models.values().all(|m| m.endpoints_url.is_none()) {
        return found;
    }
    let cache = read_cache(cache_path);
    let now = Utc::now();
    let mut requests = Vec::new();
    for (provider_id, provider) in &cfg.model_providers {
        let base = provider
            .base_url
            .as_deref()
            .or(provider.api_base_url.as_deref())
            .unwrap_or_default();
        let cache_key = format!("{provider_id} {}", endpoint_url_key(base));
        let cached = cache.providers.get(&cache_key);
        let mut missing = Vec::new();
        for (model_key, model) in models.iter().filter(|(_, m)| m.provider_id == *provider_id) {
            let Some(url) = &model.endpoints_url else {
                continue;
            };
            let slug = model.slug();
            if slug.ends_with(":batch") {
                continue;
            }
            match cached.and_then(|c| c.get(slug)).filter(|c| c.is_fresh(now)) {
                Some(hit) => {
                    found.insert(model_key.clone(), hit.endpoints.clone());
                }
                None => missing.push((model_key.clone(), slug.to_owned(), url.clone())),
            }
        }
        if missing.is_empty() {
            continue;
        }
        let api_key = listing_credential(cfg, provider_id, provider).await;
        let headers = Arc::new(listing_headers(provider));
        requests.extend(
            missing
                .into_iter()
                .map(|(model_key, slug, url)| EndpointRequest {
                    provider_id: provider_id.clone(),
                    cache_key: cache_key.clone(),
                    model_key,
                    slug,
                    url,
                    api_key: api_key.clone(),
                    headers: headers.clone(),
                }),
        );
    }
    if requests.is_empty() {
        return found;
    }

    let workers = requests.len().min(MAX_IN_FLIGHT);
    let queue = Arc::new(Mutex::new(requests.into_iter()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..workers {
        let (queue, tx) = (queue.clone(), tx.clone());
        // The blocking client builds its own runtime, so it needs a thread
        // outside this.
        std::thread::spawn(move || {
            loop {
                let next = queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .next();
                let Some(request) = next else { return };
                let result = fetch_blocking(&request);
                if tx.send((request, result)).is_err() {
                    return;
                }
            }
        });
    }
    drop(tx);

    let mut fresh: HashMap<String, HashMap<String, CachedEndpoints>> = HashMap::new();
    let mut failures: BTreeMap<String, (usize, String)> = BTreeMap::new();
    while let Some((request, result)) = rx.recv().await {
        match result {
            Ok(endpoints) => {
                fresh.entry(request.cache_key).or_default().insert(
                    request.slug,
                    CachedEndpoints {
                        endpoints: endpoints.clone(),
                        fetched_at: Utc::now(),
                    },
                );
                found.insert(request.model_key, endpoints);
            }
            Err(error) => {
                failures
                    .entry(request.provider_id)
                    .or_insert_with(|| (0, format!("{}: {error}", request.slug)))
                    .0 += 1;
            }
        }
    }
    for (provider, (count, first)) in failures {
        tracing::warn!(
            %provider,
            count,
            first_failure = %first,
            "the endpoints of some models are unknown; their tiers are not offered"
        );
    }
    if !fresh.is_empty() {
        write_cache(cache_path, fresh);
    }
    found
}

/// Whether a config block names where its model goes, so it needs no plain entry behind it.
pub(crate) fn routes_itself(block: &ConfigModelOverride) -> bool {
    block.model_provider.is_some() || block.base_url.is_some() || block.api_base_url.is_some()
}

/// The id whose config block holds the route of `id`: the plain id for a pin.
pub(crate) fn routing_id<'a>(cfg: &config::Config, id: &'a str) -> &'a str {
    match split_pinned_model(id) {
        Some((plain, _)) if !cfg.config_models.get(id).is_some_and(routes_itself) => plain,
        _ => id,
    }
}

/// Every pinned id the config names.
pub(crate) fn configured_pins(cfg: &config::Config) -> BTreeSet<String> {
    let mut pins = BTreeSet::new();
    let mut add = |id: &str| {
        if split_pinned_model(id).is_some() {
            pins.insert(id.to_owned());
        }
    };
    let sections = [
        serde_json::to_value(&cfg.models),
        serde_json::to_value(&cfg.model_groups),
        serde_json::to_value(&cfg.goal),
    ];
    for section in sections {
        match section {
            Ok(value) => each_string(&value, &mut add),
            Err(error) => {
                tracing::error!(%error, "cannot read the model ids of a config section");
            }
        }
    }
    let role_models = cfg.subagents.roles.values().map(|r| r.model.as_deref());
    let persona_models = cfg.subagents.personas.values().map(|p| p.model.as_deref());
    cfg.subagents
        .models
        .values()
        .map(|id| Some(id.as_str()))
        .chain(role_models)
        .chain(persona_models)
        .chain([cfg.default_model_override.as_deref()])
        .chain(xai_grok_models::HARNESS_MODEL_SLOTS.iter().map(|_| None))
        .chain(cfg.config_models.keys().map(|key| Some(key.as_str())))
        .chain(
            cfg.model_providers
                .values()
                .flat_map(|p| p.favorite_models.iter().map(|id| Some(id.as_str()))),
        )
        .flatten()
        .for_each(&mut add);
    for slot in xai_grok_models::HARNESS_MODEL_SLOTS {
        if let Some(resolved) = cfg.resolve_harness_model(slot.id) {
            add(&resolved.value);
        }
    }
    pins
}

fn each_string(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(s) => visit(s),
        Value::Array(items) => items.iter().for_each(|item| each_string(item, visit)),
        Value::Object(map) => map.values().for_each(|item| each_string(item, visit)),
        _ => {}
    }
}

/// Why `tag` cannot be an endpoint of the model. `None` when it is one, or when nothing lists them.
pub(crate) fn unknown_tag_error(
    model: &str,
    tag: &str,
    listed: Option<&Vec<ModelEndpoint>>,
) -> Option<String> {
    let listed = listed.filter(|l| !l.is_empty())?;
    if listed.iter().any(|e| e.tag == tag) {
        return None;
    }
    let upstream = |tag: &str| tag.split('/').next().unwrap_or_default().to_owned();
    let wanted = upstream(tag);
    let same: Vec<&str> = listed
        .iter()
        .map(|e| e.tag.as_str())
        .filter(|t| upstream(t) == wanted)
        .collect();
    Some(if same.is_empty() {
        format!("no upstream `{wanted}` serves `{model}`, so `{tag}` is not an endpoint of it")
    } else {
        format!(
            "`{tag}` is not an endpoint of `{model}`. `{wanted}` serves it as: {}",
            same.join(", ")
        )
    })
}

/// The price of an endpoint, in USD per token. Unusable when the listing states none.
fn endpoint_pricing(endpoint: &ModelEndpoint) -> ModelPricing {
    let per_token = |usd: Option<f64>| usd.unwrap_or(0.0) / PER_MILLION;
    ModelPricing {
        input_per_token_usd: per_token(endpoint.input_usd_per_mtok),
        output_per_token_usd: per_token(endpoint.output_usd_per_mtok),
        cached_read_per_token_usd: per_token(endpoint.cache_read_usd_per_mtok),
        cache_creation_per_token_usd: per_token(endpoint.cache_write_usd_per_mtok),
    }
}

/// The entry that sends the model of `plain` to one endpoint only.
fn pinned_entry(
    cfg: &config::Config,
    plain_key: &str,
    plain: &ModelEntry,
    tag: &str,
    endpoint: Option<&ModelEndpoint>,
) -> ModelEntry {
    let mut entry = plain.clone();
    let info = &mut entry.info;
    let name = info.name.clone().unwrap_or_else(|| info.model.clone());
    let route = endpoint.map_or_else(
        || tag.to_owned(),
        |e| match e.variant() {
            Some(variant) => format!("{} {variant}", e.upstream),
            None => e.upstream.clone(),
        },
    );
    info.name = Some(format!("{name} \u{B7} {route}"));
    info.model = pin_model(&info.model, tag);
    for variant in &mut info.variants {
        variant.model_id = pin_model(&variant.model_id, tag);
    }
    info.pricing = endpoint.map(endpoint_pricing).unwrap_or_default();
    info.pricing_lookup_enabled = false;

    let block = cfg.config_models.get(plain_key);
    let provider = info
        .model_provider
        .as_deref()
        .and_then(|id| cfg.model_providers.get(id));
    let user_set_window = block
        .is_some_and(|b| b.context_window.is_some() || b.context_windows.is_some())
        || provider.is_some_and(|p| p.context_window.is_some() || p.context_windows.is_some());
    if !user_set_window
        && let Some(window) = endpoint
            .and_then(|e| e.context_window)
            .and_then(std::num::NonZeroU64::new)
    {
        info.context_window = window;
        info.context_windows.clear();
        info.context_window_pinned = true;
    }
    let user_set_output = block.is_some_and(|b| b.max_completion_tokens.is_some())
        || provider.is_some_and(|p| p.max_completion_tokens.is_some());
    if !user_set_output
        && let Some(max) = endpoint
            .and_then(|e| e.max_output_tokens)
            .and_then(|n| u32::try_from(n).ok())
    {
        info.max_completion_tokens = Some(max);
    }
    entry
}

/// Add an entry for each pin whose plain model is in `catalog`. `endpoints` is keyed by catalog
/// key. The filters that act on the plain model act on the pin too, because the entry is its copy.
pub(crate) fn add_pinned_entries(
    cfg: &config::Config,
    catalog: &mut IndexMap<String, ModelEntry>,
    wanted: &BTreeSet<String>,
    endpoints: &EndpointsByModel,
) {
    for pin in configured_pins(cfg).union(wanted) {
        let own_block = cfg.config_models.get(pin);
        if own_block.is_some_and(routes_itself) {
            continue;
        }
        // A block that only tunes a pinned model has no route, so its own entry cannot send.
        catalog.shift_remove(pin);
        let Some((plain_id, tag)) = split_pinned_model(pin) else {
            continue;
        };
        let Some(plain_key) = crate::agent::remote_config::resolve_catalog_key(
            catalog,
            &agent_client_protocol::ModelId::new(plain_id),
        ) else {
            continue;
        };
        let plain_key = plain_key.0.as_ref();
        let Some(plain) = catalog.get(plain_key) else {
            continue;
        };
        let listed = endpoints.get(plain_key);
        if let Some(error) = unknown_tag_error(plain_key, tag, listed) {
            tracing::error!(id = %pin, %error, "a pinned model id names no endpoint; it is left out");
            continue;
        }
        let endpoint = listed.and_then(|l| l.iter().find(|e| e.tag == tag));
        let mut entry = pinned_entry(cfg, plain_key, plain, tag, endpoint);
        if let Some(block) = own_block {
            entry = block.apply(pin, Some(entry), &cfg.endpoints);
        }
        let key = pin_model(plain_key, tag);
        crate::agent::remote_config::filter_pinned_entry(cfg, &key, &mut entry);
        crate::agent::model_pricing::register_listed_prices([(
            entry.info.model.clone(),
            entry.info.pricing.clone(),
        )]);
        if !crate::agent::remote_config::is_disabled(cfg, &key, &entry) {
            catalog.insert(key, entry);
        }
    }
}

/// `pricing` of the ACP model meta: USD per tokens, known rates only.
pub(crate) fn pricing_meta(pricing: &ModelPricing) -> Option<Value> {
    let rates = [
        ("inputUsdPerMtok", pricing.input_per_token_usd),
        ("outputUsdPerMtok", pricing.output_per_token_usd),
        ("cacheReadUsdPerMtok", pricing.cached_read_per_token_usd),
        ("cacheWriteUsdPerMtok", pricing.cache_creation_per_token_usd),
    ];
    let map: serde_json::Map<String, Value> = rates
        .into_iter()
        .filter(|(_, rate)| rate.is_finite() && *rate > 0.0)
        // Rounding drops the noise that the change of unit adds.
        .map(|(key, rate)| {
            let usd = (rate * PER_MILLION * 1e6).round() / 1e6;
            (key.to_owned(), Value::from(usd))
        })
        .collect();
    (!map.is_empty()).then_some(Value::Object(map))
}

#[cfg(test)]
#[path = "model_endpoints_tests.rs"]
mod tests;
