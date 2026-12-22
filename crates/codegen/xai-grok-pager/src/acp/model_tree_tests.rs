// model_tree_tests.rs holds groups.

use super::*;

const ULTRAFAST: &str = "openrouter/deepseek/deepseek-v4.1-flash-1017#fireworks/ultrafast";

type Row<'a> = (&'a str, &'a str, Option<&'a str>);

fn available(rows: &[Row<'_>]) -> IndexMap<acp::ModelId, acp::ModelInfo> {
    rows.iter()
        .map(|(id, name, provider)| {
            let id = acp::ModelId::new((*id).to_owned());
            let meta = provider.map(|provider| {
                let mut meta = serde_json::Map::new();
                meta.insert("provider".into(), provider.into());
                meta
            });
            let info = acp::ModelInfo::new(id.clone(), (*name).to_owned()).meta(meta);
            (id, info)
        })
        .collect()
}

fn endpoint(upstream: &str, tag: &str, price: f64, speed: Option<f64>) -> ModelEndpoint {
    ModelEndpoint {
        tag: tag.to_owned(),
        upstream: upstream.to_owned(),
        input_usd_per_mtok: Some(price),
        output_usd_per_mtok: Some(price * 4.0),
        tokens_per_sec: speed,
        ..ModelEndpoint::default()
    }
}

fn tree(rows: &[Row<'_>]) -> ModelTree {
    ModelTree::build(&available(rows), &ModelEndpointCatalog::default(), None)
}

/// The ids of each model, in tree order.
fn groups(rows: &[Row<'_>]) -> Vec<Vec<String>> {
    tree(rows)
        .models
        .iter()
        .map(|model| model.leaves().map(|leaf| leaf.id.clone()).collect())
        .collect()
}

/// Flash models on an aggregator, as its listing shows them.
fn flash_rows() -> Vec<Row<'static>> {
    vec![
        (
            "openrouter/deepseek/deepseek-v4.1-flash",
            "DeepSeek V4.1 Flash",
            Some("openrouter"),
        ),
        (
            "openrouter/deepseek/deepseek-v4.1-flash-1017",
            "DeepSeek V4.1 Flash 1017",
            Some("openrouter"),
        ),
        (
            "openrouter/z-ai/glm-5.3-flash",
            "GLM 5.3 Flash",
            Some("openrouter"),
        ),
    ]
}

fn flash_endpoints() -> ModelEndpointCatalog {
    let mut catalog = ModelEndpointCatalog {
        complete: true,
        ..ModelEndpointCatalog::default()
    };
    catalog.endpoints.insert(
        "openrouter/deepseek/deepseek-v4.1-flash".into(),
        vec![
            endpoint("Fireworks", "fireworks", 0.3, None),
            endpoint("Parasail", "parasail/fast", 0.45, None),
        ],
    );
    catalog.endpoints.insert(
        "openrouter/deepseek/deepseek-v4.1-flash-1017".into(),
        vec![
            endpoint("DeepInfra", "deepinfra/fp8/priority", 0.21, None),
            endpoint("DeepInfra", "deepinfra/fp8", 0.14, None),
            endpoint("Fireworks", "fireworks/spot/flex", 0.075, None),
            endpoint("Fireworks", "fireworks", 0.3, None),
            endpoint("Fireworks", "fireworks/ultrafast", 1.2, Some(912.4)),
            endpoint("Together", "together/fast", 0.6, None),
        ],
    );
    catalog
}

fn flash_tree() -> ModelTree {
    ModelTree::build(&available(&flash_rows()), &flash_endpoints(), None)
}

#[test]
fn spellings_of_one_model_are_one_group() {
    for rows in [
        // `.` and `-` between digits.
        [
            ("a/claude-opus-4.5", "Claude Opus 4.5", Some("a")),
            ("b/claude-opus-4-5", "claude-opus-4-5", Some("b")),
        ],
        // A built-in model and a provider's listing of it.
        [
            ("grok-4.7", "Grok 4.7", None),
            ("local/grok-4.7", "grok-4.7", Some("local")),
        ],
        // A slug with no vendor joins the only vendor that has it.
        [
            (
                "or/anthropic/claude-opus-4.5",
                "Claude Opus 4.5",
                Some("or"),
            ),
            ("gw/claude-opus-4-5", "opus", Some("gw")),
        ],
        // Spellings of one vendor.
        [
            ("or/deepseek/deepseek-v4", "DeepSeek V4", Some("or")),
            ("tg/deepseek-ai/deepseek-v4", "DeepSeek V4", Some("tg")),
        ],
        // Fireworks writes the version its own way.
        [
            (
                "or/deepseek/deepseek-v4.1-flash",
                "DeepSeek V4.1 Flash",
                Some("or"),
            ),
            (
                "fw/accounts/fireworks/models/deepseek-v4p1-flash",
                "deepseek-v4p1-flash",
                Some("fw"),
            ),
        ],
        // The user gave ids one name, on providers.
        [
            ("a/opus-latest", "Opus", Some("a")),
            ("b/claude-opus-4-5", "Opus", Some("b")),
        ],
    ] {
        assert_eq!(groups(&rows).len(), 1, "{rows:?}");
    }
}

#[test]
fn different_models_stay_apart() {
    for rows in [
        // A name is no evidence inside one provider.
        [
            ("gw/opus", "Opus", Some("gw")),
            ("gw/opus-fast", "Opus", Some("gw")),
        ],
        [
            ("p/meta/llama-3", "Llama 3", Some("p")),
            ("q/nvidia/llama-3", "Llama 3", Some("q")),
        ],
        [
            ("gw/grok-4", "Grok 4", Some("gw")),
            ("gw/grok-4-fast", "Grok 4 Fast", Some("gw")),
        ],
        [
            ("or/x", "X", Some("or")),
            ("or/x:free", "X (free)", Some("or")),
        ],
        [
            ("or/deepseek/deepseek-v4.1-flash", "V4.1 Flash", Some("or")),
            (
                "or/deepseek/deepseek-v4.1-flash-1017",
                "V4.1 Flash 1017",
                Some("or"),
            ),
        ],
        // `4p1` is a version only in a Fireworks id.
        [
            ("a/model-4p1", "model-4p1", Some("a")),
            ("b/model-4.1", "model-4.1", Some("b")),
        ],
    ] {
        assert_eq!(groups(&rows).len(), 2, "{rows:?}");
    }
}

#[test]
fn a_slug_with_no_vendor_joins_none_of_several() {
    let found = groups(&[
        ("p/meta/llama-3", "Meta Llama", Some("p")),
        ("p/nvidia/llama-3", "Nvidia Llama", Some("p")),
        ("q/llama-3", "Some Llama", Some("q")),
    ]);
    assert_eq!(found.len(), 3, "{found:?}");
}

#[test]
fn models_that_keep_one_name_show_their_slugs() {
    let tree = tree(&[
        ("gw/opus", "Opus", Some("gw")),
        ("gw/opus-fast", "Opus", Some("gw")),
    ]);
    let names: Vec<&str> = tree.models.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"Opus (opus-fast)"), "{names:?}");
    assert_ne!(names.first(), names.last());
}

