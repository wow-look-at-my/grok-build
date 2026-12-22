//! These tests live outside `messages.rs` so the implementation reads top-to-bottom.
//! `#[path = "messages_tests.rs"] mod tests;` in messages.rs wires them in.

use super::*;
use futures_util::stream;
use xai_grok_sampling_types::TokenUsage;

fn nth<T>(xs: &[T], i: usize) -> &T {
    let Some(x) = xs.get(i) else {
        panic!("expected item {i}, got {} items", xs.len());
    };
    x
}
use std::pin::pin;
use xai_grok_sampling_types::build_messages_request;
use xai_grok_sampling_types::messages::{
    ContentBlock, MessageDeltaBody, MessageDeltaUsage, MessagesResponse, MessagesUsage,
    StreamDelta, StreamError,
};

fn rid() -> RequestId {
    RequestId::from("msg-test")
}

fn message_start() -> MessageStreamEvent {
    MessageStreamEvent::MessageStart {
        message: MessagesResponse {
            id: "msg_1".into(),
            r#type: "message".into(),
            role: "assistant".into(),
            content: vec![],
            model: "messages-compatible-model".into(),
            stop_reason: None,
            provider: None,
            usage: MessagesUsage {
                input_tokens: 10,
                output_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                ..Default::default()
            },
        },
    }
}

fn text_block_start(index: u32) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockStart {
        index,
        content_block: ContentBlock::Text {
            text: String::new(),
            cache_control: None,
        },
    }
}

fn text_delta(index: u32, text: &str) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockDelta {
        index,
        delta: StreamDelta::TextDelta { text: text.into() },
    }
}

fn block_stop(index: u32) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockStop { index }
}

/// The event sequence for one thinking block: start, one text delta, one signature delta, stop.
fn thinking_block(
    index: u32,
    text: &str,
    sig: &str,
) -> Vec<Result<MessageStreamEvent, SamplingError>> {
    vec![
        Ok(MessageStreamEvent::ContentBlockStart {
            index,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: String::new(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index,
            delta: StreamDelta::ThinkingDelta {
                thinking: text.into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index,
            delta: StreamDelta::SignatureDelta {
                signature: sig.into(),
            },
        }),
        Ok(block_stop(index)),
    ]
}

fn message_delta_with_stop(stop: messages::StopReason) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(stop),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: 5,
            input_tokens: Some(10),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            ..Default::default()
        },
    }
}

/// A refusal `message_delta` carrying a provider `stop_details.explanation`, mirroring the Anthropic Messages API ToS auto-refusal wire shape.
fn message_delta_refusal_with_explanation(explanation: &str) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::Refusal),
            stop_sequence: None,
            stop_details: Some(messages::StopDetails {
                r#type: Some("refusal".to_string()),
                category: Some("frontier_llm".to_string()),
                explanation: Some(explanation.to_string()),
            }),
        },
        usage: MessageDeltaUsage {
            output_tokens: 0,
            input_tokens: Some(10),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            ..Default::default()
        },
    }
}

async fn collect(s: impl Stream<Item = SamplingEvent>) -> Vec<SamplingEvent> {
    let mut out = Vec::new();
    let mut s = pin!(s);
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
    out
}

/// The tokens the stream emitted on one channel, in order.
fn channel_tokens(evs: &[SamplingEvent], channel: SamplingChannel) -> Vec<&str> {
    evs.iter()
        .filter_map(|e| match e {
            SamplingEvent::ChannelToken {
                channel: c, text, ..
            } if *c == channel => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn empty_stream_yields_started_then_completed() {
    let raw = stream::iter(Vec::<Result<MessageStreamEvent, SamplingError>>::new()).boxed();
    let events = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(
        nth(&events, 0),
        SamplingEvent::StreamStarted { .. }
    ));
    assert!(matches!(nth(&events, 1), SamplingEvent::Completed { .. }));
}

/// The provider events of a stream, in order.
fn providers(events: &[SamplingEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            SamplingEvent::UpstreamProvider { provider, .. } => Some(provider.as_str()),
            _ => None,
        })
        .collect()
}

/// Claude reports fast mode in `usage.speed`, beside a `service_tier` of `standard`.
#[tokio::test]
async fn fast_mode_is_reported_as_the_priority_tier() {
    let MessageStreamEvent::MessageStart { mut message } = message_start() else {
        panic!("message_start builds a MessageStart");
    };
    message.usage = serde_json::from_value(serde_json::json!({
        "input_tokens": 1, "output_tokens": 0, "service_tier": "standard", "speed": "fast"
    }))
    .unwrap();
    let raw = stream::iter(vec![
        Ok(MessageStreamEvent::MessageStart { message }),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "hi")),
        Ok(block_stop(0)),
    ])
    .boxed();
    let events = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    let tiers: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            SamplingEvent::ServiceTier { tier, .. } => Some(tier.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tiers, ["priority"]);
}

