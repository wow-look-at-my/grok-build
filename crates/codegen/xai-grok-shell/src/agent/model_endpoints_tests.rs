// model_endpoints_tests.rs holds aggregator.

use std::sync::atomic::{AtomicUsize, Ordering};

use agent_client_protocol as acp;
use serde_json::json;

use super::*;
use crate::agent::model_provider_discovery::discover_provider_listings;
use crate::agent::remote_config::ModelsManager;

const SLUG: &str = "deepseek/deepseek-v4.1-flash-1017";
const PLAIN: &str = "openrouter/deepseek/deepseek-v4.1-flash-1017";
const PINNED: &str = "openrouter/deepseek/deepseek-v4.1-flash-1017#fireworks/ultrafast";

fn answer() -> Value {
    json!({ "data": { "id": SLUG, "endpoints": [
        {
            "provider_name": "Fireworks", "tag": "fireworks", "service_tier": null,
            "quantization": "unknown", "context_length": 1048576,
            "max_completion_tokens": null,
            "pricing": { "prompt": "0.0000003", "completion": "0.0000012" },
            "throughput_last_30m": null, "latency_last_30m": null, "status": 0,
        },
        {
            "provider_name": "Fireworks", "tag": "fireworks/ultrafast",
            "service_tier": "ultrafast", "quantization": "fp8", "context_length": 524288,
            "max_completion_tokens": 131072,
            "pricing": {
                "prompt": "0.0000012", "completion": "0.0000048",
                "input_cache_read": "0.00000012",
            },
            "throughput_last_30m": { "p50": 900.5, "p75": 950, "p90": 990, "p99": 1000 },
            "latency_last_30m": 210, "status": 0,
        },
        {
            "provider_name": "Fireworks", "tag": "fireworks", "quantization": "fp4",
            "pricing": { "prompt": "9", "completion": "9" },
        },
    ] } })
}

