//! Layer-2 stream transform for the Chat Completions API.
//!
//! Consumes a raw `ChatCompletionChunk` stream and produces [`SamplingEvent`]s.
//! Pure: no I/O, no shell coupling.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::{BoxStream, Stream};

use xai_grok_sampling_types::{
    AssistantItem, ChatCompletionChunk, ConversationItem, ConversationResponse,
    ResponseModelMetadata, SamplingError, StopReason, ToolCall, tool_call_vendor_fields,
};

use crate::events::{SamplingChannel, SamplingErrorInfo, SamplingEvent};
use crate::metrics::InferenceLatencyStats;
use crate::types::RequestId;

/// The output stream emits exactly one terminal event per request.
/// Callers must not consume past the terminal event (the implementation `return`s after yielding it).
pub fn stream_chat_completions<'a>(
    raw_stream: BoxStream<'a, Result<ChatCompletionChunk, SamplingError>>,
    model_metadata: Option<ResponseModelMetadata>,
    request_id: RequestId,
    idle_timeout: Duration,
) -> impl Stream<Item = SamplingEvent> + Send + 'a {
    async_stream::stream! {
        let decode_region = crate::span_timing::Region::from_span(tracing::info_span!(
            "sampling.stream_decode",
            ttft_ms = tracing::field::Empty,
            ttlb_ms = tracing::field::Empty,
            output_tokens = tracing::field::Empty,
            chunk_count = tracing::field::Empty,
        ));
        let stream_start = Instant::now();
        let mut chunk_timestamps: Vec<Instant> = Vec::new();

        // Emit StreamStarted before reading any chunks so subscribers can record TTFB / TTLB baselines
        yield SamplingEvent::StreamStarted {
            request_id: request_id.clone(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        };

        if let Some(metadata) = model_metadata {
            yield SamplingEvent::ModelMetadata {
                request_id: request_id.clone(),
                metadata,
            };
        }

        // Per-response accumulators
        let mut first_chunk_seen = false;
        let mut provider_reported = false;
        let mut served_tier: Option<String> = None;
        let mut first_choice_seen = false;
        let mut first_token_emitted = false;
        let mut model: String = String::new();
        let mut model_fingerprint: Option<String> = None;
        let mut call_usage = super::usage::CallUsage::default();
        let mut finish_reason: Option<StopReason> = None;

        let mut content_acc = String::new();
        let mut reasoning_acc = String::new();
        let mut details_acc = xai_grok_sampling_types::reasoning_details::DetailsAccumulator::default();
        // Tool call deltas keyed by positional index.
        let mut tool_call_acc: BTreeMap<
            u32,
            (String, String, String, BTreeMap<String, serde_json::Value>),
        > = BTreeMap::new();

        // Index counter spanning text and reasoning chunks (matches the shell's chunk_index used for notification correlation)
        let mut chunk_index: u64 = 0;
        // Separate counter for AgentMessageChunk (text-only) emissions
        // Mirrored onto ConversationResponse.message_chunks_emitted so downstream can detect lost streaming events
        let mut message_chunk_count: u64 = 0;

        // The outer `tokio::time::timeout(idle_timeout, stream.next())` already catches a transport that stops yielding chunks
        // This second timer catches the model emitting keepalive or empty-delta SSE events: they satisfy the outer timer but make no real progress
        // Some inference engines do exactly that
        let mut last_content_chunk_at = Instant::now();

        let mut stream = raw_stream;
        loop {
            let next = match tokio::time::timeout(idle_timeout, stream.next()).await {
                Ok(Some(next)) => next,
                Ok(None) => break, // stream ended normally
                Err(_elapsed) => {
                    let err = SamplingError::IdleTimeout {
                        elapsed_secs: idle_timeout.as_secs(),
                    };
                    yield SamplingEvent::Failed {
                        request_id: request_id.clone(),
                        error: SamplingErrorInfo::from(&err),
                    };
                    return;
                }
            };
            let chunk = match next {
                Ok(chunk) => chunk,
                Err(err) => {
                    yield SamplingEvent::Failed {
                        request_id: request_id.clone(),
                        error: SamplingErrorInfo::from(&err),
                    };
                    return;
                }
            };

            if !first_chunk_seen {
                model = chunk.model.clone();
                model_fingerprint = chunk
                    .system_fingerprint
                    .clone()
                    .filter(|s| !s.is_empty());
                first_chunk_seen = true;
            }

            // A gateway can name its upstream on a later chunk than the first.
            if !provider_reported && let Some(provider) = chunk.upstream_provider() {
                provider_reported = true;
                yield SamplingEvent::UpstreamProvider {
                    request_id: request_id.clone(),
                    provider: provider.to_owned(),
                };
            }

            let tier = xai_grok_sampling_types::served_tier(chunk.service_tier.as_ref(), None);
            if let Some(tier) = tier.filter(|tier| served_tier.as_ref() != Some(tier)) {
                served_tier = Some(tier.clone());
                yield SamplingEvent::ServiceTier {
                    request_id: request_id.clone(),
                    tier,
                };
            }

            if let Some(u) = chunk.usage.as_ref() {
                call_usage.observe_chat_completions(u);
            }

            // Track whether this chunk carried meaningful content.
            // Set inside the choices loop and checked at the end.
            let mut chunk_has_content = false;

            for choice in chunk.choices.into_iter() {
                first_choice_seen = true;
                if let Some(fr) = choice.finish_reason {
                    finish_reason = Some(fr.into());
                    chunk_has_content = true;
                }

                let delta = choice.delta;
                details_acc.push(&delta.reasoning_details);

                if let Some(text) = delta.content
                    && !text.is_empty()
                {
                    if !first_token_emitted {
                        first_token_emitted = true;
                        yield SamplingEvent::FirstToken {
                            request_id: request_id.clone(),
                        };
                    }
                    chunk_has_content = true;
                    chunk_timestamps.push(Instant::now());
                    chunk_index += 1;
                    message_chunk_count += 1;
                    content_acc.push_str(&text);
                    yield SamplingEvent::ChannelToken {
                        request_id: request_id.clone(),
                        channel: SamplingChannel::Text,
                        text,
                        chunk_index,
                    };
                }

                if let Some(thought) = delta.reasoning_content
                    && !thought.is_empty()
                {
                    if !first_token_emitted {
                        first_token_emitted = true;
                        yield SamplingEvent::FirstToken {
                            request_id: request_id.clone(),
                        };
                    }
                    chunk_has_content = true;
                    chunk_index += 1;
                    reasoning_acc.push_str(&thought);
                    yield SamplingEvent::ChannelToken {
                        request_id: request_id.clone(),
                        channel: SamplingChannel::Reasoning,
                        text: thought,
                        chunk_index,
                    };
                }

                for tc_delta in delta.tool_calls.into_iter() {
                    chunk_has_content = true;

                    let entry = tool_call_acc
                        .entry(tc_delta.index)
                        .or_insert_with(|| {
                            (String::new(), String::new(), String::new(), BTreeMap::new())
                        });

                    // Gemini's thought signature rides the chunk that opens the call.
                    entry.3.extend(tool_call_vendor_fields(&tc_delta.vendor));

                    let mut id_for_event: Option<String> = None;
                    let mut name_for_event: Option<String> = None;
                    let mut args_for_event: Option<String> = None;

                    if let Some(id) = tc_delta.id {
                        entry.0 = id.clone();
                        id_for_event = Some(id);
                    }
                    if let Some(func) = tc_delta.function {
                        if let Some(name) = func.name {
                            entry.1 = name.clone();
                            name_for_event = Some(name);
                        }
                        if let Some(args) = func.arguments {
                            entry.2.push_str(&args);
                            args_for_event = Some(args);
                        }
                    }

                    yield SamplingEvent::ToolCallDelta {
                        request_id: request_id.clone(),
                        tool_index: tc_delta.index,
                        id: id_for_event,
                        name: name_for_event,
                        arguments_delta: args_for_event,
                    };
                }
            }

            if chunk_has_content {
                last_content_chunk_at = Instant::now();
            } else if last_content_chunk_at.elapsed() > idle_timeout {
                let err = SamplingError::IdleTimeout {
                    elapsed_secs: idle_timeout.as_secs(),
                };
                yield SamplingEvent::Failed {
                    request_id: request_id.clone(),
                    error: SamplingErrorInfo::from(&err),
                };
                return;
            }
        }

        // ── Build the final response ─────────────────────────────────
        let tool_calls: Vec<ToolCall> = tool_call_acc
            .into_values()
            .map(|(id, name, arguments, vendor)| ToolCall {
                id: std::sync::Arc::<str>::from(id),
                name,
                arguments: std::sync::Arc::<str>::from(arguments),
                vendor,
            })
            .collect();

        // Tool calls override the stop reason, even an explicit `length`.
        // NOTE: the Messages backend has the opposite precedence: Length wins there
        // Load-bearing; don't "fix" here
        if !tool_calls.is_empty() {
            if finish_reason == Some(StopReason::Length) {
                tracing::warn!(
                    request_id = %request_id,
                    "tool calls mask a length-truncated response; arguments may be truncated"
                );
            }
            finish_reason = Some(StopReason::ToolCalls);
        }

        // Build the trailing Assistant and any reasoning sibling
        let mut items: Vec<ConversationItem> = Vec::new();
        if first_choice_seen {
            // The entries go back with the turn on every later request.
            let details = details_acc.finish();
            if !reasoning_acc.is_empty() || details.is_some() {
                let mut reasoning =
                    xai_grok_sampling_types::synthesized_reasoning_item(reasoning_acc);
                if xai_grok_sampling_types::reasoning_item_text(&reasoning).is_empty() {
                    reasoning.summary.clear();
                }
                reasoning.encrypted_content = details;
                items.push(ConversationItem::Reasoning(reasoning));
            }
            items.push(ConversationItem::Assistant(AssistantItem {
                content: std::sync::Arc::<str>::from(content_acc),
                tool_calls,
                model_id: Some(model),
                model_fingerprint,
                // Chat Completions does not echo the applied reasoning effort.
                reasoning_effort: None,
            }));
        } else {
            items.push(ConversationItem::assistant(""));
        }

        let stream_end = Instant::now();
        let metrics =
            InferenceLatencyStats::from_timestamps(stream_start, &chunk_timestamps, stream_end);

        decode_region
            .span()
            .record("ttlb_ms", metrics.time_to_last_byte_ms as i64);
        decode_region
            .span()
            .record("chunk_count", metrics.chunk_count as i64);
        if let Some(ttft) = metrics.time_to_first_token_ms {
            decode_region.span().record("ttft_ms", ttft as i64);
        }
        let super::usage::CallUsage {
            usage,
            cost_usd_ticks,
        } = call_usage;
        if let Some(u) = usage.as_ref() {
            decode_region
                .span()
                .record("output_tokens", u.completion_tokens as i64);
        }
        drop(decode_region);

        let response = ConversationResponse {
            items,
            stop_reason: finish_reason,
            usage,
            cost_usd_ticks,
            message_chunks_emitted: message_chunk_count,
            doom_loop_signals: Vec::new(),
            stop_message: None,
            message_id: None,
            raw_stop_reason: None,
            stop_sequence: None,
        };

        yield SamplingEvent::Completed {
            request_id: request_id.clone(),
            response: Box::new(response),
            metrics,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    fn nth<T>(xs: &[T], i: usize) -> &T {
        let Some(x) = xs.get(i) else {
            panic!("expected item {i}, got {} items", xs.len());
        };
        x
    }
    use std::pin::pin;
    use xai_grok_sampling_types::{
        ChatChunkChoice, ChatChunkDelta, FinishReason, Role, ToolCallDelta as ChunkToolCallDelta,
        ToolCallFunctionDelta, Usage, rs,
    };

    fn rid() -> RequestId {
        RequestId::from("test-req")
    }

    fn make_chunk(deltas: Vec<ChatChunkDelta>) -> ChatCompletionChunk {
        ChatCompletionChunk {
            id: "chunk-1".into(),
            object: "chat.completion.chunk".into(),
            created: 0,
            model: "test-model".into(),
            choices: deltas
                .into_iter()
                .enumerate()
                .map(|(i, delta)| ChatChunkChoice {
                    index: i as u32,
                    delta,
                    finish_reason: None,
                })
                .collect(),
            usage: None,
            system_fingerprint: None,
            service_tier: None,
            provider: None,
            extra_fields: None,
        }
    }

    fn text_chunk(text: &str) -> ChatCompletionChunk {
        make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: Some(Role::Assistant),
            content: Some(text.to_string()),
            reasoning_content: None,
            tool_calls: vec![],
            tool_call_id: None,
        }])
    }

    fn final_chunk(reason: FinishReason) -> ChatCompletionChunk {
        let mut chunk = make_chunk(vec![ChatChunkDelta::default()]);
        let Some(choice) = chunk.choices.first_mut() else {
            panic!("expected a choice");
        };
        choice.finish_reason = Some(reason);
        chunk
    }

    async fn collect(s: impl Stream<Item = SamplingEvent>) -> Vec<SamplingEvent> {
        let mut out = Vec::new();
        let mut s = pin!(s);
        while let Some(ev) = s.next().await {
            out.push(ev);
        }
        out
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

    /// A chunk as it comes off the wire, so the test reads what a gateway sends.
    fn wire_chunk(json: serde_json::Value) -> Result<ChatCompletionChunk, SamplingError> {
        Ok(serde_json::from_value(json).expect("the chunk parses"))
    }

    /// A provider names the tier on every chunk. The stream reports it one time.
    #[tokio::test]
    async fn the_served_tier_is_reported_one_time() {
        let chunk = |text: &str| {
            wire_chunk(serde_json::json!({
                "id": "gen-1", "object": "chat.completion.chunk", "created": 1,
                "model": "m", "service_tier": "default",
                "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
            }))
        };
        let raw = stream::iter(vec![chunk("a"), chunk("b")]).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        let tiers: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                SamplingEvent::ServiceTier { tier, .. } => Some(tier.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tiers, ["standard"]);
    }

    /// OpenRouter names the upstream on every chunk. The stream reports it one time.
    #[tokio::test]
    async fn the_upstream_openrouter_names_is_reported_one_time() {
        let chunk = |text: &str| {
            wire_chunk(serde_json::json!({
                "id": "gen-1", "object": "chat.completion.chunk", "created": 1,
                "model": "deepseek/deepseek-chat", "provider": "DeepInfra",
                "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
            }))
        };
        let raw = stream::iter(vec![chunk("Hello, "), chunk("world!")]).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        assert_eq!(providers(&events), ["DeepInfra"]);
    }

    /// Bifrost sits before OpenRouter and reports itself as `openrouter`. With
    /// its raw passthrough on, the real upstream is inside `raw_response`.
    #[tokio::test]
    async fn the_upstream_inside_a_bifrost_raw_response_wins_over_bifrost_s_own() {
        let raw = stream::iter(vec![wire_chunk(serde_json::json!({
            "id": "c1", "object": "chat.completion.chunk", "created": 1,
            "model": "openrouter/deepseek/deepseek-chat",
            "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}],
            "extra_fields": {
                "provider": "openrouter",
                "latency": 12,
                "raw_response": {"id": "gen-1", "provider": "Fireworks"}
            }
        }))])
        .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        assert_eq!(providers(&events), ["Fireworks"]);
    }

    /// A gateway that names nothing produces no event, and a `provider` of another shape does not break the chunk.
    #[tokio::test]
    async fn a_chunk_with_no_usable_provider_reports_none() {
        let raw = stream::iter(vec![
            Ok(text_chunk("plain")),
            wire_chunk(serde_json::json!({
                "id": "c2", "object": "chat.completion.chunk", "created": 1, "model": "m",
                "provider": {"order": ["a"]},
                "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": null}]
            })),
        ])
        .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        assert!(providers(&events).is_empty());
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SamplingEvent::Completed { .. })),
            "the stream still completes"
        );
    }

    #[tokio::test]
    async fn empty_stream_yields_started_then_completed() {
        let raw = stream::iter(Vec::<Result<ChatCompletionChunk, SamplingError>>::new()).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        assert_eq!(events.len(), 2);
        assert!(matches!(
            nth(&events, 0),
            SamplingEvent::StreamStarted { .. }
        ));
        match &nth(&events, 1) {
            SamplingEvent::Completed { response, .. } => {
                assert!(response.is_empty());
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn text_only_stream_emits_first_token_then_channel_tokens_then_completed() {
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("Hello, ")),
            Ok(text_chunk("world!")),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        // Expected sequence: StreamStarted, FirstToken, two ChannelToken(Text), Completed
        assert!(matches!(
            nth(&events, 0),
            SamplingEvent::StreamStarted { .. }
        ));
        assert!(matches!(nth(&events, 1), SamplingEvent::FirstToken { .. }));

        let text_tokens: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                SamplingEvent::ChannelToken {
                    channel: SamplingChannel::Text,
                    text,
                    ..
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text_tokens, vec!["Hello, ", "world!"]);

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                let a = response.assistant().expect("assistant item present");
                assert_eq!(a.content.as_ref(), "Hello, world!");
                assert_eq!(response.stop_reason, Some(StopReason::Stop));
                assert_eq!(response.message_chunks_emitted, 2);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reasoning_chunk_emits_reasoning_channel_and_first_token_once() {
        let mut reasoning_chunk = make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: Some(Role::Assistant),
            content: None,
            reasoning_content: Some("thinking...".into()),
            tool_calls: vec![],
            tool_call_id: None,
        }]);
        let Some(choice) = reasoning_chunk.choices.first_mut() else {
            panic!("expected a choice");
        };
        choice.finish_reason = None;

        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(reasoning_chunk),
            Ok(text_chunk("done")),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        let first_token_count = events
            .iter()
            .filter(|e| matches!(e, SamplingEvent::FirstToken { .. }))
            .count();
        assert_eq!(first_token_count, 1);

        let mut saw_reasoning = false;
        let mut saw_text = false;
        for e in &events {
            if let SamplingEvent::ChannelToken { channel, text, .. } = e {
                match channel {
                    SamplingChannel::Reasoning => {
                        assert_eq!(text, "thinking...");
                        saw_reasoning = true;
                    }
                    SamplingChannel::Text => {
                        assert_eq!(text, "done");
                        saw_text = true;
                    }
                    SamplingChannel::Narration => {
                        panic!("chat completions never emits narration tokens")
                    }
                }
            }
        }
        assert!(saw_reasoning && saw_text);

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                let r = response
                    .reasoning_items()
                    .next()
                    .expect("reasoning sibling preserved");
                let Some(part) = r.summary.first() else {
                    panic!("expected a summary part");
                };
                let rs::SummaryPart::SummaryText(t) = part;
                assert_eq!(t.text, "thinking...");
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// End-to-end Chat Completions reasoning round-trip on the real path.
    /// Thinking deltas streamed by a provider during turn N must survive (a)
    /// `stream_chat_completions`' synthesis. Into a `[Reasoning, Assistant]`
    /// sibling pair, (b) the shell turn-loop commit (the sibling rides
    /// `push_tool_result`, the assistant rides `push_assistant_response`), and
    /// (c) the real `conversation_to_chat_messages` wire conversion for turn
    /// N+1, where it MUST appear as `reasoning_content` on the following
    /// assistant message.
    #[tokio::test]
    async fn reasoning_roundtrip_reaches_next_request_reasoning_content() {
        use xai_grok_sampling_types::conversation::ConversationRequest;
        use xai_grok_sampling_types::conversation_to_chat_messages;

        let mut thinking_chunk = make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: Some(Role::Assistant),
            content: None,
            reasoning_content: Some("deep chain of thought".into()),
            tool_calls: vec![],
            tool_call_id: None,
        }]);
        thinking_chunk.choices[0].finish_reason = None;

        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(thinking_chunk),
            Ok(text_chunk("the final answer")),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        // (a) stream synthesizes [Reasoning, Assistant].
        let response = match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => response,
            other => panic!("expected Completed, got {other:?}"),
        };
        assert!(
            matches!(
                response.items.as_slice(),
                [
                    ConversationItem::Reasoning(_),
                    ConversationItem::Assistant(_)
                ]
            ),
            "expected [Reasoning, Assistant], got {:?}",
            response.items
        );

        // (b) shell turn-loop commit order — Reasoning rides the push_tool_result arm, Assistant rides push_assistant_response.
        let mut items = response.items.clone();

        items.push(ConversationItem::user("continue"));

        let req = ConversationRequest::from_items(items);
        let msgs = conversation_to_chat_messages(req.items.clone());

        let assistant = msgs
            .iter()
            .find(|m| m.role == Role::Assistant)
            .expect("assistant message present");
        assert_eq!(
            assistant.reasoning_content.as_deref(),
            Some("deep chain of thought"),
            "turn-N thinking text must be resent as reasoning_content on turn N+1"
        );
    }

    /// Regression: synthetic.new's OpenAI-compatible endpoint streams thinking as
    /// `delta.reasoning` (NOT `reasoning_content`). `ChatChunkDelta` must
    /// deserialize that wire name (via the `reasoning` alias) into the field
    /// `stream_chat_completions` already accumulates, so a naive backend switch
    /// does NOT silently drop all reasoning. Drives the real `stream_chat_completions`
    /// with a raw JSON chunk carrying `delta.reasoning`, then folds the captured
    /// reasoning through the real `conversation_to_chat_messages` to `reasoning_content`.
    #[tokio::test]
    async fn reasoning_field_alias_captures_and_roundtrips() {
        use xai_grok_sampling_types::conversation::ConversationRequest;
        use xai_grok_sampling_types::conversation_to_chat_messages;

        // The exact wire shape synthetic.new emits: `delta.reasoning` with no
        // `reasoning_content` key. Deserializing raw JSON exercises the serde
        // alias (the fix), not a Rust-struct construction.
        let raw_chunk: ChatCompletionChunk = serde_json::from_str(
            r#"{
                "id":"chunk-1",
                "object":"chat.completion.chunk",
                "created":0,
                "model":"test-model",
                "choices":[{
                    "index":0,
                    "delta":{
                        "role":"assistant",
                        "reasoning":"Synthetic reasoning arrives as delta.reasoning"
                    },
                    "finish_reason":null
                }]
            }"#,
        )
        .expect("delta.reasoning must deserialize into ChatCompletionChunk");

        // Feed the deserialized chunk (thinking delta) followed by text + stop.
        let mut text_chunk_with_content = text_chunk("the answer");
        text_chunk_with_content.choices[0].finish_reason = None;
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(raw_chunk),
            Ok(text_chunk_with_content),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        // (a) The `delta.reasoning` text must be synthesized into a Reasoning sibling.
        let response = match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => response,
            other => panic!("expected Completed, got {other:?}"),
        };
        let reasoning_text: Vec<String> = response
            .items
            .iter()
            .filter_map(|i| match i {
                ConversationItem::Reasoning(r) => {
                    Some(xai_grok_sampling_types::reasoning_item_text(r))
                }
                _ => None,
            })
            .collect();
        assert!(
            reasoning_text
                .iter()
                .any(|t| t.contains("Synthetic reasoning")),
            "delta.reasoning must be captured into a Reasoning sibling; got: {reasoning_text:?}"
        );

        // (b) Round-trip.
        let mut items = response.items.clone();
        items.push(ConversationItem::user("continue"));
        let req = ConversationRequest::from_items(items);
        let msgs = conversation_to_chat_messages(req.items.clone());
        let assistant = msgs
            .iter()
            .find(|m| m.role == Role::Assistant)
            .expect("assistant message present");
        assert_eq!(
            assistant.reasoning_content.as_deref(),
            Some("Synthetic reasoning arrives as delta.reasoning"),
            "delta.reasoning captured on turn N must resend as reasoning_content on turn N+1"
        );
    }

    /// A gateway sends a provider's signature for a turn in `reasoning_details`. The next request
    /// must send the entries back with that turn, and it must keep sending them after a user message.
    #[tokio::test]
    async fn reasoning_details_go_back_with_their_turn_on_every_later_request() {
        use xai_grok_sampling_types::ChatCompletionRequest;
        use xai_grok_sampling_types::conversation::ConversationRequest;

        let details_chunk = |details: serde_json::Value| {
            wire_chunk(serde_json::json!({
                "id": "chunk", "object": "chat.completion.chunk", "created": 0,
                "model": "google/gemini-4-neon",
                "choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_details": details}, "finish_reason": null}]
            }))
        };
        let mut answer = text_chunk("the answer");
        answer.model = "google/gemini-4-neon".into();
        answer.choices[0].finish_reason = None;
        let chunks = vec![
            details_chunk(
                serde_json::json!([{"type": "reasoning.text", "index": 0, "text": "I read "}]),
            ),
            details_chunk(
                serde_json::json!([{"type": "reasoning.text", "index": 0, "text": "the file."}]),
            ),
            details_chunk(
                serde_json::json!([{"type": "reasoning.encrypted", "index": 1, "data": "c2lnbmF0dXJl", "format": "google-gemini-v1"}]),
            ),
            Ok(answer),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let events = collect(stream_chat_completions(
            stream::iter(chunks).boxed(),
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        let response = match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => response,
            other => panic!("expected Completed, got {other:?}"),
        };

        let sent_entries = serde_json::json!([
            {"type": "reasoning.text", "index": 0, "text": "I read the file."},
            {"type": "reasoning.encrypted", "index": 1, "data": "c2lnbmF0dXJl", "format": "google-gemini-v1"},
        ]);
        let assistant_of = |items: Vec<ConversationItem>| {
            let mut request = ConversationRequest::from_items(items);
            request.model = Some("google/gemini-4-neon".into());
            let body = serde_json::to_value(ChatCompletionRequest::from(request)).unwrap();
            body["messages"][1].clone()
        };
        let mut history = vec![ConversationItem::user("read the file")];
        history.extend(response.items.clone());
        let in_the_turn = assistant_of(history.clone());
        assert_eq!(in_the_turn["reasoning_details"], sent_entries);
        assert!(
            in_the_turn.get("reasoning").is_none()
                && in_the_turn.get("reasoning_content").is_none(),
            "the entries hold the text, so it must not go a second time: {in_the_turn}"
        );

        history.push(ConversationItem::interjection("also read the log"));
        assert_eq!(
            assistant_of(history.clone()),
            in_the_turn,
            "a user message after the turn must not change how the turn is sent"
        );

        // Another model cannot read this signature.
        let mut other = ConversationRequest::from_items(history);
        other.model = Some("deepseek/deepseek-v4.1-flash".into());
        let body = serde_json::to_value(ChatCompletionRequest::from(other)).unwrap();
        assert!(
            body["messages"][1].get("reasoning_details").is_none(),
            "another model must not get these entries: {}",
            body["messages"][1]
        );
    }

    /// A text-only `length` finish completes with `stop_reason=Length` and the partial text preserved.
    /// Deciding whether to fail or salvage the truncation belongs to `drive_l2`, not this transform.
    #[tokio::test]
    async fn length_finish_completes_with_length_stop() {
        let raw = stream::iter::<Vec<Result<ChatCompletionChunk, SamplingError>>>(vec![
            Ok(text_chunk("truncated answ")),
            Ok(final_chunk(FinishReason::Length)),
        ])
        .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.stop_reason, Some(StopReason::Length));
                assert_eq!(response.assistant_text(), "truncated answ");
            }
            other => panic!("expected Completed(Length), got {other:?}"),
        }
    }

    /// Pins the load-bearing precedence: tool calls override an explicit `length` finish (opposite of the Messages backend).
    /// See the NOTE at the override site.
    #[tokio::test]
    async fn tool_calls_override_length_finish() {
        let tool_chunk = make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: None,
            content: None,
            reasoning_content: None,
            tool_calls: vec![ChunkToolCallDelta {
                index: 0,
                id: Some("call_cut".into()),
                kind: Some("function".into()),
                function: Some(ToolCallFunctionDelta {
                    name: Some("do_thing".into()),
                    arguments: Some("{\"x\": \"trunc".into()),
                }),
                vendor: Default::default(),
            }],
            tool_call_id: None,
        }]);
        let raw = stream::iter::<Vec<Result<ChatCompletionChunk, SamplingError>>>(vec![
            Ok(tool_chunk),
            Ok(final_chunk(FinishReason::Length)),
        ])
        .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.stop_reason, Some(StopReason::ToolCalls));
                assert_eq!(response.tool_calls().len(), 1);
            }
            other => panic!("expected Completed(ToolCalls), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_call_stream_emits_deltas_and_assembles_final_call() {
        // First chunk has id, name, and part of arguments
        let chunk1 = make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: None,
            content: None,
            reasoning_content: None,
            tool_calls: vec![ChunkToolCallDelta {
                index: 0,
                id: Some("call_abc".into()),
                kind: Some("function".into()),
                function: Some(ToolCallFunctionDelta {
                    name: Some("do_thing".into()),
                    arguments: Some("{\"x\":".into()),
                }),
                vendor: Default::default(),
            }],
            tool_call_id: None,
        }]);
        // Second chunk has only an argument fragment
        let chunk2 = make_chunk(vec![ChatChunkDelta {
            reasoning_details: Vec::new(),
            role: None,
            content: None,
            reasoning_content: None,
            tool_calls: vec![ChunkToolCallDelta {
                index: 0,
                id: None,
                kind: None,
                function: Some(ToolCallFunctionDelta {
                    name: None,
                    arguments: Some("1}".into()),
                }),
                vendor: Default::default(),
            }],
            tool_call_id: None,
        }]);

        let raw = stream::iter::<Vec<Result<ChatCompletionChunk, SamplingError>>>(vec![
            Ok(chunk1),
            Ok(chunk2),
        ])
        .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        let deltas: Vec<_> = events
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

        assert_eq!(deltas.len(), 2);
        assert_eq!(nth(&deltas, 0).0, 0);
        assert_eq!(nth(&deltas, 0).1.as_deref(), Some("call_abc"));
        assert_eq!(nth(&deltas, 0).2.as_deref(), Some("do_thing"));
        assert_eq!(nth(&deltas, 0).3.as_deref(), Some("{\"x\":"));
        assert_eq!(nth(&deltas, 1).1, None);
        assert_eq!(nth(&deltas, 1).2, None);
        assert_eq!(nth(&deltas, 1).3.as_deref(), Some("1}"));

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                let calls = response.tool_calls();
                assert_eq!(calls.len(), 1);
                assert_eq!(nth(calls, 0).id.as_ref(), "call_abc");
                assert_eq!(nth(calls, 0).name, "do_thing");
                assert_eq!(nth(calls, 0).arguments.as_ref(), "{\"x\":1}");
                assert_eq!(response.stop_reason, Some(StopReason::ToolCalls));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn mid_stream_error_yields_failed_no_completed() {
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("hi")),
            Err(SamplingError::EventStreamError("conn reset".into())),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        assert!(
            events
                .iter()
                .any(|e| matches!(e, SamplingEvent::Failed { .. }))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SamplingEvent::Completed { .. }))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timeout_when_stream_stalls() {
        // A stream that yields one chunk then hangs forever.
        let raw = stream::iter(vec![Ok(text_chunk("hello"))])
            .chain(stream::pending())
            .boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_millis(100),
        ))
        .await;

        // The stream emits StreamStarted, FirstToken, ChannelToken, then Failed(IdleTimeout) when the stall hits the deadline
        match events.last().unwrap() {
            SamplingEvent::Failed { error, .. } => {
                assert_eq!(error.kind, crate::events::SamplingErrorKind::IdleTimeout);
            }
            other => panic!("expected Failed(IdleTimeout), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn model_metadata_yielded_after_stream_started() {
        let raw = stream::iter(Vec::<Result<ChatCompletionChunk, SamplingError>>::new()).boxed();
        let metadata = ResponseModelMetadata {
            context_window: Some(8192),
            max_completion_tokens: Some(4096),
            models_etag: None,
            transport: None,
        };
        let events = collect(stream_chat_completions(
            raw,
            Some(metadata.clone()),
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        assert!(matches!(
            nth(&events, 0),
            SamplingEvent::StreamStarted { .. }
        ));
        match &nth(&events, 1) {
            SamplingEvent::ModelMetadata { metadata: m, .. } => {
                assert_eq!(m.context_window, Some(8192));
                assert_eq!(m.max_completion_tokens, Some(4096));
            }
            other => panic!("expected ModelMetadata second, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn usage_is_extracted_from_chunk() {
        let mut chunk_with_usage = make_chunk(vec![ChatChunkDelta::default()]);
        chunk_with_usage.usage = Some(Usage {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: None,
            cost: None,
        });

        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("ok")),
            Ok(chunk_with_usage),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;

        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                let u = response.usage.as_ref().expect("usage extracted");
                assert_eq!(u.prompt_tokens, 100);
                assert_eq!(u.completion_tokens, 50);
                assert_eq!(u.total_tokens, 150);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// Server-reported cost lands on the response; the REST mapper's `0` backfill means "unreported" and must yield `None`.
    #[tokio::test]
    async fn cost_is_extracted_and_zero_is_unreported() {
        for (wire, expected) in [(Some(78), Some(78)), (Some(0), None), (None, None)] {
            let mut chunk_with_usage = make_chunk(vec![ChatChunkDelta::default()]);
            chunk_with_usage.usage = Some(Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                prompt_tokens_details: None,
                completion_tokens_details: None,
                cost_in_usd_ticks: wire,
                cost: None,
            });
            let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
                Ok(text_chunk("ok")),
                Ok(chunk_with_usage),
                Ok(final_chunk(FinishReason::Stop)),
            ];
            let raw = stream::iter(chunks).boxed();
            let events = collect(stream_chat_completions(
                raw,
                None,
                rid(),
                Duration::from_secs(60),
            ))
            .await;
            match events.last().unwrap() {
                SamplingEvent::Completed { response, .. } => {
                    assert_eq!(response.cost_usd_ticks, expected, "wire {wire:?}");
                }
                other => panic!("expected Completed, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn later_missing_cost_does_not_clobber_earlier_ticks() {
        let mut first = make_chunk(vec![ChatChunkDelta::default()]);
        first.usage = Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: Some(99),
            cost: None,
        });
        let mut second = make_chunk(vec![ChatChunkDelta::default()]);
        second.usage = Some(Usage {
            prompt_tokens: 12,
            completion_tokens: 6,
            total_tokens: 18,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: Some(0),
            cost: None,
        });
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("ok")),
            Ok(first),
            Ok(second),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.cost_usd_ticks, Some(99));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// When the backend reports `usage.cost` (USD float, the OpenRouter /
    /// OpenAI-compatible form) but NOT `cost_in_usd_ticks`, the float is
    /// converted to integer ticks (×1e10, rounded) and flows through as
    /// `ConversationResponse.cost_usd_ticks`.
    #[tokio::test]
    async fn cost_float_converted_to_ticks_when_no_ticks_field() {
        let mut chunk_with_usage = make_chunk(vec![ChatChunkDelta::default()]);
        chunk_with_usage.usage = Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: None,
            cost: Some(0.0000416).map(xai_grok_sampling_types::UsageCost::from), // OpenRouter-style float
        });
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("ok")),
            Ok(chunk_with_usage),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.cost_usd_ticks, Some(416_000));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// When BOTH `cost_in_usd_ticks` and `cost` are present, the ticks field
    /// is authoritative.
    #[tokio::test]
    async fn cost_ticks_preferred_over_cost_float() {
        let mut chunk_with_usage = make_chunk(vec![ChatChunkDelta::default()]);
        chunk_with_usage.usage = Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: Some(42),
            cost: Some(0.0000999).map(xai_grok_sampling_types::UsageCost::from),
        });
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("ok")),
            Ok(chunk_with_usage),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.cost_usd_ticks, Some(42));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// When neither cost field is present, the cost stays `None` (honest absence).
    #[tokio::test]
    async fn cost_none_when_neither_field_present() {
        let mut chunk_with_usage = make_chunk(vec![ChatChunkDelta::default()]);
        chunk_with_usage.usage = Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
            completion_tokens_details: None,
            cost_in_usd_ticks: None,
            cost: None,
        });
        let chunks: Vec<Result<ChatCompletionChunk, SamplingError>> = vec![
            Ok(text_chunk("ok")),
            Ok(chunk_with_usage),
            Ok(final_chunk(FinishReason::Stop)),
        ];
        let raw = stream::iter(chunks).boxed();
        let events = collect(stream_chat_completions(
            raw,
            None,
            rid(),
            Duration::from_secs(60),
        ))
        .await;
        match events.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.cost_usd_ticks, None);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }
}
