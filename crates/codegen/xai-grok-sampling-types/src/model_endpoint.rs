//! One upstream endpoint of a model, and the model id that pins a request to it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Between a model id and its endpoint tag. `@` is not free: Vertex and Cloudflare ids hold it.
pub const ENDPOINT_PIN_SEPARATOR: char = '#';

/// The extension method that returns a [`ModelEndpointCatalog`].
pub const MODEL_ENDPOINTS_METHOD: &str = "example.invalid/models/endpoints";

/// One endpoint, as the provider's listing describes it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelEndpoint {
    /// Selects this endpoint, for example `fireworks/ultrafast`.
    pub tag: String,
    /// The upstream's display name, for example `Fireworks`.
    pub upstream: String,
    /// The service tier the listing names, for example `ultrafast`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// USD per tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_usd_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_usd_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_usd_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_usd_per_mtok: Option<f64>,
    /// Median output speed the listing measured. `None` when it reports none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<f64>,
    /// Median latency the listing measured, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
}

impl ModelEndpoint {
    /// The tag after the upstream's slug: `ultrafast` for
    /// `fireworks/ultrafast`, `fp8/priority` for `deepinfra/fp8/priority`.
    pub fn variant(&self) -> Option<&str> {
        self.tag
            .split_once('/')
            .map(|(_, variant)| variant)
            .filter(|variant| !variant.is_empty())
    }
}

/// The endpoints of every listed model, by the catalog key of the plain model.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelEndpointCatalog {
    pub endpoints: BTreeMap<String, Vec<ModelEndpoint>>,
    /// False while the shell still reads listings.
    pub complete: bool,
}

/// The id that sends `model` to the endpoint `tag`.
pub fn pin_model(model: &str, tag: &str) -> String {
    format!("{model}{ENDPOINT_PIN_SEPARATOR}{tag}")
}

/// The model and the endpoint tag of a pinned id. `None` for a plain id.
pub fn split_pinned_model(id: &str) -> Option<(&str, &str)> {
    id.split_once(ENDPOINT_PIN_SEPARATOR)
        .filter(|(model, tag)| !model.is_empty() && !tag.is_empty())
}

/// Move the pin of a request body from its `model` to the `provider` object that
/// OpenRouter reads. There is no fallback: a pinned request never goes to another
/// endpoint. A configured filter that could exclude the pinned endpoint is
/// removed, and other `provider` fields stay. Returns whether `body` changed.
pub fn apply_endpoint_pin(body: &mut Value) -> bool {
    let Some(body) = body.as_object_mut() else {
        return false;
    };
    let Some((model, tag)) = body
        .get("model")
        .and_then(Value::as_str)
        .and_then(split_pinned_model)
        .map(|(model, tag)| (model.to_owned(), tag.to_owned()))
    else {
        return false;
    };
    body.insert("model".to_owned(), Value::String(model));
    let mut provider = match body.remove("provider") {
        Some(Value::Object(provider)) => provider,
        _ => Map::new(),
    };
    for filter in ["ignore", "only", "sort", "quantizations"] {
        provider.remove(filter);
    }
    provider.insert("order".to_owned(), json!([tag]));
    provider.insert("allow_fallbacks".to_owned(), Value::Bool(false));
    body.insert("provider".to_owned(), Value::Object(provider));
    true
}

/// Whether base URLs name one endpoint. The scheme and the host ignore
/// case, and a default port and a trailing slash do not count.
pub fn same_endpoint_url(a: &str, b: &str) -> bool {
    endpoint_url_key(a) == endpoint_url_key(b)
}

/// The comparison form of a base URL. See [`same_endpoint_url`].
pub fn endpoint_url_key(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let scheme = scheme.to_ascii_lowercase();
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (format!("{user}@"), host),
        None => (String::new(), authority),
    };
    let host = host.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => ":443",
        "http" => ":80",
        _ => "",
    };
    let host = host.strip_suffix(default_port).unwrap_or(&host);
    format!("{scheme}://{user}{host}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_goes_to_the_provider_object_and_leaves_the_model() {
        let mut body = json!({
            "model": "openrouter/deepseek/deepseek-v4.1-flash-1017#fireworks/ultrafast",
            "provider": { "zdr": true, "sort": "price", "ignore": ["fireworks"] },
        });
        assert!(apply_endpoint_pin(&mut body));
        assert_eq!(
            body,
            json!({
                "model": "openrouter/deepseek/deepseek-v4.1-flash-1017",
                "provider": {
                    "zdr": true,
                    "order": ["fireworks/ultrafast"],
                    "allow_fallbacks": false,
                },
            })
        );
    }

    #[test]
    fn a_plain_id_is_sent_as_written() {
        for model in ["claude-opus-4-5@20251101", "@cf/meta/llama", "a#", "#b"] {
            let mut body = json!({ "model": model });
            assert!(!apply_endpoint_pin(&mut body), "{model}");
            assert_eq!(body, json!({ "model": model }));
        }
    }

    #[test]
    fn a_pinned_id_splits_back() {
        let id = pin_model("or/a/b", "deepinfra/fp8/priority");
        assert_eq!(
            split_pinned_model(&id),
            Some(("or/a/b", "deepinfra/fp8/priority"))
        );
    }

    #[test]
    fn the_variant_is_the_tag_without_its_upstream() {
        let endpoint = |tag: &str| ModelEndpoint {
            tag: tag.to_owned(),
            ..ModelEndpoint::default()
        };
        assert_eq!(endpoint("fireworks").variant(), None);
        assert_eq!(endpoint("fireworks/ultrafast").variant(), Some("ultrafast"));
        assert_eq!(endpoint("deepinfra/fp8/flex").variant(), Some("fp8/flex"));
    }

    #[test]
    fn one_endpoint_spelled_two_ways_is_one_endpoint() {
        assert!(same_endpoint_url(
            "HTTPS://API.Example.com:443/v1/",
            "https://api.example.com/v1"
        ));
        assert!(same_endpoint_url("http://h:80", "http://h/"));
    }

    #[test]
    fn different_endpoints_stay_apart() {
        for (a, b) in [
            ("https://gw.example/Acme/v1", "https://gw.example/acme/v1"),
            ("https://gw.example/v1", "http://gw.example/v1"),
            ("https://gw.example:8443/v1", "https://gw.example/v1"),
            ("https://gw.example/openai", "https://gw.example/anthropic"),
        ] {
            assert!(!same_endpoint_url(a, b), "{a} and {b}");
        }
    }
}