/// A gateway that speaks Messages names the upstream on `message_start`.
#[tokio::test]
async fn the_upstream_on_message_start_is_reported_before_the_response_starts() {
    let MessageStreamEvent::MessageStart { mut message } = message_start() else {
        panic!("message_start builds a MessageStart");
    };
    message.provider = Some(serde_json::json!("Amazon Bedrock"));
    let raw = stream::iter(vec![
        Ok(MessageStreamEvent::MessageStart { message }),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "hi")),
        Ok(block_stop(0)),
    ])
    .boxed();
    let events = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert_eq!(providers(&events), ["Amazon Bedrock"]);
    let provider_at = events
        .iter()
        .position(|event| matches!(event, SamplingEvent::UpstreamProvider { .. }));
    let started_at = events
        .iter()
        .position(|event| matches!(event, SamplingEvent::ResponseStarted { .. }));
    assert!(provider_at < started_at, "the provider comes first");
}

/// Anthropic's own API names no provider, so no event is sent.
#[tokio::test]
async fn a_message_start_with_no_provider_reports_none() {
    let raw = stream::iter(vec![Ok(message_start())]).boxed();
    let events = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert!(providers(&events).is_empty());
}

#[tokio::test]
async fn text_block_assembles_into_completed_response() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "Hello, ")),
        Ok(text_delta(0, "world!")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::EndTurn)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let text_tokens = channel_tokens(&evs, SamplingChannel::Text);
    assert_eq!(text_tokens, vec!["Hello, ", "world!"]);

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let a = response.assistant().expect("assistant item present");
            assert_eq!(a.content.as_ref(), "Hello, world!");
            assert_eq!(a.model_id.as_deref(), Some("messages-compatible-model"));
            assert_eq!(response.stop_reason, Some(StopReason::Stop));
            // Provider message id and the verbatim wire stop reason survive onto the response (collapsed `stop_reason` loses the string)
            assert_eq!(response.message_id.as_deref(), Some("msg_1"));
            assert_eq!(response.raw_stop_reason.as_deref(), Some("end_turn"));
            let u = response.usage.as_ref().expect("usage extracted");
            assert_eq!(u.prompt_tokens, 10);
            assert_eq!(u.completion_tokens, 5);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn thinking_block_emits_reasoning_channel_and_preserved_in_response() {
    let thinking_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::Thinking {
            thinking: String::new(),
            signature: String::new(),
        },
    };
    let thinking_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::ThinkingDelta {
            thinking: "let me think...".into(),
        },
    };
    let sig_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::SignatureDelta {
            signature: "abc123".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(thinking_start),
        Ok(thinking_delta),
        Ok(sig_delta),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let reasoning_tokens = channel_tokens(&evs, SamplingChannel::Reasoning);
    assert_eq!(reasoning_tokens, vec!["let me think..."]);

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let r = response
                .reasoning_items()
                .next()
                .expect("reasoning sibling preserved");
            let Some(part) = r.summary.first() else {
                panic!("expected a summary part");
            };
            let rs::SummaryPart::SummaryText(t) = part;
            assert_eq!(t.text, "let me think...");
            assert_eq!(r.encrypted_content.as_deref(), Some("abc123"));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// End-to-end reasoning round-trip on the REAL Messages path. Thinking deltas
/// (with NO encrypted signature — the Anthropic-compatible third-party case,
/// e.g. Kimi) streamed by a provider must survive (a) the stream's synthesis.
/// Into a `ConversationItem::Reasoning` sibling, (b) the shell turn-loop commit
/// order (the sibling rides the `push_tool_result` arm and lands in history as
/// `[Reasoning, Assistant]`), and (c) the real `build_messages_request` wire
/// conversion for the NEXT. Turn, where it must appear as a `Thinking` content
/// block on the following assistant message. This is the regression the goal
/// guards: real thinking text must be resent, not dropped.
#[tokio::test]
async fn reasoning_roundtrip_without_signature_survives_to_next_messages_request() {
    use xai_grok_sampling_types::conversation::ConversationRequest;

    // Turn N: a provider streams real thinking text, no encrypted signature.
    let thinking_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::Thinking {
            thinking: String::new(),
            signature: String::new(),
        },
    };
    let thinking_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::ThinkingDelta {
            thinking: "Let me think step by step about the token counter.".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(thinking_start),
        Ok(thinking_delta),
        Ok(block_stop(0)),
        Ok(text_block_start(1)),
        Ok(text_delta(1, "The answer is 42.")),
        Ok(block_stop(1)),
        Ok(message_delta_with_stop(messages::StopReason::EndTurn)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    // (a) The completed response carries the [Reasoning, Assistant] sibling pair.
    let response = match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => response,
        other => panic!("expected Completed, got {other:?}"),
    };
    let mut items = response.items.clone();
    assert!(
        matches!(
            items.as_slice(),
            [
                ConversationItem::Reasoning(_),
                ConversationItem::Assistant(_)
            ]
        ),
        "expected [Reasoning, Assistant] from stream, got {:?}",
        items
    );

    // (b) Shell turn-loop commit: the Reasoning sibling rides the `push_tool_result` arm and is appended to history verbatim.

    items.push(ConversationItem::user("continue"));

    let req = ConversationRequest::from_items(items);
    let msgs = build_messages_request(&req);

    // (c) The turn-N thinking text must be present on the wire as a `Thinking`
    // block on the follower assistant message.
    let thinking_texts: Vec<String> = msgs
        .messages
        .iter()
        .filter_map(|m| match &m.content {
            xai_grok_sampling_types::messages::MessageContent::Blocks(blocks) => {
                blocks.iter().find_map(|b| match b {
                    ContentBlock::Thinking { thinking, .. } => Some(thinking.clone()),
                    _ => None,
                })
            }
            _ => None,
        })
        .collect();
    assert!(
        thinking_texts.iter().any(|t| t.contains("step by step")),
        "turn-N thinking text must be resent as a Thinking block on turn N+1; \
         wire thinking blocks: {thinking_texts:?}; full messages: {:#?}",
        msgs.messages
    );
}

/// `thinking(sig1) → text → thinking(sig2)` must emit each thinking block's own signature, in order, on its own `ReasoningCompleted`.
/// The event fires at the block's stop, so per-index signatures reach the headless reducer instead of collapsing to one.
#[tokio::test]
async fn multiple_thinking_blocks_emit_per_block_signatures_in_order() {
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    events.extend(thinking_block(0, "first", "sig-1"));
    events.push(Ok(text_block_start(1)));
    events.push(Ok(text_delta(1, "interlude")));
    events.push(Ok(block_stop(1)));
    events.extend(thinking_block(2, "second", "sig-2"));
    events.push(Ok(MessageStreamEvent::MessageStop));

    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let sigs: Vec<&str> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ReasoningCompleted { signature, .. } => Some(signature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sigs,
        vec!["sig-1", "sig-2"],
        "each thinking block emits its own signature in order"
    );
}

/// A base64 signature whose readable header names the block kind.
/// Real Anthropic Messages API signatures carry "thinking" or "narration" there.
fn signature_with_kind(kind: &[u8]) -> String {
    use base64::Engine as _;
    let mut bytes = vec![
        0x08, 0x04, 0x12, 0xf3, 0x06, 0x0a, 0x11, 0x08, 0x11, 0x18, 0x02, 0x38,
    ];
    bytes.extend_from_slice(&[0x01, 0x42, kind.len().try_into().expect("kind fits u8")]);
    bytes.extend_from_slice(kind);
    // A fake ciphertext tail. `signature_marks_narration` decodes only the first 48 chars
    bytes.extend_from_slice(&[0xab; 40]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A narration-signed thinking block re-emits its full text on the Narration channel at its stop.
/// A "thinking"-signed block never reaches the Narration channel.
#[tokio::test]
async fn narration_signed_thinking_block_reemits_on_narration_channel() {
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    events.extend(thinking_block(
        0,
        "internal reasoning",
        &signature_with_kind(b"thinking"),
    ));
    events.extend(thinking_block(
        1,
        "Found the bug; fixing auth.py next.",
        &signature_with_kind(b"narration"),
    ));
    // An empty narration-signed block must emit nothing on the Narration channel
    events.extend(thinking_block(2, "", &signature_with_kind(b"narration")));
    events.push(Ok(text_block_start(3)));
    events.push(Ok(text_delta(3, "final answer")));
    events.push(Ok(block_stop(3)));
    events.push(Ok(MessageStreamEvent::MessageStop));

    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let narration_tokens = channel_tokens(&evs, SamplingChannel::Narration);
    assert_eq!(
        narration_tokens,
        vec!["Found the bug; fixing auth.py next."]
    );

    // Both non-empty blocks still stream on the Reasoning channel
    let reasoning_tokens = channel_tokens(&evs, SamplingChannel::Reasoning);
    assert_eq!(
        reasoning_tokens,
        vec!["internal reasoning", "Found the bug; fixing auth.py next."]
    );

    match evs.last().expect("stream yields events") {
        SamplingEvent::Completed { response, .. } => {
            // Narration stays out of the assistant text. On the wire it is a thinking block
            assert_eq!(response.assistant_text(), "final answer");
            // Every thinking block survives into passback in order; narration must not evict the reasoning block
            let summaries: Vec<String> = response
                .reasoning_items()
                .map(|r| {
                    r.summary
                        .iter()
                        .map(|rs::SummaryPart::SummaryText(t)| t.text.as_str())
                        .collect()
                })
                .collect();
            assert_eq!(
                summaries,
                vec![
                    "internal reasoning",
                    "Found the bug; fixing auth.py next.",
                    ""
                ]
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// The first `SignatureDelta` replaces a start-seeded signature (a gateway sending both must not
/// double it into passback); later deltas append so a split signature survives whole.
#[tokio::test]
async fn start_seeded_signature_is_replaced_then_deltas_append() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(MessageStreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: "seeded".into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index: 0,
            delta: StreamDelta::SignatureDelta {
                signature: "part-a".into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index: 0,
            delta: StreamDelta::SignatureDelta {
                signature: "part-b".into(),
            },
        }),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let sigs: Vec<&str> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ReasoningCompleted { signature, .. } => Some(signature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sigs, vec!["part-apart-b"]);
}

#[test]
fn signature_kind_header_classifies_narration() {
    assert!(!signature_marks_narration(""));
    assert!(!signature_marks_narration("abc123"));
    assert!(!signature_marks_narration("!!!not-base64!!!"));
    assert!(!signature_marks_narration(&signature_with_kind(
        b"thinking"
    )));
    assert!(signature_marks_narration(&signature_with_kind(
        b"narration"
    )));
}

#[tokio::test]
async fn tool_use_block_assembles_into_tool_call() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_xyz".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            // Set: a parser matching only the absent case must fail here.
            cache_control: Some(xai_grok_sampling_types::messages::CacheControl::ephemeral()),
        },
    };
    let arg_delta_1 = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{\"x\":".into(),
        },
    };
    let arg_delta_2 = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "1}".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta_1),
        Ok(arg_delta_2),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::ToolUse)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let deltas: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ToolCallDelta {
                tool_index,
                id,
                name,
                arguments_delta,
                ..
            } => Some((
                *tool_index,
                id.clone(),
                name.clone(),
                arguments_delta.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(deltas.len(), 3);
    assert_eq!(nth(&deltas, 0).0, 0);
    assert_eq!(nth(&deltas, 0).1.as_deref(), Some("call_xyz"));
    assert_eq!(nth(&deltas, 0).2.as_deref(), Some("do_thing"));
    assert_eq!(nth(&deltas, 0).3, None);
    assert_eq!(nth(&deltas, 1).3.as_deref(), Some("{\"x\":"));
    assert_eq!(nth(&deltas, 2).3.as_deref(), Some("1}"));

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let calls = response.tool_calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(nth(calls, 0).id.as_ref(), "call_xyz");
            assert_eq!(nth(calls, 0).name, "do_thing");
            assert_eq!(nth(calls, 0).arguments.as_ref(), "{\"x\":1}");
            assert_eq!(response.stop_reason, Some(StopReason::ToolCalls));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// Regression: a stream whose terminal `message_delta` carries `stop_reason: "refusal"` must complete cleanly.
/// Erroring out would discard the already-streamed response.
#[tokio::test]
async fn refusal_stop_reason_completes_stream() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "I can't help with that.")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::Refusal)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    assert!(
        !evs.iter()
            .any(|e| matches!(e, SamplingEvent::Failed { .. })),
        "refusal stream must not yield Failed: {evs:?}"
    );
    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let a = response.assistant().expect("assistant item present");
            assert_eq!(a.content.as_ref(), "I can't help with that.");
            assert_eq!(response.stop_reason, Some(StopReason::ContentFilter));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// A refusal `stop_details.explanation` on the terminal delta must land on the completed `ConversationResponse.stop_message`.
/// The agent loop shows the provider's reason from there; otherwise the turn ends empty and silent.
#[tokio::test]
async fn refusal_stop_message_flows_to_response() {
    let explanation = "This request was blocked by the provider's content policy.";
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(message_delta_refusal_with_explanation(explanation)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::ContentFilter));
            assert_eq!(
                response.stop_message.as_deref(),
                Some(explanation),
                "provider explanation normalized onto stop_message"
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn pause_turn_and_unknown_stop_reasons_complete_as_stop() {
    for stop in [
        messages::StopReason::PauseTurn,
        messages::StopReason::Unknown("mystery_reason".to_string()),
    ] {
        let label = format!("{stop:?}");
        let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
            Ok(message_start()),
            Ok(text_block_start(0)),
            Ok(text_delta(0, "partial answer")),
            Ok(block_stop(0)),
            Ok(message_delta_with_stop(stop)),
            Ok(MessageStreamEvent::MessageStop),
        ];
        let raw = stream::iter(events).boxed();
        let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
        match evs.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(
                    response.stop_reason,
                    Some(StopReason::Stop),
                    "{label} must end the turn like stop"
                );
            }
            other => panic!("{label}: expected Completed, got {other:?}"),
        }
    }
}

