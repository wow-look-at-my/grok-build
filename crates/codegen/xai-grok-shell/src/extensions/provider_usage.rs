//! `example.invalid/provider/usage`: the active model provider's account-usage quota.

use agent_client_protocol as acp;
use serde::{Deserialize, Serialize};

use super::{ExtResult, parse_params, to_raw_response};
use crate::agent::{MvpAgent, config::ModelInfo};

pub const PROVIDER_USAGE_METHOD: &str = "example.invalid/provider/usage";
const SYNTHETIC_PROVIDER: &str = "synthetic";
const SYNTHETIC_HOST: &str = "api.synthetic.new";
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderUsageRequest {
    session_id: String,
}

/// Provider account usage in the shape the pager renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageResponse {
    pub provider: String,
    pub limit: f64,
    pub used: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Deserialize)]
struct SyntheticQuotas {
    subscription: Option<SyntheticSubscription>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyntheticSubscription {
    limit: f64,
    requests: f64,
    #[serde(default)]
    renews_at: Option<String>,
}

/// Whether a model routes through Synthetic, by provider id or by endpoint.
pub(crate) fn is_synthetic_model(info: &ModelInfo) -> bool {
    info.model_provider
        .as_deref()
        .is_some_and(|provider| provider.eq_ignore_ascii_case(SYNTHETIC_PROVIDER))
        || xai_grok_sampling_types::endpoint_host(&info.base_url)
            .is_some_and(|host| host.eq_ignore_ascii_case(SYNTHETIC_HOST))
}

/// Synthetic's quota route lives at the API origin, whatever path the model endpoint uses.
fn synthetic_quotas_url(base_url: &str) -> Result<String, String> {
    let mut url = url::Url::parse(base_url)
        .map_err(|error| format!("invalid Synthetic base URL: {error}"))?;
    url.set_path("/v2/quotas");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn parse_synthetic_quotas(body: &str) -> Result<ProviderUsageResponse, String> {
    let quotas: SyntheticQuotas = serde_json::from_str(body)
        .map_err(|error| format!("failed to parse Synthetic quotas: {error}"))?;
    let subscription = quotas
        .subscription
        .ok_or_else(|| "Synthetic returned no subscription quota".to_owned())?;
    if subscription.limit <= 0.0 {
        return Err("Synthetic returned a zero request limit".to_owned());
    }
    Ok(ProviderUsageResponse {
        provider: SYNTHETIC_PROVIDER.to_owned(),
        limit: subscription.limit,
        used: subscription.requests,
        resets_at: subscription.renews_at,
    })
}

fn error_detail(status: u16, body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .or_else(|| value.get("message"))
                .and_then(|detail| detail.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| format!("HTTP {status}"))
}

#[tracing::instrument(skip_all, fields(method = %args.method))]
pub async fn handle(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    match args.method.as_ref() {
        PROVIDER_USAGE_METHOD => handle_provider_usage(agent, args).await,
        _ => Err(acp::Error::method_not_found()),
    }
}

async fn handle_provider_usage(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    let request: ProviderUsageRequest = parse_params(args)?;
    let session_id = acp::SessionId::new(request.session_id);
    let model_state = agent.model_state(Some(&session_id));
    let entry = agent
        .resolve_model_id(&model_state.current_model_id)
        .map_err(|_| {
            acp::Error::invalid_params().data(format!(
                "provider usage: unknown model {}",
                model_state.current_model_id.0
            ))
        })?;
    if !is_synthetic_model(entry.info()) {
        return Err(acp::Error::invalid_params()
            .data("provider usage is only available for Synthetic models"));
    }

    let sampling = agent.prepare_sampling_config_for_model(&entry, None);
    let api_key = sampling
        .api_key
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| {
            acp::Error::auth_required().data("Synthetic usage requires a Synthetic API key")
        })?;
    let url = synthetic_quotas_url(&sampling.base_url)
        .map_err(|error| acp::Error::internal_error().data(error))?;
    crate::remote::client::allow_endpoint(&url)
        .map_err(|error| acp::Error::internal_error().data(error.to_string()))?;

    let response = crate::http::shared_client()
        .get(
            &url,
            xai_grok_net::Auth::ApiKey {
                key: api_key,
                scheme: xai_grok_net::KeyScheme::Bearer,
            },
        )
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%url, error = %error, "provider usage: request failed");
            acp::Error::internal_error().data(format!("Failed to fetch Synthetic usage: {error}"))
        })?;

    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        tracing::warn!(%url, status, "provider usage: upstream error");
        let detail = error_detail(status, &body);
        return Err(
            acp::Error::internal_error().data(format!("Synthetic usage request failed: {detail}"))
        );
    }

    let usage =
        parse_synthetic_quotas(&body).map_err(|error| acp::Error::internal_error().data(error))?;
    to_raw_response(&usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_info(provider: Option<&str>, base_url: &str) -> ModelInfo {
        ModelInfo {
            model_provider: provider.map(str::to_owned),
            base_url: base_url.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn recognizes_synthetic_by_provider_id_or_endpoint() {
        assert!(is_synthetic_model(&model_info(
            Some("synthetic"),
            "https://gateway.example/openai/v1"
        )));
        assert!(is_synthetic_model(&model_info(
            Some("custom"),
            "https://api.synthetic.new/openai/v1"
        )));
        assert!(!is_synthetic_model(&model_info(
            Some("openrouter"),
            "https://openrouter.ai/api/v1"
        )));
    }

    #[test]
    fn quota_url_replaces_the_model_path_with_the_api_route() {
        assert_eq!(
            synthetic_quotas_url("https://api.synthetic.new/openai/v1?tenant=1").unwrap(),
            "https://api.synthetic.new/v2/quotas"
        );
        assert_eq!(
            synthetic_quotas_url("http://127.0.0.1:9000/openai/v1").unwrap(),
            "http://127.0.0.1:9000/v2/quotas"
        );
    }

    #[test]
    fn parses_the_documented_quota_response() {
        let usage = parse_synthetic_quotas(
            r#"{"subscription":{"limit":135,"requests":27.5,"renewsAt":"2025-09-21T14:36:14.288Z"}}"#,
        )
        .unwrap();
        assert_eq!(
            usage,
            ProviderUsageResponse {
                provider: "synthetic".to_owned(),
                limit: 135.0,
                used: 27.5,
                resets_at: Some("2025-09-21T14:36:14.288Z".to_owned()),
            }
        );
    }

    #[test]
    fn rejects_a_response_without_a_subscription() {
        assert!(parse_synthetic_quotas("{}").is_err());
        assert!(parse_synthetic_quotas(r#"{"subscription":{"limit":0,"requests":0}}"#).is_err());
    }

    #[test]
    fn upstream_error_detail_prefers_the_server_message() {
        assert_eq!(
            error_detail(401, r#"{"error":"invalid token"}"#),
            "invalid token"
        );
        assert_eq!(error_detail(500, "not json"), "HTTP 500");
    }
}
