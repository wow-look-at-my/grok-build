//! `conversation_collect` gets the client's recoveries: a dropped stream is
//! sent again, and a rejected tool schema goes out in the fallback form.

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::Sse;
use axum::routing::post;
use futures_util::stream;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use xai_grok_sampler::{ApiBackend, SamplerConfig, SamplingClient};
use xai_grok_sampling_types::{ConversationItem, ConversationRequest, ToolSpec};
use xai_grok_test_support::sse;

fn config(base_url: String, model: &str) -> SamplerConfig {
    SamplerConfig {
        api_key: Some("test-key".into()),
        base_url,
        model: model.into(),
        api_backend: ApiBackend::ChatCompletions,
        context_window: 128_000,
        ..Default::default()
    }
}

fn reply_text(response: &xai_grok_sampling_types::ConversationResponse) -> String {
    response
        .assistant()
        .map(|a| a.content.to_string())
        .unwrap_or_default()
}

/// Reads one HTTP request: the headers and a `content-length` body.
async fn read_request(sock: &mut TcpStream) {
    let mut buf = vec![0u8; 1 << 16];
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

fn chunk(data: &str) -> String {
    format!("{:x}\r\n{data}\r\n", data.len())
}

fn content_event(content: &str, finish: Option<&str>) -> String {
    let event = json!({
        "id": "chatcmpl-test",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "m",
        "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": finish}]
    });
    format!("data: {event}\n\n")
}

#[tokio::test]
async fn a_dropped_side_call_stream_is_sent_again() {
    const DROPS: usize = 2;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&connections);
    xai_spawn::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            read_request(&mut sock).await;
            let n = served.fetch_add(1, Ordering::SeqCst);
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
			            transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            let reply = if n < DROPS {
                // No terminating chunk: "end of file before message length reached".
                format!("{head}{}", chunk(&content_event("part", None)))
            } else {
                format!(
                    "{head}{}{}0\r\n\r\n",
                    chunk(&content_event("whole answer", Some("stop"))),
                    chunk("data: [DONE]\n\n")
                )
            };
            sock.write_all(reply.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        }
    });

    let client =
        SamplingClient::new(config(format!("http://{addr}/v1"), "collect-drop-model")).unwrap();
    let request = ConversationRequest {
        items: vec![ConversationItem::user("hi")],
        ..Default::default()
    };
    let response = client
        .conversation_collect(request)
        .await
        .expect("a dropped stream must be sent again until it completes");

    assert_eq!(reply_text(&response), "whole answer");
    assert_eq!(connections.load(Ordering::SeqCst), DROPS + 1);
}

#[tokio::test]
async fn a_side_call_gets_the_tool_schema_fallback() {
    let bodies = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let seen = Arc::clone(&bodies);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<serde_json::Value>| {
            let seen = Arc::clone(&seen);
            async move {
                let has_one_of = body.0["tools"].to_string().contains("oneOf");
                seen.lock().unwrap().push(body.0);
                if has_one_of {
                    let error = json!({"error": {
                        "type": "invalid_request_error",
                        "message": "tools.0.custom.input_schema: input_schema does not support \
                                    oneOf, allOf, or anyOf at the top level"
                    }});
                    return (StatusCode::BAD_REQUEST, axum::Json(error)).into_response();
                }
                let events = sse::chat_completion_events("ok", "m");
                Sse::new(stream::iter(events.into_iter().map(Ok::<_, Infallible>))).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    xai_spawn::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client =
        SamplingClient::new(config(format!("http://{addr}/v1"), "collect-schema-model")).unwrap();
    let request = || ConversationRequest {
        items: vec![ConversationItem::user("hi")],
        tools: vec![ToolSpec {
            name: "use_tool".into(),
            description: None,
            parameters: json!({"oneOf": [
                {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
                {"type": "object", "properties": {"b": {"type": "string"}}, "required": ["b"]}
            ]}),
        }],
        ..Default::default()
    };

    for _ in 0..2 {
        let response = client
            .conversation_collect(request())
            .await
            .unwrap_or_else(|err| panic!("the fallback form must succeed: {err}"));
        assert_eq!(reply_text(&response), "ok");
    }

    let bodies = bodies.lock().unwrap();
    assert_eq!(
        bodies.len(),
        3,
        "one rejection, its resend, then a call that starts in the fallback form"
    );
    for body in &bodies[1..] {
        let schema = &body["tools"][0]["function"]["parameters"];
        assert_eq!(schema["type"], "object", "{schema}");
        assert!(!schema.to_string().contains("oneOf"), "{schema}");
    }
}