/// A plain `max_tokens` stop with only text completes with `stop_reason=Length` and keeps the partial text.
#[tokio::test]
async fn max_tokens_text_only_completes_with_length_stop() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "cut answ")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.assistant_text(), "cut answ");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// A max_tokens stop carrying a completed tool_use block keeps `stop_reason=Length`.
/// The ToolCalls override must not mask the truncation: the block's arguments may be a silently-truncated prefix.
#[tokio::test]
async fn max_tokens_with_tool_use_keeps_length_stop() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_cut".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let arg_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{\"x\": \"trunc".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.tool_calls().len(), 1, "tool call still carried");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// A tool_use block closed with zero argument deltas collects as an empty-arguments tool call.
/// That is the shape `LengthPolicy::verdict` salvages.
#[tokio::test]
async fn max_tokens_tool_use_without_arg_deltas_collects_empty_arguments() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_no_args".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.tool_calls().len(), 1);
            let Some(call) = response.tool_calls().first() else {
                panic!("expected a tool call");
            };
            assert_eq!(call.arguments.as_ref(), "");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// Pins the model_context_window_exceeded decision: it maps to the Length stop class and COMPLETES with the partial preserved.
/// Fail-vs-salvage belongs to `drive_l2`, not this transform.
#[tokio::test]
async fn model_context_window_exceeded_completes_with_length_stop() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "truncated answ")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(
            messages::StopReason::ModelContextWindowExceeded,
        )),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(
                response.assistant_text(),
                "truncated answ",
                "partial content must be preserved"
            );
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// Pins the override: completed tool_use blocks beat a terminal Refusal, so the agent loop still resolves the calls.
#[tokio::test]
async fn refusal_after_tool_use_blocks_keeps_tool_calls_stop_reason() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_refused".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let arg_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{}".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::Refusal)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.tool_calls().len(), 1);
            assert_eq!(
                response.stop_reason,
                Some(StopReason::ToolCalls),
                "tool_use blocks must win over the refusal stop_reason"
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn server_error_event_yields_failed_500() {
    let err_event = MessageStreamEvent::Error {
        error: StreamError {
            r#type: "overloaded_error".into(),
            message: "rate limit hit".into(),
        },
    };
    let raw = stream::iter(vec![Ok(message_start()), Ok(err_event)]).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::Api);
            assert_eq!(error.status_code, Some(500));
            assert!(error.message.contains("overloaded_error"));
            // Messages error events have no code slot; a code appearing here would make typed events eligible for a destructive image strip
            assert_eq!(error.error_code, None);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn mid_stream_transport_error_yields_failed() {
    let raw = stream::iter(vec![
        Ok(message_start()),
        Err(SamplingError::EventStreamError("conn reset".into())),
    ])
    .boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert!(
        evs.iter()
            .any(|e| matches!(e, SamplingEvent::Failed { .. }))
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SamplingEvent::Completed { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_when_stream_stalls() {
    let raw = stream::iter(vec![Ok(message_start())])
        .chain(stream::pending())
        .boxed();
    let evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(100),
    ))
    .await;

    match evs.last().unwrap() {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::IdleTimeout);
        }
        other => panic!("expected Failed(IdleTimeout), got {other:?}"),
    }
}

