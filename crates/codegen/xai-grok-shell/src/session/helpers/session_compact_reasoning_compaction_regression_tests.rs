use super::*;
use crate::sampling::{Client, ContentPart, ConversationItem, SamplerConfig, ToolCall, rs};
use axum::Router;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::post;
use futures_util::stream;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn j<'a>(v: &'a serde_json::Value, k: &str) -> &'a serde_json::Value {
    v.get(k).unwrap_or(&serde_json::Value::Null)
}

fn at<T>(xs: &[T], i: usize) -> &T {
    let Some(x) = xs.get(i) else {
        panic!("expected index {i}, len {}", xs.len());
    };
    x
}

/// Minimal ChatCompletions SSE stream: one content token, `stop`, then `[DONE]`.
fn summary_stream() -> Vec<Event> {
    vec![
        Event::default().data(
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion.chunk",
                "created": 1234567890,
                "model": "test-model",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": "<summary>ok</summary>" },
                    "finish_reason": "stop"
                }]
            })
            .to_string(),
        ),
        Event::default().data("[DONE]"),
    ]
}

/// SSE stream: a reasoning delta (no content), then a content delta and `stop`.
fn reasoning_then_summary_stream() -> Vec<Event> {
    vec![
        Event::default().data(
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion.chunk",
                "created": 1234567890,
                "model": "test-model",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "reasoning_content": "let me think about the summary" },
                    "finish_reason": null
                }]
            })
            .to_string(),
        ),
        Event::default().data(
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion.chunk",
                "created": 1234567890,
                "model": "test-model",
                "choices": [{
                    "index": 0,
                    "delta": { "content": "<summary>ok</summary>" },
                    "finish_reason": "stop"
                }]
            })
            .to_string(),
        ),
        Event::default().data("[DONE]"),
    ]
}

#[tokio::test]
async fn chat_completions_compaction_extracts_summary_after_reasoning_delta() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let stream = stream::iter(
                reasoning_then_summary_stream()
                    .into_iter()
                    .map(Ok::<_, std::convert::Infallible>),
            );
            Sse::new(stream).keep_alive(KeepAlive::default())
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("<user_query>\nfix the bug\n</user_query>"),
        ConversationItem::assistant("I fixed it."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let output = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("compaction must succeed"));

    assert_eq!(output.content, "<summary>ok</summary>");

    let _ = shutdown_tx.send(());
}

const USER_IMAGE_SENTINEL: &str = "data:image/png;base64,user-image-sentinel";
const TOOL_IMAGE_SENTINEL: &str = "data:image/png;base64,tool-image-sentinel";
const FINAL_PROMPT_SENTINEL: &str = "FINAL_COMPACTION_PROMPT_SENTINEL";

fn image_compaction_history() -> Vec<ConversationItem> {
    vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user_with_parts(vec![
            ContentPart::Text {
                text: "user text sentinel".into(),
            },
            ContentPart::Image {
                url: USER_IMAGE_SENTINEL.into(),
            },
        ]),
        ConversationItem::assistant_tool_calls(vec![ToolCall {
            id: "call-image-sentinel".into(),
            name: "read_file".into(),
            arguments: r#"{"target_file":"image.png"}"#.into(),
            vendor: Default::default(),
        }]),
        ConversationItem::tool_result_with_images(
            "call-image-sentinel",
            "tool result text sentinel",
            vec![ContentPart::Image {
                url: TOOL_IMAGE_SENTINEL.into(),
            }],
        ),
        ConversationItem::user(FINAL_PROMPT_SENTINEL),
    ]
}

fn assert_preserved_compaction_body(body: &serde_json::Value) {
    let serialized = body.to_string();
    assert!(serialized.contains(USER_IMAGE_SENTINEL));
    assert!(serialized.contains(TOOL_IMAGE_SENTINEL));
    assert!(serialized.contains("user text sentinel"));
    assert!(serialized.contains("tool result text sentinel"));
    assert!(serialized.contains("call-image-sentinel"));
    assert!(serialized.contains(FINAL_PROMPT_SENTINEL));
}

