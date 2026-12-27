//! The real client must move to a level the model takes.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{Value, json};

use xai_grok_sampler::{ApiBackend, SamplerConfig, SamplingClient};
use xai_grok_sampling_types::{ConversationItem, ConversationRequest, ReasoningEffort};

type Efforts = Arc<Mutex<Vec<String>>>;

/// The error text of llama.cpp's Jinja engine, with more template source than the reason.
fn refusal(effort: &str) -> String {
    let source = "{%- if message.role == 'user' %}\n".repeat(20);
    format!(
        "\n------------\nWhile executing CallExpression at line 9, column 20 in source:\n{source}\nError: Jinja Exception: Unexpected reasoning effort: {effort}"
    )
}

async fn server() -> (String, Efforts) {
    let efforts = Efforts::default();
    let seen = efforts.clone();
    let app = Router::new().fallback(move |body: Bytes| {
        let seen = seen.clone();
        async move {
            let body: Value = serde_json::from_slice(&body).unwrap();
            let effort = body
                .pointer("/output_config/effort")
                .or_else(|| body.get("reasoning_effort"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            seen.lock().unwrap().push(effort.clone());
            if effort != "high" {
                let error = json!({
                    "type": "error",
                    "error": { "type": "api_error", "message": refusal(&effort) },
                });
                return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(error)).into_response();
            }
            let chunk = json!({
                "id": "c", "object": "chat.completion.chunk", "created": 0, "model": "m",
                "choices": [{ "index": 0, "delta": { "content": "ok" }, "finish_reason": "stop" }]
            });
            let stream = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            ([("content-type", "text/event-stream")], stream).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    xai_spawn::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, efforts)
}

fn client(base_url: &str, api_backend: ApiBackend) -> SamplingClient {
    SamplingClient::new(SamplerConfig {
        api_key: Some("test-key".into()),
        base_url: base_url.to_owned(),
        model: "m".into(),
        context_window: 128_000,
        api_backend,
        ..Default::default()
    })
    .unwrap()
}

fn request() -> ConversationRequest {
    ConversationRequest {
        items: vec![ConversationItem::user("hi")],
        reasoning_effort: Some(ReasoningEffort::Xhigh),
        ..Default::default()
    }
}

fn drain(efforts: &Efforts) -> Vec<String> {
    std::mem::take(&mut *efforts.lock().unwrap())
}

#[tokio::test]
async fn chat_completions_moves_to_the_level_the_template_takes() {
    let (base_url, efforts) = server().await;
    let client = client(&base_url, ApiBackend::ChatCompletions);
    client.conversation_collect(request()).await.unwrap();
    assert_eq!(drain(&efforts), ["xhigh", "high"]);
    client.conversation_collect(request()).await.unwrap();
    assert_eq!(
        drain(&efforts),
        ["high"],
        "the refused level is not sent again"
    );
}

#[tokio::test]
async fn messages_moves_to_the_level_the_template_takes() {
    let (base_url, efforts) = server().await;
    let client = client(&base_url, ApiBackend::Messages);
    assert!(client.conversation_stream_messages(request()).await.is_ok());
    assert_eq!(drain(&efforts), ["xhigh", "high"]);
}