#[tokio::test]
async fn model_metadata_yielded_after_stream_started() {
    let raw = stream::iter(vec![Ok(MessageStreamEvent::MessageStop)]).boxed();
    let metadata = ResponseModelMetadata {
        context_window: Some(200_000),
        ..Default::default()
    };
    let evs = collect(stream_messages(
        raw,
        Some(metadata),
        rid(),
        Duration::from_secs(60),
    ))
    .await;

    assert!(matches!(nth(&evs, 0), SamplingEvent::StreamStarted { .. }));
    assert!(matches!(nth(&evs, 1), SamplingEvent::ModelMetadata { .. }));
}

#[test]
fn meaningful_content_classifier_treats_ping_as_keepalive() {
    assert!(!messages_event_has_meaningful_content(
        &MessageStreamEvent::Ping
    ));
    assert!(messages_event_has_meaningful_content(
        &MessageStreamEvent::MessageStop
    ));
}

// ── Token usage: Anthropic Messages API cache-bucket accounting ────────────

fn message_start_with_cache(
    input: u32,
    cache_read: u32,
    cache_creation: u32,
) -> MessageStreamEvent {
    MessageStreamEvent::MessageStart {
        message: MessagesResponse {
            id: "msg_cache".into(),
            r#type: "message".into(),
            role: "assistant".into(),
            content: vec![],
            model: "messages-compatible-model".into(),
            stop_reason: None,
            provider: None,
            usage: MessagesUsage {
                input_tokens: input,
                output_tokens: 0,
                cache_creation_input_tokens: cache_creation,
                cache_read_input_tokens: cache_read,
                ..Default::default()
            },
        },
    }
}