fn test_config(base_url: &str) -> SamplerConfig {
    SamplerConfig {
        api_key: Some("test-api-key".to_string()),
        base_url: base_url.to_string(),
        model: "test-model".to_string(),
        max_completion_tokens: Some(1000),
        temperature: Some(0.7),
        context_window: 256_000,
        ..Default::default()
    }
}

#[tokio::test]
async fn chat_completions_compaction_does_not_panic_on_reasoning_sibling() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let stream = stream::iter(
                summary_stream()
                    .into_iter()
                    .map(Ok::<_, std::convert::Infallible>),
            );
            Sse::new(stream).keep_alive(KeepAlive::default())
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    // Responses-API session resumed onto ChatCompletions: a standalone `Reasoning` sibling.
    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("<user_query>\nfix the bug\n</user_query>"),
        ConversationItem::Reasoning(rs::ReasoningItem {
            id: "r1".to_string(),
            summary: vec![rs::SummaryPart::SummaryText(rs::SummaryTextContent {
                text: "thinking about the bug".to_string(),
            })],
            content: None,
            encrypted_content: None,
            status: None,
        }),
        ConversationItem::assistant("I fixed it."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let result = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let output = result
        .unwrap_or_else(|_| panic!("compaction must succeed for a Reasoning-bearing history"));
    assert_eq!(output.content, "<summary>ok</summary>");

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn chat_completions_below_trigger_preserves_images_and_tools() {
    use std::sync::{Arc, Mutex};

    // Mock ChatCompletions endpoint that captures each request body.
    let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<serde_json::Value>| {
            let cap = cap.clone();
            async move {
                cap.lock().unwrap().push(body.0);
                let stream = stream::iter(
                    summary_stream()
                        .into_iter()
                        .map(Ok::<_, std::convert::Infallible>),
                );
                Sse::new(stream).keep_alive(KeepAlive::default())
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);

    let chat_history = image_compaction_history();
    let tools = vec![ToolSpec {
        name: "read_file".to_string(),
        description: Some("Reads a file".to_string()),
        parameters: json!({"type": "object", "properties": {}}),
    }];
    let client = Client::new(config.clone()).unwrap();
    generate_session_compact(
        chat_history.clone(),
        0,
        tools,
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("compaction with tools must succeed"));

    // Without tools, neither the `tools` nor the `tool_choice` key is sent
    let client = Client::new(config.clone()).unwrap();
    generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("compaction without tools must succeed"));

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies.len(), 2, "mock must have served both requests");

    let with_tools = &at(&bodies, 0);
    assert_eq!(
        j(with_tools, "tool_choice"),
        &json!("auto"),
        "default compaction tool_choice is auto"
    );
    let sent_tools = j(with_tools, "tools")
        .as_array()
        .expect("tools must be attached for prefix-cache alignment");
    assert_eq!(sent_tools.len(), 1);
    assert_eq!(
        j(j(at(sent_tools, 0), "function"), "name"),
        &json!("read_file")
    );
    assert_preserved_compaction_body(with_tools);

    let without_tools = &at(&bodies, 1);
    assert!(
        without_tools.get("tools").is_none(),
        "no tools key when none are passed"
    );
    assert!(
        without_tools.get("tool_choice").is_none(),
        "tool_choice without tools is rejected by OpenAI-compat backends"
    );

    let _ = shutdown_tx.send(());
}

