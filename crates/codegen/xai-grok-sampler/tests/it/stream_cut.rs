//! A caller refuses a tool call from the head of its arguments.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::response::sse::{Event, Sse};
use axum::routing::post;
use futures_util::stream::{self, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use xai_grok_sampler::{
    ApiBackend, CutToolCall, RequestId, RetryPolicy, SamplerActor, SamplerConfig, SamplingEvent,
};
use xai_grok_sampling_types::{
    ConversationItem, ConversationRequest, ConversationResponse, StopReason, SyntheticReason,
    UserItem,
};

const CUT_ARGUMENTS: &str = r#"{"file_path":"a.rs"}"#;
/// The head of the arguments the server sends before the file content.
const ARGUMENTS_HEAD: &str = r#"{"file_path":"a.rs","content":"fn"#;

/// What one cut run saw.
struct CutRun {
    response: ConversationResponse,
    /// Content fragments the server sent in all.
    sent: u32,
    /// Fragments it sent after the response completed and the wire settled.
    sent_after_settle: u32,
}

/// Serve `head`, then one `more` fragment every few milliseconds with no end.
/// Cut the response when the first tool-call arguments arrive.
async fn cut_run(
    backend: ApiBackend,
    route: &'static str,
    head: Vec<Event>,
    more: fn() -> Event,
) -> CutRun {
    let sent = Arc::new(AtomicU32::new(0));
    let sent_in_handler = Arc::clone(&sent);
    let app = Router::new().route(
        route,
        post(move || {
            let sent = Arc::clone(&sent_in_handler);
            let head = head.clone();
            async move {
                let endless = stream::unfold(sent, move |sent| async move {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    sent.fetch_add(1, Ordering::SeqCst);
                    Some((more(), sent))
                });
                Sse::new(
                    stream::iter(head)
                        .chain(endless)
                        .map(Ok::<_, std::convert::Infallible>),
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    xai_spawn::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let config = SamplerConfig {
        api_key: Some("test-key".into()),
        base_url: format!("http://{addr}/v1"),
        model: "test-model".into(),
        max_completion_tokens: Some(1024),
        context_window: 128_000,
        max_retries: Some(0),
        idle_timeout_secs: Some(30),
        api_backend: backend,
        ..Default::default()
    };
    let handle = SamplerActor::spawn(config, RetryPolicy::default(), event_tx);
    let request_id = RequestId::from("req-cut");
    let request = ConversationRequest {
        items: vec![ConversationItem::User(UserItem {
            content: vec![xai_grok_sampling_types::ContentPart::Text {
                text: Arc::<str>::from("write a.rs"),
            }],
            synthetic_reason: SyntheticReason::Human,
            ..Default::default()
        })],
        ..Default::default()
    };
    handle.submit(request_id.clone(), request);

    let mut call_id = None;
    let response = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match event_rx.recv().await.expect("the event rail stays open") {
                SamplingEvent::ToolCallDelta {
                    id,
                    arguments_delta,
                    ..
                } => {
                    call_id = call_id.or(id);
                    if arguments_delta.is_some_and(|delta| delta.contains("a.rs")) {
                        handle.cut_at_tool_call(
                            request_id.clone(),
                            CutToolCall {
                                id: call_id.clone().expect("the call opened with an id"),
                                name: "write".to_owned(),
                                arguments: CUT_ARGUMENTS.to_owned(),
                            },
                        );
                    }
                }
                SamplingEvent::Completed { response, .. } => return *response,
                SamplingEvent::Failed { error, .. } => panic!("the cut must complete: {error:?}"),
                _ => {}
            }
        }
    })
    .await
    .expect("a cut response completes although the server never ends its stream");

    tokio::time::sleep(Duration::from_millis(300)).await;
    let settled = sent.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = sent.load(Ordering::SeqCst);
    CutRun {
        response,
        sent,
        sent_after_settle: sent - settled,
    }
}

fn assert_cut(run: &CutRun, call_id: &str) {
    let assistant = run.response.assistant().expect("an assistant item");
    let calls: Vec<(&str, &str, &str)> = assistant
        .tool_calls
        .iter()
        .map(|call| {
            (
                call.id.as_ref(),
                call.name.as_str(),
                call.arguments.as_ref(),
            )
        })
        .collect();
    assert_eq!(calls, vec![(call_id, "write", CUT_ARGUMENTS)]);
    assert_eq!(run.response.stop_reason, Some(StopReason::ToolCalls));
    assert_eq!(
        run.sent_after_settle, 0,
        "the provider stream must be closed: {} fragments in all",
        run.sent
    );
}

fn data(value: serde_json::Value) -> Event {
    Event::default().data(value.to_string())
}

fn named(name: &str, value: serde_json::Value) -> Event {
    Event::default().event(name).data(value.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_messages_response_ends_at_the_cut_call_and_keeps_what_came_before() {
    let head = vec![
        named(
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": "test-model",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 0}
            }}),
        ),
        named(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        ),
        named(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "plan"}}),
        ),
        named(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "signature_delta", "signature": "c2ln"}}),
        ),
        named(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        named(
            "content_block_start",
            json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "text", "text": ""}}),
        ),
        named(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "text_delta", "text": "Writing the file."}}),
        ),
        named(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 1}),
        ),
        named(
            "content_block_start",
            json!({"type": "content_block_start", "index": 2,
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "write", "input": {}}}),
        ),
        named(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2,
                "delta": {"type": "input_json_delta", "partial_json": ARGUMENTS_HEAD}}),
        ),
    ];
    let run = cut_run(ApiBackend::Messages, "/v1/messages", head, || {
        named(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2,
                "delta": {"type": "input_json_delta", "partial_json": " main() {}\\n"}}),
        )
    })
    .await;

    assert_cut(&run, "toolu_1");
    assert_eq!(
        run.response.assistant().unwrap().content.as_ref(),
        "Writing the file."
    );
    let signatures: Vec<Option<&str>> = run
        .response
        .items
        .iter()
        .filter_map(|item| match item {
            ConversationItem::Reasoning(reasoning) => Some(reasoning.encrypted_content.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(
        signatures,
        vec![Some("c2ln")],
        "the thinking block and its signature must survive the cut"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_completions_response_ends_at_the_cut_call() {
    let chunk = |delta: serde_json::Value| {
        data(json!({
            "id": "chatcmpl-test", "object": "chat.completion.chunk", "created": 0,
            "model": "test-model",
            "choices": [{"index": 0, "delta": delta, "finish_reason": null}]
        }))
    };
    let head = vec![
        chunk(json!({"role": "assistant", "content": "Writing the file."})),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
            "function": {"name": "write", "arguments": ARGUMENTS_HEAD}}]}),
        ),
    ];
    let run = cut_run(
        ApiBackend::ChatCompletions,
        "/v1/chat/completions",
        head,
        || {
            data(json!({
                "id": "chatcmpl-test", "object": "chat.completion.chunk", "created": 0,
                "model": "test-model",
                "choices": [{"index": 0, "finish_reason": null, "delta": {"tool_calls": [
                    {"index": 0, "function": {"arguments": " main() {}\\n"}}
                ]}}]
            }))
        },
    )
    .await;

    assert_cut(&run, "call_1");
    assert_eq!(
        run.response.assistant().unwrap().content.as_ref(),
        "Writing the file."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_responses_response_ends_at_the_cut_call_and_keeps_finished_items() {
    let head = vec![
        data(
            json!({"type": "response.created", "sequence_number": 0, "response": {
                "id": "resp_test", "object": "response", "created_at": 1234567890,
                "model": "test-model", "status": "in_progress", "output": []
            }}),
        ),
        data(
            json!({"type": "response.output_item.done", "sequence_number": 1, "output_index": 0,
            "item": {"type": "reasoning", "id": "rs_1", "status": "completed",
                "summary": [{"type": "summary_text", "text": "plan"}],
                "encrypted_content": "c2ln"}}),
        ),
        data(
            json!({"type": "response.output_item.added", "sequence_number": 2, "output_index": 1,
            "item": {"type": "function_call", "call_id": "call_1", "name": "write", "arguments": ""}}),
        ),
        data(
            json!({"type": "response.function_call_arguments.delta", "sequence_number": 3,
            "item_id": "call_1", "output_index": 1, "delta": ARGUMENTS_HEAD}),
        ),
    ];
    let run = cut_run(ApiBackend::Responses, "/v1/responses", head, || {
        data(
            json!({"type": "response.function_call_arguments.delta", "sequence_number": 4,
            "item_id": "call_1", "output_index": 1, "delta": " main() {}\\n"}),
        )
    })
    .await;

    assert_cut(&run, "call_1");
    let encrypted: Vec<Option<&str>> = run
        .response
        .items
        .iter()
        .filter_map(|item| match item {
            ConversationItem::Reasoning(reasoning) => Some(reasoning.encrypted_content.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(
        encrypted,
        vec![Some("c2ln")],
        "a reasoning item the wire finished must survive the cut"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_for_an_unknown_request_does_nothing() {
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let handle = SamplerActor::spawn(
        SamplerConfig {
            base_url: "http://127.0.0.1:0/v1".into(),
            model: "test-model".into(),
            context_window: 8192,
            ..Default::default()
        },
        RetryPolicy::default(),
        event_tx,
    );
    handle.cut_at_tool_call(
        RequestId::from("nonexistent"),
        CutToolCall {
            id: "call_1".to_owned(),
            name: "write".to_owned(),
            arguments: CUT_ARGUMENTS.to_owned(),
        },
    );
    assert_eq!(handle.active_count().await, 0);
}