fn message_delta_with_cache(
    output: u32,
    input: Option<u32>,
    cache_read: Option<u32>,
    cache_creation: Option<u32>,
) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::EndTurn),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: output,
            input_tokens: input,
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: cache_creation,
            ..Default::default()
        },
    }
}

/// Drive a minimal stream with the supplied usage events and pluck the `TokenUsage` out of the terminal `Completed` event.
async fn usage_from_stream(events: Vec<MessageStreamEvent>) -> TokenUsage {
    let raw = stream::iter(
        events
            .into_iter()
            .map(Ok::<_, SamplingError>)
            .collect::<Vec<_>>(),
    )
    .boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().expect("at least one event") {
        SamplingEvent::Completed { response, .. } => response
            .usage
            .clone()
            .expect("usage should be emitted when prompt or output tokens > 0"),
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn prompt_tokens_sums_all_three_anthropic_buckets() {
    // cached_prompt_tokens counts cache_read only (writes aren't a hit)
    let usage = usage_from_stream(vec![
        message_start_with_cache(100, 5000, 200),
        text_block_start(0),
        text_delta(0, "ok"),
        block_stop(0),
        message_delta_with_cache(7, None, None, None),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 100 + 5000 + 200);
    assert_eq!(usage.cached_prompt_tokens, 5000);
    assert_eq!(usage.cache_creation_prompt_tokens, 200);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage.total_tokens, 100 + 5000 + 200 + 7);
}

#[tokio::test]
async fn message_delta_cache_fields_override_message_start() {
    // Providers can report zero cache at message_start and emit the real values on the final delta; honor the delta when present
    let usage = usage_from_stream(vec![
        message_start_with_cache(10, 0, 0),
        message_delta_with_cache(4, Some(10), Some(900), Some(50)),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 10 + 900 + 50);
    assert_eq!(usage.cached_prompt_tokens, 900);
    assert_eq!(usage.cache_creation_prompt_tokens, 50);
    assert_eq!(usage.completion_tokens, 4);
}

#[tokio::test]
async fn pure_cache_hit_with_zero_uncached_still_emits_usage() {
    // 100% cache hit: Anthropic Messages API reports input_tokens=0 with cache_read>0.
    // Usage must still be emitted so callers see the cached cost
    let usage = usage_from_stream(vec![
        message_start_with_cache(0, 2500, 0),
        message_delta_with_cache(1, None, None, None),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 2500);
    assert_eq!(usage.cached_prompt_tokens, 2500);
    assert_eq!(usage.total_tokens, 2501);
}

/// A terminal `message_delta` that also settles the price of the call, the
/// way a gateway speaking this protocol reports it.
fn message_delta_with_cost(ticks: Option<i64>, cost: Option<f64>) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::EndTurn),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: 5,
            input_tokens: Some(10),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            cost_in_usd_ticks: ticks,
            cost: cost.map(xai_grok_sampling_types::UsageCost::from),
            ..Default::default()
        },
    }
}