fn responses_summary_stream() -> Vec<Event> {
    vec![
        Event::default().data(
            json!({
                "type": "response.created",
                "sequence_number": 0,
                "response": {
                    "id": "resp_test",
                    "object": "response",
                    "created_at": 1234567890,
                    "model": "test-model",
                    "status": "in_progress",
                    "output": []
                }
            })
            .to_string(),
        ),
        Event::default().data(
            json!({
                "type": "response.output_text.delta",
                "sequence_number": 1,
                "item_id": "msg_test",
                "output_index": 0,
                "content_index": 0,
                "delta": "<summary>ok</summary>"
            })
            .to_string(),
        ),
        Event::default().data(
            json!({
                "type": "response.completed",
                "sequence_number": 2,
                "response": {
                    "id": "resp_test",
                    "object": "response",
                    "created_at": 1234567890,
                    "model": "test-model",
                    "status": "completed",
                    "output": []
                }
            })
            .to_string(),
        ),
    ]
}

fn test_config_responses(base_url: &str) -> SamplerConfig {
    let mut config = test_config(base_url);
    config.api_backend = ApiBackend::Responses;
    config
}

#[tokio::test]
async fn responses_below_trigger_preserves_images_and_tools() {
    use std::sync::{Arc, Mutex};

    let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = Router::new().route(
        "/v1/responses",
        post(move |body: axum::Json<serde_json::Value>| {
            let cap = cap.clone();
            async move {
                cap.lock().unwrap().push(body.0);
                let stream = stream::iter(
                    responses_summary_stream()
                        .into_iter()
                        .map(Ok::<_, std::convert::Infallible>),
                );
                Sse::new(stream).keep_alive(KeepAlive::default())
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config_responses(&base_url);

    let chat_history = image_compaction_history();
    let tools = vec![ToolSpec {
        name: "read_file".to_string(),
        description: Some("Reads a file".to_string()),
        parameters: json!({"type": "object", "properties": {}}),
    }];
    let hosted = vec![HostedTool::WebSearch { options: None }];
    let client = Client::new(config.clone()).unwrap();
    generate_session_compact(
        chat_history.clone(),
        0,
        tools,
        hosted,
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("Responses compaction with tools must succeed"));

    let client = Client::new(config.clone()).unwrap();
    generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(30),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("Responses compaction without tools must succeed"));

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies.len(), 2, "mock must have served both requests");

    let with_tools = &at(&bodies, 0);
    assert_eq!(
        j(with_tools, "tool_choice"),
        &json!("auto"),
        "default Responses compaction tool_choice is auto"
    );
    let sent_tools = j(with_tools, "tools")
        .as_array()
        .expect("tools must be attached for prefix-cache alignment");
    let has_read_file = sent_tools.iter().any(|t| {
        t.get("name") == Some(&json!("read_file"))
            || t.pointer("/name") == Some(&json!("read_file"))
    });
    assert!(
        has_read_file,
        "client function tool must be present: {sent_tools:?}"
    );
    assert!(
        sent_tools
            .iter()
            .any(|t| t.get("type") == Some(&json!("web_search"))),
        "hosted web_search must be present for prefix alignment: {sent_tools:?}"
    );
    assert_preserved_compaction_body(with_tools);

    let without_tools = &at(&bodies, 1);
    assert!(
        without_tools
            .get("tools")
            .map(|t| t.as_array().is_none_or(|a| a.is_empty()))
            .unwrap_or(true),
        "no tools when none are passed"
    );
    assert!(
        without_tools.get("tool_choice").is_none(),
        "tool_choice without tools should be omitted"
    );

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn stalled_compaction_stream_times_out_as_transient() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let stream = stream::pending::<Result<Event, std::convert::Infallible>>();
            Sse::new(stream)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let result = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_millis(150),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    match result {
        Err(CompactFailure::Transient(err)) => {
            let data = err
                .data
                .as_ref()
                .and_then(|d| d.as_str())
                .unwrap_or_default();
            assert!(
                data.contains("idle timeout"),
                "expected an idle-timeout transient failure, got: {data}"
            );
        }
        Err(
            CompactFailure::Deterministic(_)
            | CompactFailure::Overflow(_)
            | CompactFailure::StreamInterrupted(_)
            | CompactFailure::ToolSchemaRejected(_)
            | CompactFailure::Cancelled,
        ) => {
            panic!("a stalled stream must be retryable (Transient), not Deterministic/Cancelled")
        }
        Ok(_) => panic!("a stalled stream must not produce a summary"),
    }

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn completed_then_stalled_stream_errors_no_salvage() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let events = stream::iter(vec![Ok::<_, std::convert::Infallible>(
                Event::default().data(
                    json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion.chunk",
                        "created": 1234567890,
                        "model": "test-model",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": "<summary>ok</summary>" },
                            "finish_reason": "stop"
                        }]
                    })
                    .to_string(),
                ),
            )])
            .chain(stream::pending::<Result<Event, std::convert::Infallible>>());
            Sse::new(events)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let result = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_millis(150),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    match result {
        Err(CompactFailure::Transient(err)) => {
            let data = err
                .data
                .as_ref()
                .and_then(|d| d.as_str())
                .unwrap_or_default();
            assert!(
                data.contains("idle timeout"),
                "expected an idle-timeout transient failure, got: {data}"
            );
        }
        Err(
            CompactFailure::Deterministic(_)
            | CompactFailure::Overflow(_)
            | CompactFailure::StreamInterrupted(_)
            | CompactFailure::ToolSchemaRejected(_)
            | CompactFailure::Cancelled,
        ) => {
            panic!("a stalled stream must be retryable (Transient), not Deterministic")
        }
        Ok(_) => panic!(
            "salvage removed: a completed-but-unterminated stream must error, not return a summary"
        ),
    }

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn substantial_partial_errors_no_salvage() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let body = "x".repeat(2500);
            let events = stream::iter(vec![Ok::<_, std::convert::Infallible>(
                Event::default().data(
                    json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion.chunk",
                        "created": 1234567890,
                        "model": "test-model",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": body }
                        }]
                    })
                    .to_string(),
                ),
            )])
            .chain(stream::pending::<Result<Event, std::convert::Infallible>>());
            Sse::new(events)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let result = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_millis(150),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    match result {
        Err(CompactFailure::Transient(err)) => {
            let data = err
                .data
                .as_ref()
                .and_then(|d| d.as_str())
                .unwrap_or_default();
            assert!(
                data.contains("idle timeout"),
                "expected an idle-timeout transient failure, got: {data}"
            );
        }
        Err(
            CompactFailure::Deterministic(_)
            | CompactFailure::Overflow(_)
            | CompactFailure::StreamInterrupted(_)
            | CompactFailure::ToolSchemaRejected(_)
            | CompactFailure::Cancelled,
        ) => {
            panic!("a stalled stream must be retryable (Transient), not Deterministic")
        }
        Ok(_) => panic!("salvage removed: a substantial partial must error, not be returned"),
    }

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn thin_partial_retries_on_stall() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let events = stream::iter(vec![Ok::<_, std::convert::Infallible>(
                Event::default().data(
                    json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion.chunk",
                        "created": 1234567890,
                        "model": "test-model",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": "partial" }
                        }]
                    })
                    .to_string(),
                ),
            )])
            .chain(stream::pending::<Result<Event, std::convert::Infallible>>());
            Sse::new(events)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let base_url = format!("http://{addr}/v1");
    let config = test_config(&base_url);
    let client = Client::new(config.clone()).unwrap();

    let chat_history = vec![
        ConversationItem::system("You are a helpful assistant."),
        ConversationItem::user("Summarize the conversation so far."),
    ];

    let result = generate_session_compact(
        chat_history,
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_millis(150),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    match result {
        Err(CompactFailure::Transient(_)) => {}
        _ => panic!("a thin stalled body must retry (Transient), not salvage"),
    }

    let _ = shutdown_tx.send(());
}

