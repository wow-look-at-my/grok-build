//! The model card: what a tooltip says about one model. A fact nobody reported has no row.

use agent_client_protocol as acp;
use xai_grok_sampling_types::model_endpoint::{ModelEndpoint, split_pinned_model};
use xai_grok_shell::sampling::types::{endpoint_meta, loaded_in_vram_meta, provider_meta};

use super::tooltip::{TooltipCard, TooltipSource};
use crate::acp::model_state::ModelState;
use crate::slash::commands::context_window::format_window;

type Meta = serde_json::Map<String, serde_json::Value>;

/// The catalog id that `source` names in `models`. A display name that several
/// models share names none: a card for the wrong provider is worse than no card.
pub fn model_id_of(models: &ModelState, source: &TooltipSource) -> Option<acp::ModelId> {
    match source {
        TooltipSource::Text(_) => None,
        TooltipSource::Model(id) => known_id(models, id),
        TooltipSource::ModelNamed(name) => known_id(models, name).or_else(|| {
            let mut named = models
                .available
                .iter()
                .filter(|(_, info)| info.name.eq_ignore_ascii_case(name));
            let (id, _) = named.next()?;
            named.next().is_none().then(|| id.clone())
        }),
    }
}

/// `id` when the catalog holds it, or holds the model that it pins to an endpoint.
fn known_id(models: &ModelState, id: &str) -> Option<acp::ModelId> {
    let wanted = acp::ModelId::new(std::sync::Arc::from(id));
    let plain = |(model, _): (&str, &str)| acp::ModelId::new(std::sync::Arc::from(model));
    let known = models.available.contains_key(&wanted)
        || split_pinned_model(id)
            .map(plain)
            .is_some_and(|plain| models.available.contains_key(&plain));
    known.then_some(wanted)
}

/// The card of the model that `source` names.
pub fn card_for(models: &ModelState, source: &TooltipSource) -> Option<TooltipCard> {
    if let TooltipSource::Text(text) = source {
        return Some(TooltipCard {
            title: text.clone(),
            rows: Vec::new(),
        });
    }
    let id = model_id_of(models, source)?;
    model_card(models, &id, models.endpoint_for(id.0.as_ref()))
}

/// The card of the model `id`. `endpoint` is the endpoint that a pinned id names, when a listing has it.
pub fn model_card(
    models: &ModelState,
    id: &acp::ModelId,
    endpoint: Option<&ModelEndpoint>,
) -> Option<TooltipCard> {
    let pin = split_pinned_model(id.0.as_ref());
    let own = models.available.get(id);
    let info = own.or_else(|| {
        let (plain, _) = pin?;
        models
            .available
            .get(&acp::ModelId::new(std::sync::Arc::from(plain)))
    })?;
    let meta = info.meta.as_ref();
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: Option<String>| {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            rows.push((label.to_owned(), value));
        }
    };

    row("id", Some(id.0.to_string()));
    row("provider", provider_text(meta));
    row(
        "served by",
        pin.map(|(_, tag)| match endpoint {
            Some(endpoint) => match endpoint.variant() {
                Some(variant) => format!("{} · {variant}", endpoint.upstream),
                None => endpoint.upstream.clone(),
            },
            None => tag.to_owned(),
        }),
    );
    // The plain model's price is not the price of a pinned endpoint.
    let price = match endpoint {
        Some(endpoint) => price_text(
            endpoint.input_usd_per_mtok,
            endpoint.output_usd_per_mtok,
            endpoint.cache_read_usd_per_mtok,
        ),
        None => own.and_then(|own| meta_price(own.meta.as_ref())),
    };
    row("cost", price.map(|price| format!("{price} per M tokens")));
    row(
        "speed",
        endpoint
            .and_then(|e| positive(e.tokens_per_sec))
            .map(|rate| format!("{rate:.0} tok/s")),
    );
    row(
        "latency",
        endpoint
            .and_then(|e| positive(e.latency_ms))
            .map(latency_text),
    );
    row("quant", endpoint.and_then(|e| e.quantization.clone()));
    row(
        "context",
        endpoint
            .and_then(|e| e.context_window)
            .or_else(|| meta?.get("totalContextTokens")?.as_u64())
            .filter(|tokens| *tokens > 0)
            .map(tokens_text),
    );
    row(
        "max output",
        endpoint
            .and_then(|e| e.max_output_tokens)
            .filter(|tokens| *tokens > 0)
            .map(tokens_text),
    );
    row("effort", effort_text(models, &info.model_id));
    row(
        "in VRAM",
        loaded_in_vram_meta(meta).map(|loaded| if loaded { "yes" } else { "no" }.to_owned()),
    );

    Some(TooltipCard {
        title: if info.name.trim().is_empty() {
            id.0.to_string()
        } else {
            info.name.clone()
        },
        rows,
    })
}