async fn priced_response(events: Vec<MessageStreamEvent>) -> Option<i64> {
    let raw = stream::iter(events.into_iter().map(Ok::<_, SamplingError>)).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().expect("stream yields a terminal event") {
        SamplingEvent::Completed { response, .. } => response.cost_usd_ticks,
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// The whole point. A gateway that prices the call gets that price onto the
/// response, instead of the shell falling back to an estimate. Off the
/// model's configured pricing. model's configured pricing.
#[tokio::test]
async fn a_gateway_reported_price_reaches_the_completed_response() {
    for (ticks, cost, expected, what) in [
        (Some(4_160_000), None, Some(4_160_000), "integer ticks"),
        (None, Some(0.0000416), Some(416_000), "USD float"),
        (
            Some(4_160_000),
            Some(9.9),
            Some(4_160_000),
            "ticks win when a gateway sends both",
        ),
        (None, None, None, "Anthropic itself prices nothing"),
        (Some(0), None, None, "a zero is unbilled, not free"),
        (None, Some(0.0), None, "and so is a zero float"),
    ] {
        let events = vec![
            message_start(),
            text_block_start(0),
            text_delta(0, "hi"),
            block_stop(0),
            message_delta_with_cost(ticks, cost),
            MessageStreamEvent::MessageStop,
        ];
        assert_eq!(priced_response(events).await, expected, "{what}");
    }
}

/// `message_start` can carry the price too. A later event that omits it is
/// silent about the price, not a correction to zero. Losing it here would bill
/// the turn at an estimate while the real number was already on the wire.
#[tokio::test]
async fn a_price_from_message_start_survives_a_silent_delta() {
    let mut start = message_start();
    if let MessageStreamEvent::MessageStart { message } = &mut start {
        message.usage.cost_in_usd_ticks = Some(2_500_000);
    }

    let events = vec![
        start,
        text_block_start(0),
        text_delta(0, "hi"),
        block_stop(0),
        message_delta_with_stop(messages::StopReason::EndTurn),
        MessageStreamEvent::MessageStop,
    ];
    assert_eq!(priced_response(events).await, Some(2_500_000));
}

/// The terminal delta is where the final number lands, so it overwrites the
/// running one rather than losing to it.
#[tokio::test]
async fn the_terminal_delta_settles_the_price() {
    let mut start = message_start();
    if let MessageStreamEvent::MessageStart { message } = &mut start {
        message.usage.cost_in_usd_ticks = Some(2_500_000);
    }

    let events = vec![
        start,
        text_block_start(0),
        text_delta(0, "hi"),
        block_stop(0),
        message_delta_with_cost(Some(7_000_000), None),
        MessageStreamEvent::MessageStop,
    ];
    assert_eq!(priced_response(events).await, Some(7_000_000));
}

// ---- Content-block orderings: any sequence of thinking, text and tool_use blocks is valid ----

#[derive(Clone, Copy)]
enum Blk {
    Think(&'static str, &'static str),
    Text(&'static str),
    Tool(&'static str, &'static str),
}

fn block_events(index: u32, blk: Blk) -> Vec<Result<MessageStreamEvent, SamplingError>> {
    match blk {
        Blk::Think(text, sig) => vec![
            Ok(MessageStreamEvent::ContentBlockStart {
                index,
                content_block: ContentBlock::Thinking {
                    thinking: String::new(),
                    signature: String::new(),
                },
            }),
            Ok(MessageStreamEvent::ContentBlockDelta {
                index,
                delta: StreamDelta::ThinkingDelta {
                    thinking: text.into(),
                },
            }),
            Ok(MessageStreamEvent::ContentBlockDelta {
                index,
                delta: StreamDelta::SignatureDelta {
                    signature: sig.into(),
                },
            }),
            Ok(block_stop(index)),
        ],
        Blk::Text(text) => vec![
            Ok(text_block_start(index)),
            Ok(text_delta(index, text)),
            Ok(block_stop(index)),
        ],
        Blk::Tool(id, args) => vec![
            Ok(MessageStreamEvent::ContentBlockStart {
                index,
                content_block: ContentBlock::ToolUse {
                    id: id.into(),
                    name: "do_thing".into(),
                    input: serde_json::json!({}),
                    cache_control: None,
                },
            }),
            Ok(MessageStreamEvent::ContentBlockDelta {
                index,
                delta: StreamDelta::InputJsonDelta {
                    partial_json: args.into(),
                },
            }),
            Ok(block_stop(index)),
        ],
    }
}

async fn run_blocks(blocks: &[Blk]) -> Vec<SamplingEvent> {
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    for (i, blk) in blocks.iter().enumerate() {
        events.extend(block_events(i as u32, *blk));
    }
    events.push(Ok(message_delta_with_stop(messages::StopReason::ToolUse)));
    events.push(Ok(MessageStreamEvent::MessageStop));
    collect(stream_messages(
        stream::iter(events).boxed(),
        None,
        rid(),
        Duration::from_secs(60),
    ))
    .await
}

/// The live channel, in the order the screen sees it: `T` thinking, `M` text, `C` tool call.
fn live_order(evs: &[SamplingEvent]) -> String {
    evs.iter()
        .filter_map(|e| match e {
            SamplingEvent::ChannelToken {
                channel: SamplingChannel::Reasoning,
                text,
                ..
            } => Some(format!("T:{text}")),
            SamplingEvent::ChannelToken {
                channel: SamplingChannel::Text,
                text,
                ..
            } => Some(format!("M:{text}")),
            SamplingEvent::ToolCallDelta {
                id: Some(id),
                name: Some(_),
                ..
            } => Some(format!("C:{id}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn completed(evs: &[SamplingEvent]) -> &ConversationResponse {
    match evs.last() {
        Some(SamplingEvent::Completed { response, .. }) => response,
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn every_block_ordering_streams_in_wire_order_and_loses_nothing() {
    use Blk::*;
    let orderings: Vec<(&str, Vec<Blk>, &str, &str, usize, usize)> = vec![
        // (name, blocks, live order, assistant text, tool calls, reasoning items)
        (
            "text then tool",
            vec![Text("hi"), Tool("c1", "{}")],
            "M:hi C:c1",
            "hi",
            1,
            0,
        ),
        (
            "tool then text",
            vec![Tool("c1", "{}"), Text("after")],
            "C:c1 M:after",
            "after",
            1,
            0,
        ),
        (
            "text around a tool",
            vec![Text("before"), Tool("c1", "{}"), Text("after")],
            "M:before C:c1 M:after",
            "before\nafter",
            1,
            0,
        ),
        (
            "thinking text tool",
            vec![Think("t", "s"), Text("hi"), Tool("c1", "{}")],
            "T:t M:hi C:c1",
            "hi",
            1,
            1,
        ),
        (
            "tool then thinking then text",
            vec![Tool("c1", "{}"), Think("t", "s"), Text("hi")],
            "C:c1 T:t M:hi",
            "hi",
            1,
            1,
        ),
        (
            "interleaved thinking and tools",
            vec![
                Think("t1", "s1"),
                Tool("c1", "{}"),
                Think("t2", "s2"),
                Tool("c2", "{}"),
            ],
            "T:t1 C:c1 T:t2 C:c2",
            "",
            2,
            2,
        ),
        (
            "two texts then two tools",
            vec![Text("a"), Text("b"), Tool("c1", "{}"), Tool("c2", "{}")],
            "M:a M:b C:c1 C:c2",
            "a\nb",
            2,
            0,
        ),
        (
            "text between parallel tools",
            vec![Tool("c1", "{}"), Text("mid"), Tool("c2", "{}")],
            "C:c1 M:mid C:c2",
            "mid",
            2,
            0,
        ),
    ];
    for (name, blocks, live, text, calls, reasoning) in orderings {
        let evs = run_blocks(&blocks).await;
        assert_eq!(live_order(&evs), live, "{name}: live order");
        let resp = completed(&evs);
        assert_eq!(resp.assistant_text(), text, "{name}: assistant text");
        assert_eq!(resp.tool_calls().len(), calls, "{name}: tool calls");
        let reasoning_items = resp
            .items
            .iter()
            .filter(|i| matches!(i, ConversationItem::Reasoning(_)))
            .count();
        assert_eq!(reasoning_items, reasoning, "{name}: reasoning items");
        assert!(
            matches!(resp.items.last(), Some(ConversationItem::Assistant(_))),
            "{name}: the trailing item is the assistant"
        );
        let streamed_text_chunks = evs
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    SamplingEvent::ChannelToken {
                        channel: SamplingChannel::Text,
                        ..
                    }
                )
            })
            .count() as u64;
        assert_eq!(
            resp.message_chunks_emitted, streamed_text_chunks,
            "{name}: the chunk count matches what was streamed, so no fallback re-emits it"
        );
    }
}

#[tokio::test]
async fn a_text_block_that_opens_with_text_streams_it() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(MessageStreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Text {
                text: "opening ".into(),
                cache_control: None,
            },
        }),
        Ok(text_delta(0, "rest")),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let evs = collect(stream_messages(
        stream::iter(events).boxed(),
        None,
        rid(),
        Duration::from_secs(60),
    ))
    .await;
    assert_eq!(live_order(&evs), "M:opening  M:rest");
    assert_eq!(completed(&evs).assistant_text(), "opening rest");
    assert_eq!(completed(&evs).message_chunks_emitted, 2);
}

#[tokio::test]
async fn every_thinking_block_reaches_the_response_in_order() {
    use Blk::*;
    let evs = run_blocks(&[
        Think("one", "s1"),
        Tool("c1", "{}"),
        Think("two", "s2"),
        Tool("c2", "{}"),
    ])
    .await;
    let sigs: Vec<String> = completed(&evs)
        .items
        .iter()
        .filter_map(|i| match i {
            ConversationItem::Reasoning(r) => r.encrypted_content.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(sigs, vec!["s1", "s2"]);
}

#[tokio::test]
async fn an_unknown_delta_kind_does_not_fail_the_stream() {
    let delta: MessageStreamEvent = serde_json::from_str(
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"citations_delta","citation":{"type":"char_location"}}}"#,
    )
    .expect("an unknown delta kind must parse");
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "cited")),
        Ok(delta),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let evs = collect(stream_messages(
        stream::iter(events).boxed(),
        None,
        rid(),
        Duration::from_secs(60),
    ))
    .await;
    assert_eq!(completed(&evs).assistant_text(), "cited");
}

#[tokio::test]
async fn an_unmodelled_block_kind_between_text_blocks_does_not_fail_or_reorder() {
    let wire = |json: &str| -> Result<MessageStreamEvent, SamplingError> {
        Ok(serde_json::from_str(json).expect("the spec shape must parse"))
    };
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    events.extend(block_events(0, Blk::Text("before")));
    events.push(wire(
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srv_1","name":"web_search","input":{}}}"#,
    ));
    events.push(wire(
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"weather\"}"}}"#,
    ));
    events.push(Ok(block_stop(1)));
    events.push(wire(
        r#"{"type":"content_block_start","index":2,"content_block":{"type":"web_search_tool_result","tool_use_id":"srv_1","content":[]}}"#,
    ));
    events.push(Ok(block_stop(2)));
    events.extend(block_events(3, Blk::Text("after")));
    events.extend(block_events(4, Blk::Tool("c1", "{}")));
    events.push(Ok(message_delta_with_stop(messages::StopReason::ToolUse)));
    events.push(Ok(MessageStreamEvent::MessageStop));

    let evs = collect(stream_messages(
        stream::iter(events).boxed(),
        None,
        rid(),
        Duration::from_secs(60),
    ))
    .await;

    assert_eq!(live_order(&evs), "M:before M:after C:c1");
    let resp = completed(&evs);
    assert_eq!(resp.assistant_text(), "before\nafter");
    assert_eq!(resp.tool_calls().len(), 1);
}