#[test]
fn two_providers_on_one_url_are_two_nodes() {
    let mut models = available(&[
        ("work/opus", "Opus", Some("work")),
        ("home/opus", "Opus", Some("home")),
    ]);
    for info in models.values_mut() {
        if let Some(meta) = info.meta.as_mut() {
            meta.insert("endpoint".into(), "gw.example".into());
        }
    }
    let tree = ModelTree::build(&models, &ModelEndpointCatalog::default(), None);
    let [model] = tree.models.as_slice() else {
        panic!("one model, got {:?}", tree.models);
    };
    let labels: Vec<&str> = model.providers.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(labels, ["work (gw.example)", "home (gw.example)"]);
}

#[test]
fn a_fireworks_router_is_a_tier_of_its_model() {
    let tree = tree(&[
        (
            "fw/accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast",
            "ultrafast router",
            Some("fw"),
        ),
        (
            "fw/accounts/fireworks/models/deepseek-v4p1-flash-1017",
            "DeepSeek V4.1 Flash 1017",
            Some("fw"),
        ),
        (
            "fw/accounts/fireworks/models/other-fast",
            "Other Fast",
            Some("fw"),
        ),
    ]);
    assert_eq!(tree.models.len(), 2, "{:?}", tree.models);
    let flash = tree
        .model_for_token("DeepSeek V4.1 Flash 1017")
        .expect("the model");
    let tiers: Vec<&str> = flash.leaves().map(|leaf| leaf.label.as_str()).collect();
    assert_eq!(tiers, ["standard", "ultrafast"]);
    assert_eq!(flash.providers.len(), 1);
}

#[test]
fn a_batch_route_is_listed_only_while_it_runs() {
    let models = available(&[
        ("or/x", "X", Some("or")),
        ("or/x:batch", "X (batch)", Some("or")),
    ]);
    let none = ModelEndpointCatalog::default();
    assert_eq!(ModelTree::build(&models, &none, None).models.len(), 1);
    let batch = acp::ModelId::new("or/x:batch".to_owned());
    assert_eq!(
        ModelTree::build(&models, &none, Some(&batch)).models.len(),
        2
    );
}