/// A server that closes the connection inside a chunked SSE body.
#[tokio::test]
async fn body_cut_mid_stream_is_a_stream_interruption() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    xai_spawn::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1 << 20];
        let mut read = Vec::new();
        // Read the request headers and the whole body before the reply.
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            read.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&read);
            let Some(head_end) = text.find("\r\n\r\n") else {
                continue;
            };
            let len = text[..head_end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if read.len() >= head_end + 4 + len {
                break;
            }
        }
        let event = format!(
            "data: {}\n\n",
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion.chunk",
                "created": 1234567890,
                "model": "test-model",
                "choices": [{"index": 0, "delta": {"content": "partial"}, "finish_reason": null}]
            })
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
            event.len()
        );
        sock.write_all(reply.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        // Close with no terminating zero-length chunk.
        drop(sock);
    });

    let config = test_config(&format!("http://{addr}/v1"));
    let client = Client::new(config.clone()).unwrap();
    let result = generate_session_compact(
        vec![
            ConversationItem::system("You are a helpful assistant."),
            ConversationItem::user("Summarize the conversation so far."),
        ],
        0,
        vec![],
        vec![],
        client,
        acp::SessionId::new("test-session"),
        &config,
        std::time::Duration::from_secs(10),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let Err(CompactFailure::StreamInterrupted(err)) = result else {
        panic!(
            "a body cut mid-stream must be a stream interruption, got {:?}",
            result.err()
        );
    };
    let data = err
        .data
        .as_ref()
        .and_then(|d| d.as_str())
        .unwrap_or_default();
    assert!(data.contains("stream dropped after"), "{data}");
    assert!(data.contains("7 chars received"), "{data}");
}