struct Server {
    base: String,
    endpoint_requests: Arc<AtomicUsize>,
    authorization: Arc<Mutex<Option<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An aggregator that lists one model with endpoints, its batch route, and one model without.
async fn aggregator() -> Server {
    use axum::routing::get;
    let endpoint_requests = Arc::new(AtomicUsize::new(0));
    let authorization = Arc::new(Mutex::new(None));
    let (hits, auth) = (endpoint_requests.clone(), authorization.clone());
    let details = format!("/api/v1/models/{SLUG}/endpoints");
    let listing = json!({ "data": [
        {
            "id": SLUG, "name": "DeepSeek: DeepSeek V4.1 Flash 1017", "context_length": 1048576,
            "pricing": { "prompt": "0.00000013", "completion": "0.00000059" },
            "links": { "details": details },
        },
        {
            "id": format!("{SLUG}:batch"), "context_length": 1048576,
            "links": { "details": details },
        },
        { "id": "vendor/plain", "context_length": 1000 },
    ] });
    let app = axum::Router::new()
        .route(
            "/api/v1/models",
            get(move || async move { axum::Json(listing) }),
        )
        .route(
            &details,
            get(move |headers: axum::http::HeaderMap| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                *auth.lock().unwrap() = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                axum::Json(answer())
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let task = xai_spawn::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server {
        base,
        endpoint_requests,
        authorization,
        task,
    }
}

fn config(base: &str, models: &str) -> config::Config {
    let toml = format!(
        "{models}\n[model_providers.openrouter]\nbase_url = \"{base}\"\napi_key = \"or-key\"\n"
    );
    config::Config::new_from_toml_cfg(&toml::from_str(&toml).unwrap()).unwrap()
}

/// A manager that discovered the aggregator, and read its endpoints when `endpoints` is set.
async fn manager(cfg: &config::Config, home: &Path, endpoints: bool) -> ModelsManager {
    let auth = Arc::new(xai_grok_login::AuthManager::new(
        home,
        xai_grok_login::GrokComConfig::default(),
    ));
    let manager = ModelsManager::from_config(cfg, Some(IndexMap::new()), auth).unwrap();
    manager.set_provider_models(discover_provider_listings(cfg).await.models);
    if endpoints {
        manager.load_model_endpoints(&home.join(CACHE_FILE)).await;
    }
    manager
}

#[test]
fn endpoint_rows_give_prices_per_million_and_median_speed() {
    let endpoints = parse_endpoints(&answer()).unwrap();
    assert_eq!(endpoints.len(), 2, "one tag is one endpoint");
    let close = |value: Option<f64>, wanted: f64| {
        assert!((value.unwrap() - wanted).abs() < 1e-9, "{value:?}");
    };
    let plain = &endpoints[0];
    assert_eq!(plain.quantization, None);
    assert_eq!(plain.tokens_per_sec, None);
    close(plain.input_usd_per_mtok, 0.3);
    assert_eq!(plain.cache_read_usd_per_mtok, None);
    let fast = &endpoints[1];
    assert_eq!(fast.service_tier.as_deref(), Some("ultrafast"));
    assert_eq!(fast.quantization.as_deref(), Some("fp8"));
    close(fast.tokens_per_sec, 900.5);
    close(fast.latency_ms, 210.0);
    close(fast.output_usd_per_mtok, 4.8);
    assert!(parse_endpoints(&json!({ "error": "x" })).is_err());
}

#[test]
fn an_endpoint_link_stays_on_the_origin_of_the_listing() {
    let listing = "https://openrouter.ai/api/v1/models";
    assert_eq!(
        endpoints_url(listing, "/api/v1/models/a/b/endpoints").as_deref(),
        Some("https://openrouter.ai/api/v1/models/a/b/endpoints")
    );
    for link in [
        "https://evil.example/a/endpoints",
        "//evil.example/a/endpoints",
        "http://openrouter.ai/a/endpoints",
        "/docs/a/b",
    ] {
        assert_eq!(endpoints_url(listing, link), None, "{link}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_start_reads_the_endpoints_from_the_cache() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let cfg = config(&server.base, "");
    let first = manager(&cfg, home.path(), true).await;
    assert_eq!(server.endpoint_requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        server.authorization.lock().unwrap().as_deref(),
        Some("Bearer or-key")
    );
    let second = manager(&cfg, home.path(), true).await;
    assert_eq!(
        server.endpoint_requests.load(Ordering::SeqCst),
        1,
        "a fresh cache needs no request"
    );
    let catalog = second.endpoint_catalog();
    assert_eq!(catalog, first.endpoint_catalog());
    assert!(catalog.complete);
    assert_eq!(catalog.endpoints.keys().collect::<Vec<_>>(), [PLAIN]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_endpoint_listing_is_not_cached() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let cfg = config(&server.base, "");
    let mut models = discover_provider_listings(&cfg).await.models;
    models[PLAIN].endpoints_url = Some(format!("{}/missing/endpoints", server.base));
    let cache = home.path().join(CACHE_FILE);
    assert!(fetch_endpoints(&cfg, &models, &cache).await.is_empty());
    assert!(!cache.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pinned_id_gets_its_own_entry_with_the_price_of_the_endpoint() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let cfg = config(&server.base, "");
    let manager = manager(&cfg, home.path(), true).await;
    assert!(!manager.models().contains_key(PINNED));
    assert!(manager.ensure_pinned(PINNED));

    let models = manager.models();
    let info = &models[PINNED].info;
    assert_eq!(info.model, format!("{SLUG}#fireworks/ultrafast"));
    assert_eq!(
        info.name.as_deref(),
        Some("DeepSeek V4.1 Flash 1017 \u{B7} Fireworks ultrafast")
    );
    assert_eq!(info.model_provider.as_deref(), Some("openrouter"));
    assert_eq!(info.context_window.get(), 524_288);
    assert_eq!(info.max_completion_tokens, Some(131_072));
    assert_eq!(
        models[PINNED].own_credential().as_deref(),
        Some("or-key"),
        "a pin keeps the credential"
    );
    assert_eq!(
        pricing_meta(&info.pricing),
        Some(json!({
            "inputUsdPerMtok": 1.2, "outputUsdPerMtok": 4.8, "cacheReadUsdPerMtok": 0.12,
        }))
    );
    assert_eq!(models[PLAIN].info.model, SLUG, "the plain entry stays");

    // The route of a session tells both entries apart.
    let route = |model: &str| manager.route_catalog_key(model, &server.base).unwrap();
    assert_eq!(route(&info.model).0.as_ref(), PINNED);
    assert_eq!(route(SLUG).0.as_ref(), PLAIN);

    // The ACP state carries the price.
    let id = acp::ModelId::new(PINNED);
    let meta = manager.available()[&id].meta.clone().unwrap();
    assert_eq!(meta["pricing"]["outputUsdPerMtok"], json!(4.8));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wire_id_with_a_pin_finds_the_same_entry() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let manager = manager(&config(&server.base, ""), home.path(), true).await;
    let wire = format!("{SLUG}#fireworks/ultrafast");
    assert!(manager.ensure_pinned(&wire));
    assert_eq!(manager.catalog_key(&wire).unwrap().0.as_ref(), PINNED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_tag_is_an_error_and_never_the_plain_model() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let manager = manager(&config(&server.base, ""), home.path(), true).await;
    let id = format!("{PLAIN}#fireworks/warp");
    assert!(!manager.ensure_pinned(&id));
    assert_eq!(manager.catalog_key(&id), None);
    let error = manager.pin_error(&id).unwrap();
    for part in ["fireworks/warp", "fireworks/ultrafast"] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!manager.ensure_pinned("openrouter/nobody/none#fireworks"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_with_no_known_endpoint_shows_no_price() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let manager = manager(&config(&server.base, ""), home.path(), false).await;
    assert!(!manager.endpoint_catalog().complete);
    assert!(manager.ensure_pinned(PINNED));
    let models = manager.models();
    let info = &models[PINNED].info;
    assert!(!models[PLAIN].info.pricing.is_unusable());
    assert!(
        info.pricing.is_unusable(),
        "the plain price is not this one"
    );
    assert_eq!(
        info.name.as_deref(),
        Some("DeepSeek V4.1 Flash 1017 \u{B7} fireworks/ultrafast")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_is_no_way_round_the_allowlist() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    for (allowed, selectable) in [
        // This glob matches the tag of the pin and not the plain model.
        ("*ultrafast", false),
        ("openrouter/deepseek/*1017", true),
        (PINNED, true),
    ] {
        // Startup refuses a list that matches no model, and the listing comes later.
        let models = format!(
            "[models]\nallowed_models = [\"local\", \"{allowed}\"]\n\
             [model.local]\nbase_url = \"https://local.example/v1\"\n"
        );
        let manager = manager(&config(&server.base, &models), home.path(), true).await;
        manager.ensure_pinned(PINNED);
        let entry = &manager.models()[PINNED];
        assert_eq!(entry.info.user_selectable, selectable, "{allowed}");
    }
    let disabled = "[models]\ndisabled_models = [\"openrouter/deepseek/*\"]";
    let manager = manager(&config(&server.base, disabled), home.path(), true).await;
    assert!(!manager.ensure_pinned(PINNED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_default_pin_is_the_current_model_and_survives_a_reload() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let default = format!("[models]\ndefault = \"{PINNED}\"");
    let cfg = config(&server.base, &default);
    let manager = manager(&cfg, home.path(), true).await;
    assert_eq!(manager.current_model_id().0.as_ref(), PINNED);
    let runtime = format!("{PLAIN}#fireworks");
    assert!(manager.ensure_pinned(&runtime));
    manager.apply_config(cfg);
    let models = manager.models();
    assert!(models.contains_key(PINNED));
    assert!(models.contains_key(&runtime), "a reload keeps a chosen pin");
    assert_eq!(manager.current_model_id().0.as_ref(), PINNED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_block_that_only_tunes_a_pin_keeps_its_route() {
    let server = aggregator().await;
    let home = tempfile::tempdir().unwrap();
    let block = format!("[model.\"{PINNED}\"]\ncontext_window = 200000");
    let cfg = config(&server.base, &block);
    let manager = manager(&cfg, home.path(), true).await;
    let entry = &manager.models()[PINNED];
    assert_eq!(entry.info.context_window.get(), 200_000);
    assert_eq!(entry.info.base_url, server.base);
    assert_eq!(entry.info.model, format!("{SLUG}#fireworks/ultrafast"));
    assert_eq!(routing_id(&cfg, PINNED), PLAIN);
}

#[test]
fn the_config_names_its_pins_in_every_section() {
    let toml = "
        [models]
        favorite_models = [\"a/fav#x\", \"a/plain\"]
        goal_planner = \"a/slot#x\"
        [subagents.models]
        explore = \"a/child#x\"
        [model_providers.a]
        base_url = \"https://a.example/v1\"
        favorite_models = [\"a/provider#x\"]
    ";
    let cfg = config::Config::new_from_toml_cfg(&toml::from_str(toml).unwrap()).unwrap();
    let pins: Vec<String> = configured_pins(&cfg).into_iter().collect();
    assert_eq!(pins, ["a/child#x", "a/fav#x", "a/provider#x", "a/slot#x"]);
}

#[test]
fn a_pinned_id_is_never_looked_up_in_the_price_catalog() {
    let id = "vendor/unpriced-model#upstream/fast";
    assert!(crate::agent::model_pricing::resolve(id).is_unusable());
    crate::agent::model_pricing::register_listed_prices([(
        id.to_owned(),
        ModelPricing {
            input_per_token_usd: 1e-6,
            ..ModelPricing::default()
        },
    )]);
    let price = crate::agent::model_pricing::resolve(id);
    assert_eq!(price.input_per_token_usd, 1e-6);
}