#[test]
fn an_aggregator_lists_its_upstreams_and_their_tiers() {
    let tree = flash_tree();
    let model = tree
        .model_for_token("DeepSeek V4.1 Flash 1017")
        .expect("the model");
    let providers: Vec<(&str, &str, usize)> = model
        .providers
        .iter()
        .map(|p| (p.label.as_str(), p.detail.as_str(), p.tiers.len()))
        .collect();
    assert_eq!(
        providers,
        [
            ("openrouter", "picks the upstream", 1),
            ("DeepInfra", "via openrouter", 2),
            ("Fireworks", "via openrouter", 3),
            ("Together", "via openrouter", 1),
        ]
    );
    let rows = tree.rows(&TreePath {
        model: "DeepSeek V4.1 Flash 1017".into(),
        provider: Some("openrouter/fireworks".into()),
    });
    let shown: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("standard", "$0.30 in · $1.20 out · via openrouter"),
            (
                "ultrafast",
                "912 tok/s · $1.20 in · $4.80 out · via openrouter"
            ),
            ("spot/flex", "$0.075 in · $0.30 out · via openrouter"),
        ]
    );
}

#[test]
fn a_model_with_one_endpoint_has_no_level_below_it() {
    let mut catalog = ModelEndpointCatalog::default();
    catalog.endpoints.insert(
        "openrouter/z-ai/glm-5.3-flash".into(),
        vec![endpoint("Z.AI", "z-ai", 0.1, None)],
    );
    let tree = ModelTree::build(&available(&flash_rows()), &catalog, None);
    let rows = tree.search("glm z.ai");
    let ids: Vec<Option<&str>> = rows.iter().map(|row| row.leaf.as_deref()).collect();
    assert_eq!(ids, [Some("openrouter/z-ai/glm-5.3-flash")]);
}

#[test]
fn a_query_for_a_tier_finds_that_endpoint_first() {
    let tree = flash_tree();
    for query in [
        "fireworks superfast deepseek flash",
        "deepseek flash fireworks ultrafast",
        "fireworks superfast 900 tok/s deepseek flash tier",
        "fireworks 900tok/s deepseek v4.1 flash",
        "Quick FIREWORKS DeepSeek 1017",
    ] {
        let rows = tree.search(query);
        let first = rows.first().unwrap_or_else(|| panic!("{query}: no row"));
        assert_eq!(first.leaf.as_deref(), Some(ULTRAFAST), "{query}");
        assert_eq!(
            first.label, "DeepSeek V4.1 Flash 1017 \u{203A} Fireworks \u{203A} ultrafast",
            "{query}"
        );
    }
}

#[test]
fn a_query_for_a_model_finds_the_model() {
    let tree = flash_tree();
    let rows = tree.search("deepseek flash");
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["DeepSeek V4.1 Flash", "DeepSeek V4.1 Flash 1017"]);
    assert!(rows.iter().all(|row| row.opens.is_some()));
    assert!(tree.search("no such model").is_empty());
}

#[test]
fn a_speed_nobody_reported_is_not_shown() {
    let tree = flash_tree();
    let leaf = tree
        .leaf("openrouter/deepseek/deepseek-v4.1-flash-1017#together/fast")
        .expect("the leaf");
    assert_eq!(leaf.facts, "$0.60 in · $2.40 out");
}

#[test]
fn an_id_leads_back_to_the_level_that_lists_it() {
    let tree = flash_tree();
    let parent = tree.parent_of(ULTRAFAST).expect("a tier has a parent");
    assert_eq!(
        parent,
        TreePath {
            model: "DeepSeek V4.1 Flash 1017".into(),
            provider: Some("openrouter/fireworks".into()),
        }
    );
    assert!(tree.is_below(&parent, ULTRAFAST));
    assert!(!tree.is_below(&parent, "openrouter/deepseek/deepseek-v4.1-flash-1017"));
    assert_eq!(tree.parent_of("openrouter/z-ai/glm-5.3-flash"), None);
}

#[test]
fn a_pin_in_use_is_in_the_tree_with_no_listing() {
    let current = acp::ModelId::new(ULTRAFAST.to_owned());
    let tree = ModelTree::build(
        &available(&flash_rows()),
        &ModelEndpointCatalog::default(),
        Some(&current),
    );
    assert_eq!(
        tree.path_label(ULTRAFAST).as_deref(),
        Some("DeepSeek V4.1 Flash 1017 \u{203A} fireworks")
    );
    assert!(tree.without_pins().leaf(ULTRAFAST).is_none());
}

/// A keystroke runs one search over the whole catalog.
#[test]
fn a_search_over_a_large_catalog_finds_every_match() {
    let ids: Vec<(String, String)> = (0..500)
        .map(|n| (format!("or/v/model-{n}"), format!("Model {n}")))
        .collect();
    let rows: Vec<Row<'_>> = ids
        .iter()
        .map(|(id, name)| (id.as_str(), name.as_str(), Some("or")))
        .collect();
    let mut catalog = ModelEndpointCatalog::default();
    for (id, _) in &ids {
        let endpoints = (0..10)
            .map(|n| endpoint(&format!("Up{n}"), &format!("up{n}/fast"), 1.0, None))
            .collect();
        catalog.endpoints.insert(id.clone(), endpoints);
    }
    let tree = ModelTree::build(&available(&rows), &catalog, None);
    assert_eq!(tree.search("superfast up3").len(), 500);
}