/// A provider that refuses a top-level `oneOf` in a tool schema gets the request
/// once more in the merged object form. A later compaction starts in that form.
#[tokio::test]
async fn tool_schema_combinator_rejection_resends_in_fallback_form() {
    use axum::response::IntoResponse;
    use std::sync::{Arc, Mutex};

    let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<serde_json::Value>| {
            let cap = cap.clone();
            async move {
                let tools = body.0["tools"].to_string();
                cap.lock().unwrap().push(body.0);
                if tools.contains("oneOf") {
                    let error = json!({"error": {
                        "type": "invalid_request_error",
                        "message": "tools.0.custom.input_schema: input_schema does not support \
                                    oneOf, allOf, or anyOf at the top level"
                    }});
                    return (axum::http::StatusCode::BAD_REQUEST, axum::Json(error))
                        .into_response();
                }
                let stream = stream::iter(
                    summary_stream()
                        .into_iter()
                        .map(Ok::<_, std::convert::Infallible>),
                );
                Sse::new(stream).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    xai_spawn::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let mut config = test_config(&format!("http://{addr}/v1"));
    // The rejection memory is process-wide, so this test owns its model name.
    config.model = "schema-fallback-test-model".to_string();
    let tools = vec![ToolSpec {
        name: "use_tool".to_string(),
        description: Some("Runs a tool".to_string()),
        parameters: json!({
            "oneOf": [
                {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
                {"type": "object", "properties": {"b": {"type": "string"}}, "required": ["b"]}
            ]
        }),
    }];
    let cancel = tokio_util::sync::CancellationToken::new();
    let compact = || {
        generate_session_compact(
            vec![
                ConversationItem::system("You are a helpful assistant."),
                ConversationItem::user("Summarize the conversation so far."),
            ],
            0,
            tools.clone(),
            vec![],
            Client::new(config.clone()).unwrap(),
            acp::SessionId::new("test-session"),
            &config,
            std::time::Duration::from_secs(30),
            0,
            crate::util::config::CompactionToolChoice::Auto,
            &cancel,
        )
    };

    let output = compact()
        .await
        .unwrap_or_else(|e| panic!("the fallback form must succeed: {e:?}"));
    assert_eq!(output.content, "<summary>ok</summary>");
    {
        let bodies = captured.lock().unwrap();
        assert_eq!(bodies.len(), 2, "one rejection, one resend");
        assert!(bodies[0]["tools"].to_string().contains("oneOf"));
        let resent = &bodies[1]["tools"][0]["function"]["parameters"];
        assert_eq!(resent["type"], "object", "{resent}");
        assert!(!resent.to_string().contains("oneOf"), "{resent}");
    }

    compact()
        .await
        .unwrap_or_else(|e| panic!("a later compaction must succeed: {e:?}"));
    assert_eq!(
        captured.lock().unwrap().len(),
        3,
        "a later compaction starts in the fallback form"
    );

    let _ = shutdown_tx.send(());
}

/// Reads one HTTP request (headers and a `content-length` body) from `sock`.
async fn read_http_request(sock: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;

    let mut buf = vec![0u8; 1 << 20];
    let mut read = Vec::new();
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        if n == 0 {
            return;
        }
        read.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&read);
        let Some(head_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let len = text[..head_end]
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        if read.len() >= head_end + 4 + len {
            return;
        }
    }
}

fn sse_chunk(content: &str, finish: Option<&str>) -> String {
    let event = format!(
        "data: {}\n\n",
        json!({
            "id": "chatcmpl-test",
            "object": "chat.completion.chunk",
            "created": 1234567890,
            "model": "test-model",
            "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": finish}]
        })
    );
    format!("{:x}\r\n{event}\r\n", event.len())
}

