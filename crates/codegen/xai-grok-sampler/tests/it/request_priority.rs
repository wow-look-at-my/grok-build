//! What each priority setting puts on the wire, driven through the real client against a mock server.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use xai_grok_sampler::{ApiBackend, SamplerConfig, SamplingClient, set_request_priority};
use xai_grok_sampling_types::{
    ConversationItem, ConversationRequest, RequestLane, RequestPriority,
};

/// Every test sets the process-wide priorities, so the tests take turns.
static PRIORITIES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq)]
struct Asked {
    service_tier: Option<String>,
    speed: Option<String>,
    beta: Option<String>,
}

impl Asked {
    fn tier(name: &str) -> Self {
        Self {
            service_tier: Some(name.to_owned()),
            ..Default::default()
        }
    }
}

type Log = Arc<Mutex<Vec<Asked>>>;

/// A provider that refuses the tiers of `refuses` and answers any other chat request.
async fn provider(refuses: &'static [&'static str]) -> (String, Log) {
    let log = Log::default();
    let seen = log.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let seen = seen.clone();
        async move { answer(refuses, &seen, &uri, &headers, &body) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    xai_spawn::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, log)
}

fn answer(refuses: &[&str], seen: &Log, uri: &Uri, headers: &HeaderMap, body: &[u8]) -> Response {
    let body: Value = serde_json::from_slice(body).unwrap();
    assert!(
        body.get("model").is_some(),
        "the request keeps its own fields"
    );
    let field = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
    let asked = Asked {
        service_tier: field("service_tier"),
        speed: field("speed"),
        beta: headers
            .get("anthropic-beta")
            .map(|v| v.to_str().unwrap().to_owned()),
    };
    let tier = asked.service_tier.clone().or(asked.speed.clone());
    seen.lock().unwrap().push(asked);
    if tier.is_some_and(|tier| refuses.contains(&tier.as_str())) {
        let error = json!({ "error": { "message": "Unsupported service_tier or speed" } });
        return (StatusCode::BAD_REQUEST, axum::Json(error)).into_response();
    }
    if !uri.path().ends_with("/chat/completions") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let chunk = json!({
        "id": "c", "object": "chat.completion.chunk", "created": 0, "model": "m",
        "choices": [{ "index": 0, "delta": { "content": "ok" }, "finish_reason": "stop" }]
    });
    let stream = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    ([("content-type", "text/event-stream")], stream).into_response()
}

fn config(base_url: &str, lane: Option<RequestLane>) -> SamplerConfig {
    SamplerConfig {
        api_key: Some("test-key".into()),
        base_url: base_url.to_owned(),
        model: "m".into(),
        context_window: 128_000,
        request_lane: lane,
        ..Default::default()
    }
}

fn hello() -> ConversationRequest {
    ConversationRequest::from_items(vec![ConversationItem::user("hi")])
}

fn drain(log: &Log) -> Vec<Asked> {
    std::mem::take(&mut *log.lock().unwrap())
}

#[tokio::test]
async fn each_lane_sends_its_own_priority_and_a_change_reaches_a_live_client() {
    let _turn = PRIORITIES.lock().await;
    set_request_priority(RequestLane::Main, RequestPriority::Priority);
    set_request_priority(RequestLane::Background, RequestPriority::Flex);
    let (base_url, log) = provider(&[]).await;
    let main = SamplingClient::new(config(&base_url, Some(RequestLane::Main))).unwrap();
    let background = main.clone().with_request_lane(RequestLane::Background);
    let no_lane = SamplingClient::new(config(&base_url, None)).unwrap();

    for client in [&main, &background, &no_lane] {
        client.conversation_collect(hello()).await.unwrap();
    }
    set_request_priority(RequestLane::Main, RequestPriority::Auto);
    main.conversation_collect(hello()).await.unwrap();

    assert_eq!(
        drain(&log),
        vec![
            Asked::tier("priority"),
            Asked::tier("flex"),
            Asked::default(),
            Asked::default(),
        ]
    );
}

#[tokio::test]
async fn a_refused_priority_is_answered_and_the_transport_record_says_so() {
    let _turn = PRIORITIES.lock().await;
    set_request_priority(RequestLane::Main, RequestPriority::Ultrafast);
    let (base_url, log) = provider(&["ultrafast"]).await;
    let client = SamplingClient::new(config(&base_url, Some(RequestLane::Main))).unwrap();

    let (_, metadata) = client.conversation_stream(hello()).await.unwrap();
    let priority = metadata.unwrap().transport.unwrap().priority.unwrap();
    assert_eq!(priority.asked, RequestPriority::Ultrafast);
    assert_eq!(priority.sent, RequestPriority::Priority);
    client.conversation_collect(hello()).await.unwrap();
    assert_eq!(
        drain(&log),
        vec![
            Asked::tier("ultrafast"),
            Asked::tier("priority"),
            Asked::tier("priority"),
        ],
        "the refused tier is not sent again"
    );
}

#[tokio::test]
async fn messages_asks_for_fast_mode_beside_the_configured_betas() {
    let _turn = PRIORITIES.lock().await;
    set_request_priority(RequestLane::Main, RequestPriority::Priority);
    let (base_url, log) = provider(&["fast"]).await;
    let mut config = config(&base_url, Some(RequestLane::Main));
    config.api_backend = ApiBackend::Messages;
    config
        .extra_headers
        .insert("anthropic-beta".into(), "other-beta".into());
    let client = SamplingClient::new(config).unwrap();

    // The mock has no Messages answer. The requests it got are the subject.
    assert!(client.conversation_stream_messages(hello()).await.is_err());
    assert_eq!(
        drain(&log),
        vec![
            Asked {
                speed: Some("fast".into()),
                beta: Some("other-beta,fast-mode-2026-02-01".into()),
                ..Default::default()
            },
            Asked {
                beta: Some("other-beta".into()),
                ..Default::default()
            },
        ]
    );
}

#[tokio::test]
async fn responses_carries_the_tier() {
    let _turn = PRIORITIES.lock().await;
    set_request_priority(RequestLane::Main, RequestPriority::Standard);
    let (base_url, log) = provider(&[]).await;
    let mut config = config(&base_url, Some(RequestLane::Main));
    config.api_backend = ApiBackend::Responses;
    let client = SamplingClient::new(config).unwrap();

    assert!(client.conversation_stream_responses(hello()).await.is_err());
    assert_eq!(drain(&log), vec![Asked::tier("default")]);
}

#[tokio::test]
async fn a_tier_in_extra_body_wins_over_the_setting() {
    let _turn = PRIORITIES.lock().await;
    set_request_priority(RequestLane::Main, RequestPriority::Priority);
    let (base_url, log) = provider(&[]).await;
    let mut config = config(&base_url, Some(RequestLane::Main));
    config
        .extra_body
        .insert("service_tier".into(), json!("flex"));
    let client = SamplingClient::new(config).unwrap();

    client.conversation_collect(hello()).await.unwrap();
    assert_eq!(drain(&log), vec![Asked::tier("flex")]);
}