fn provider_text(meta: Option<&Meta>) -> Option<String> {
    match (provider_meta(meta), endpoint_meta(meta)) {
        (Some(provider), Some(host)) => Some(format!("{provider} ({host})")),
        (Some(name), None) | (None, Some(name)) => Some(name.to_owned()),
        (None, None) => None,
    }
}

fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value > 0.0)
}

fn meta_price(meta: Option<&Meta>) -> Option<String> {
    let pricing = meta?.get("pricing")?;
    let rate = |key: &str| pricing.get(key).and_then(serde_json::Value::as_f64);
    price_text(
        rate("inputUsdPerMtok"),
        rate("outputUsdPerMtok"),
        rate("cacheReadUsdPerMtok"),
    )
}

/// `$1.20 in · $4.80 out · $0.12 cached`. A rate of zero counts as unknown.
fn price_text(input: Option<f64>, output: Option<f64>, cached: Option<f64>) -> Option<String> {
    let parts: Vec<String> = [(input, "in"), (output, "out"), (cached, "cached")]
        .into_iter()
        .filter_map(|(rate, name)| Some(format!("{} {name}", dollars(positive(rate)?))))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Dollars with cents, and up to more digits for a rate that needs them.
fn dollars(rate: f64) -> String {
    if rate < 0.0001 {
        return "<$0.0001".to_owned();
    }
    let mut text = format!("{rate:.4}");
    for _ in 0..2 {
        if text.ends_with('0') {
            text.pop();
        }
    }
    format!("${text}")
}

fn latency_text(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else {
        format!("{ms:.0} ms")
    }
}

/// `1M`, `200k`, or about that many when the count is not round.
fn tokens_text(tokens: u64) -> String {
    let exact = format_window(tokens);
    if exact.ends_with('m') {
        exact.to_uppercase()
    } else if exact.ends_with('k') || tokens < 10_000 {
        exact
    } else if tokens < 1_000_000 {
        format!("{}k", tokens / 1_000)
    } else {
        let tenths = tokens / 100_000;
        match tenths % 10 {
            0 => format!("{}M", tenths / 10),
            tenth => format!("{}.{tenth}M", tenths / 10),
        }
    }
}

/// The effort the model runs at, or starts at, and the levels it takes.
fn effort_text(models: &ModelState, id: &acp::ModelId) -> Option<String> {
    let current = models.preselected_effort_option_for(id)?;
    let levels: Vec<String> = models
        .reasoning_effort_options_for(id)
        .into_iter()
        .map(|option| option.value.to_string())
        .collect();
    Some(format!("{} (of {})", current.value, levels.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn models(entries: &[(&str, &str, serde_json::Value)]) -> ModelState {
        let mut state = ModelState::default();
        for (id, name, meta) in entries {
            let id = acp::ModelId::new(Arc::from(*id));
            let info =
                acp::ModelInfo::new(id.clone(), (*name).to_owned()).meta(meta.as_object().cloned());
            state.available.insert(id, info);
        }
        state
    }

    fn rows(card: &TooltipCard) -> Vec<(&str, &str)> {
        card.rows
            .iter()
            .map(|(label, value)| (label.as_str(), value.as_str()))
            .collect()
    }

    fn listed() -> ModelState {
        models(&[(
            "openrouter/flash",
            "DeepSeek Flash",
            serde_json::json!({
                "provider": "openrouter",
                "endpoint": "openrouter.ai",
                "totalContextTokens": 1_048_576,
                "pricing": { "inputUsdPerMtok": 0.3, "outputUsdPerMtok": 1.2, "cacheReadUsdPerMtok": 0.0075 },
                "supportsReasoningEffort": true,
                "reasoningEffort": "high",
                "loadedInVram": true,
            }),
        )])
    }

    #[test]
    fn a_plain_model_says_what_the_catalog_knows() {
        let models = listed();
        let card = card_for(&models, &TooltipSource::Model("openrouter/flash".into())).unwrap();
        assert_eq!(card.title, "DeepSeek Flash");
        let rows = rows(&card);
        assert_eq!(
            rows[..4],
            [
                ("id", "openrouter/flash"),
                ("provider", "openrouter (openrouter.ai)"),
                ("cost", "$0.30 in · $1.20 out · $0.0075 cached per M tokens"),
                ("context", "1M"),
            ]
        );
        assert!(rows[4].0 == "effort" && rows[4].1.starts_with("high (of "));
        assert_eq!(rows[5], ("in VRAM", "yes"));
    }

    #[test]
    fn a_pinned_model_says_what_its_endpoint_gives() {
        let models = listed();
        let id = acp::ModelId::new(Arc::from("openrouter/flash#fireworks/ultrafast"));
        let endpoint = ModelEndpoint {
            tag: "fireworks/ultrafast".into(),
            upstream: "Fireworks".into(),
            input_usd_per_mtok: Some(1.2),
            output_usd_per_mtok: Some(4.8),
            tokens_per_sec: Some(900.4),
            latency_ms: Some(350.0),
            quantization: Some("fp8".into()),
            max_output_tokens: Some(384_000),
            ..ModelEndpoint::default()
        };
        let card = model_card(&models, &id, Some(&endpoint)).unwrap();
        let rows = rows(&card);
        assert_eq!(
            rows[..9],
            [
                ("id", "openrouter/flash#fireworks/ultrafast"),
                ("provider", "openrouter (openrouter.ai)"),
                ("served by", "Fireworks · ultrafast"),
                ("cost", "$1.20 in · $4.80 out per M tokens"),
                ("speed", "900 tok/s"),
                ("latency", "350 ms"),
                ("quant", "fp8"),
                ("context", "1M"),
                ("max output", "384k"),
            ]
        );
    }

    #[test]
    fn a_pinned_model_never_shows_the_plain_price() {
        let source = TooltipSource::Model("openrouter/flash#fireworks/ultrafast".into());
        let card = card_for(&listed(), &source).unwrap();
        let rows = rows(&card);
        assert!(rows.contains(&("served by", "fireworks/ultrafast")));
        assert!(!rows.iter().any(|(label, _)| *label == "cost"), "{rows:?}");
    }

    #[test]
    fn a_model_with_nothing_known_shows_its_id_alone() {
        let models = models(&[("m", "M", serde_json::json!({ "totalContextTokens": 0 }))]);
        let card = card_for(&models, &TooltipSource::Model("m".into())).unwrap();
        assert_eq!(card.title, "M");
        assert_eq!(rows(&card), vec![("id", "m")]);
    }

    #[test]
    fn a_shared_name_names_no_model() {
        let models = models(&[
            ("a/opus", "Opus", serde_json::json!({})),
            ("b/opus", "Opus", serde_json::json!({})),
            ("solo", "Solo", serde_json::json!({})),
        ]);
        let named = |name: &str| {
            model_id_of(&models, &TooltipSource::ModelNamed(name.into())).map(|id| id.0.to_string())
        };
        assert_eq!(named("Opus"), None);
        assert_eq!(named("solo"), Some("solo".into()));
        assert_eq!(named("b/opus"), Some("b/opus".into()));
        assert_eq!(named("other"), None);
    }

    #[test]
    fn amounts_are_short_and_true() {
        assert_eq!(dollars(1.2), "$1.20");
        assert_eq!(dollars(0.375), "$0.375");
        assert_eq!(dollars(15.0), "$15.00");
        assert_eq!(dollars(0.000_01), "<$0.0001");
        assert_eq!(tokens_text(200_000), "200k");
        assert_eq!(tokens_text(1_000_000), "1M");
        assert_eq!(tokens_text(1_572_864), "1.5M");
        assert_eq!(tokens_text(131_072), "131k");
        assert_eq!(latency_text(1234.0), "1.2 s");
    }
}