/// The whole summarizer path, shell sampler plus the shared retry loop, rides
/// out more dropped streams than `max_attempts` allows.
#[tokio::test]
async fn compaction_recovers_after_more_dropped_streams_than_max_attempts() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncWriteExt;

    const DROPS: usize = 5;
    const MAX_ATTEMPTS: u32 = 3;
    let summary = format!(
        "Summary:\n1. Primary Request: fix the bug\n{}",
        "x".repeat(xai_grok_compaction::MIN_SUMMARY_SEED_CHARS + 100)
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let served = connections.clone();
    let body = summary.clone();
    xai_spawn::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            read_http_request(&mut sock).await;
            let n = served.fetch_add(1, Ordering::SeqCst);
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            let reply = if n < DROPS {
                // Close with no terminating chunk: the client reads "end of file before message length reached".
                format!("{head}{}", sse_chunk("partial", None))
            } else {
                format!(
                    "{head}{}{}0\r\n\r\n",
                    sse_chunk(&body, Some("stop")),
                    format!("{:x}\r\ndata: [DONE]\n\n\r\n", "data: [DONE]\n\n".len())
                )
            };
            sock.write_all(reply.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        }
    });

    let config = test_config(&format!("http://{addr}/v1"));
    let sampler = crate::session::helpers::full_replace_compaction::ShellCompactionSampler::new(
        false,
        None,
        vec![],
        vec![],
        0,
        Client::new(config.clone()).unwrap(),
        acp::SessionId::new("test-session"),
        config.clone(),
        std::time::Duration::from_secs(10),
        0,
        crate::util::config::CompactionToolChoice::Auto,
        tokio_util::sync::CancellationToken::new(),
    );
    let fr_config = xai_grok_compaction::FullReplaceConfig {
        max_attempts: MAX_ATTEMPTS,
        retry_delay_secs: 0,
        sampling_timeout_secs: 0,
    };
    let turns = vec![
        ConversationItem::user("<user_query>\nfix the bug\n</user_query>"),
        ConversationItem::assistant("I fixed it."),
    ];

    let out =
        xai_grok_compaction::sample_full_replace_summary(&sampler, &turns, None, &fr_config, &())
            .await
            .unwrap_or_else(|e| {
                panic!("dropped streams must be retried until one succeeds: {e:?}")
            });

    assert_eq!(out.summary, summary);
    assert_eq!(out.attempts, DROPS as u32 + 1);
    assert!(
        out.attempts > MAX_ATTEMPTS,
        "the drops outnumber max_attempts"
    );
    assert_eq!(connections.load(Ordering::SeqCst), DROPS + 1);
}
