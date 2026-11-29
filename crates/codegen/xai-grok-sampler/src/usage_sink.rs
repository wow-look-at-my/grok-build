//! Every model request a [`crate::SamplingClient`] sends reports its usage here, once.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::stream::{BoxStream, Stream, StreamExt};
use xai_grok_sampling_types::ollama::OllamaChatChunk;
use xai_grok_sampling_types::{ChatCompletionChunk, Result, TokenUsage, UsageCost, messages, rs};

use crate::stream::usage::{CallUsage, MessagesUsageAccumulator};

/// One HTTP call to a model provider, as the client saw it end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BilledCall {
    /// The model the provider named in its response, else the model the request named.
    pub model: String,
    pub usage: Option<TokenUsage>,
    /// The price the provider put on the call, in USD ticks. `None` when the provider reported none.
    pub cost_usd_ticks: Option<i64>,
    /// Time from the slot grant to the end of the response.
    pub duration: Duration,
}

/// Receives the usage of every call a client sends. It must be cheap and must not block.
pub trait UsageSink: Send + Sync + std::fmt::Debug {
    fn record_call(&self, call: BilledCall);
}

pub type SharedUsageSink = Arc<dyn UsageSink>;

/// The sink of a call that belongs to no session. The reason names the caller in the log.
#[derive(Debug)]
struct NoSessionSink {
    reason: &'static str,
}

impl UsageSink for NoSessionSink {
    fn record_call(&self, call: BilledCall) {
        tracing::debug!(
            caller = self.reason,
            model = %call.model,
            cost_usd_ticks = ?call.cost_usd_ticks,
            "model call outside a session; no session ledger records it"
        );
    }
}

/// A sink for a caller that has no session ledger. Use it only where no session exists.
pub fn no_session_sink(reason: &'static str) -> SharedUsageSink {
    Arc::new(NoSessionSink { reason })
}

/// The usage of one call while its response arrives. It reports once: at the end, on the
/// terminal item, or when it is dropped.
pub(crate) struct CallMeter {
    sink: Option<SharedUsageSink>,
    request_model: String,
    reported_model: Option<String>,
    usage: CallUsage,
    messages: MessagesUsageAccumulator,
    started: Instant,
    reported: bool,
    /// The provider bills the input it received, whether the response ever reports usage.
    request_bytes: usize,
    output_bytes: usize,
    /// The request body and the output text, kept only while go-tokenizer is installed to count them.
    request_body: Option<Vec<u8>>,
    output_text: Option<String>,
    tokenizer: Option<&'static std::path::Path>,
    /// A response body began to arrive: the provider accepted the request.
    streamed: bool,
}

impl CallMeter {
    pub(crate) fn new(sink: Option<SharedUsageSink>, request_model: String) -> Self {
        Self {
            sink,
            request_model,
            reported_model: None,
            usage: CallUsage::default(),
            messages: MessagesUsageAccumulator::default(),
            started: Instant::now(),
            reported: false,
            request_bytes: 0,
            output_bytes: 0,
            request_body: None,
            output_text: None,
            tokenizer: crate::token_estimate::go_tokenizer(),
            streamed: false,
        }
    }

    /// Size `body` for the estimate a stream that ends without usage is billed at.
    pub(crate) fn estimate_request<T: serde::Serialize + ?Sized>(&mut self, body: &T) {
        if self.sink.is_none() {
            return;
        }
        if self.tokenizer.is_some() {
            if let Ok(bytes) = serde_json::to_vec(body) {
                self.request_bytes = bytes.len();
                self.request_body = Some(bytes);
                self.output_text = Some(String::new());
            }
            return;
        }
        let mut counter = ByteCounter(0);
        if serde_json::to_writer(&mut counter, body).is_ok() {
            self.request_bytes = counter.0;
        }
    }

    fn note_output(&mut self, text: &str) {
        self.output_bytes += text.len();
        if let Some(output) = self.output_text.as_mut() {
            output.push_str(text);
        }
    }

    fn note_model(&mut self, model: &str) {
        if self.reported_model.is_none() && !model.is_empty() {
            self.reported_model = Some(model.to_owned());
        }
    }

    /// Report what arrived. A stream that ended with neither usage nor cost is
    /// billed at its estimate. Any other call without them reports nothing.
    pub(crate) fn finish(&mut self) {
        if std::mem::replace(&mut self.reported, true) {
            return;
        }
        if self.sink.is_none() {
            return;
        }
        let CallUsage {
            usage,
            cost_usd_ticks,
        } = std::mem::take(&mut self.usage);
        let model = self
            .reported_model
            .take()
            .unwrap_or_else(|| std::mem::take(&mut self.request_model));
        let Some(sink) = self.sink.clone() else {
            return;
        };
        let duration = self.started.elapsed();
        if usage.is_none() && cost_usd_ticks.is_none() {
            if !self.streamed || self.request_bytes == 0 {
                return;
            }
            if let (Some(tokenizer), Some(body)) = (self.tokenizer, self.request_body.take()) {
                // A count of a large request takes a while: keep it off the thread that polls the stream.
                let output = self.output_text.take().unwrap_or_default();
                let (request_bytes, output_bytes) = (self.request_bytes, self.output_bytes);
                std::thread::spawn(move || {
                    let request = crate::token_estimate::request_text(&body);
                    let encoding = crate::token_estimate::encoding_for_model(&model);
                    let (usage, source) = match crate::token_estimate::count_with(
                        tokenizer,
                        encoding,
                        &[&request, &output],
                    )
                    .as_deref()
                    {
                        Some(&[prompt, completion]) => {
                            (estimated_usage(prompt, completion), encoding)
                        }
                        _ => (estimate_from_bytes(request_bytes, output_bytes), "bytes/4"),
                    };
                    record_estimate(&*sink, model, usage, duration, source);
                });
                return;
            }
            let estimate = estimate_from_bytes(self.request_bytes, self.output_bytes);
            record_estimate(&*sink, model, estimate, duration, "bytes/4");
            return;
        }
        sink.record_call(BilledCall {
            model,
            usage,
            cost_usd_ticks,
            duration,
        });
    }

    pub(crate) fn observe_chat_response(
        &mut self,
        response: &xai_grok_sampling_types::ChatCompletionResponse,
    ) {
        self.note_model(&response.model);
        if let Some(usage) = response.usage.as_ref() {
            self.usage.observe_chat_completions(usage);
        }
    }

    pub(crate) fn observe_responses_response(&mut self, response: &rs::Response) {
        self.note_model(&response.model);
        self.usage = CallUsage::of_responses(response);
    }

    /// Read the `model` and `usage` of a JSON body from an endpoint that is not a chat API.
    /// Token counts and a reported cost are kept. A body without them leaves the meter empty.
    pub(crate) fn observe_endpoint_body(&mut self, body: &[u8]) {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
            return;
        };
        if let Some(model) = value.get("model").and_then(serde_json::Value::as_str) {
            self.note_model(model);
        }
        let Some(usage) = value
            .get("usage")
            .and_then(|u| serde_json::from_value::<EndpointUsage>(u.clone()).ok())
        else {
            return;
        };
        let counted = usage.prompt_tokens > 0 || usage.completion_tokens > 0;
        let tokens = counted.then(|| TokenUsage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage
                .total_tokens
                .max(usage.prompt_tokens.saturating_add(usage.completion_tokens)),
            reasoning_tokens: 0,
            cached_prompt_tokens: 0,
            cache_creation_prompt_tokens: 0,
        });
        self.usage = CallUsage {
            usage: tokens,
            cost_usd_ticks: crate::stream::usage::wire_cost_ticks(
                usage.cost_in_usd_ticks,
                usage.cost.as_ref(),
            ),
        };
    }

    pub(crate) fn observe_messages_response(&mut self, response: &messages::MessagesResponse) {
        self.note_model(&response.model);
        self.messages.observe_response(&response.usage);
        self.usage = self.messages.finish();
    }
}

/// The `usage` object of an endpoint body. Every field is optional: an embeddings body has no
/// completion count, and an image body can have only a cost.
#[derive(serde::Deserialize)]
struct EndpointUsage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
    #[serde(default)]
    total_tokens: u32,
    #[serde(default)]
    cost_in_usd_ticks: Option<i64>,
    #[serde(default)]
    cost: Option<UsageCost>,
}

impl Drop for CallMeter {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Reads one stream item into the meter. `true` means the item carries the call's final usage.
pub(crate) type Observe<T> = fn(&mut CallMeter, &T) -> bool;

pub(crate) fn observe_chat_chunk(meter: &mut CallMeter, chunk: &ChatCompletionChunk) -> bool {
    meter.note_model(&chunk.model);
    for choice in &chunk.choices {
        let delta = &choice.delta;
        for text in [&delta.content, &delta.reasoning_content]
            .into_iter()
            .flatten()
        {
            meter.note_output(text);
        }
        for arguments in delta
            .tool_calls
            .iter()
            .filter_map(|t| t.function.as_ref()?.arguments.as_ref())
        {
            meter.note_output(arguments);
        }
    }
    if let Some(usage) = chunk.usage.as_ref() {
        meter.usage.observe_chat_completions(usage);
    }
    false
}

pub(crate) fn observe_responses_event(
    meter: &mut CallMeter,
    event: &rs::ResponseStreamEvent,
) -> bool {
    use rs::ResponseStreamEvent as E;
    match event {
        E::ResponseOutputTextDelta(e) => meter.note_output(&e.delta),
        E::ResponseRefusalDelta(e) => meter.note_output(&e.delta),
        E::ResponseFunctionCallArgumentsDelta(e) => meter.note_output(&e.delta),
        E::ResponseReasoningSummaryTextDelta(e) => meter.note_output(&e.delta),
        E::ResponseReasoningTextDelta(e) => meter.note_output(&e.delta),
        _ => {}
    }
    let response = match event {
        E::ResponseCompleted(e) => &e.response,
        E::ResponseIncomplete(e) => &e.response,
        E::ResponseFailed(e) => &e.response,
        _ => return false,
    };
    meter.observe_responses_response(response);
    true
}

pub(crate) fn observe_messages_event(
    meter: &mut CallMeter,
    event: &messages::MessageStreamEvent,
) -> bool {
    use messages::MessageStreamEvent as E;
    match event {
        E::MessageStart { message } => {
            meter.note_model(&message.model);
            meter.messages.observe_start(&message.usage);
        }
        E::MessageDelta { usage, .. } => meter.messages.observe_delta(usage),
        E::ContentBlockDelta { delta, .. } => {
            match delta {
                messages::StreamDelta::TextDelta { text } => meter.note_output(text),
                messages::StreamDelta::InputJsonDelta { partial_json } => {
                    meter.note_output(partial_json)
                }
                messages::StreamDelta::ThinkingDelta { thinking } => meter.note_output(thinking),
                messages::StreamDelta::SignatureDelta { .. } | messages::StreamDelta::Unknown => {}
            }
            return false;
        }
        E::MessageStop => {
            meter.usage = meter.messages.finish();
            return true;
        }
        _ => return false,
    }
    meter.usage = meter.messages.finish();
    false
}

pub(crate) fn observe_ollama_chunk(meter: &mut CallMeter, chunk: &OllamaChatChunk) -> bool {
    if let Some(model) = chunk.model.as_deref() {
        meter.note_model(model);
    }
    if !chunk.done {
        return false;
    }
    meter.usage = CallUsage::from_ollama_done(chunk);
    true
}

/// Meter `stream`. A meter with no sink leaves the stream as it is.
pub(crate) fn meter_stream<T: Send + 'static>(
    stream: BoxStream<'static, Result<T>>,
    meter: CallMeter,
    observe: Observe<T>,
) -> BoxStream<'static, Result<T>> {
    if meter.sink.is_none() {
        return stream;
    }
    let mut meter = meter;
    meter.streamed = true;
    Metered {
        inner: stream,
        meter,
        observe,
    }
    .boxed()
}

fn estimated_usage(prompt: u32, completion: u32) -> TokenUsage {
    TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt.saturating_add(completion),
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
    }
}

fn estimate_from_bytes(request_bytes: usize, output_bytes: usize) -> TokenUsage {
    use crate::token_estimate::bytes_over_four;
    estimated_usage(
        bytes_over_four(request_bytes),
        bytes_over_four(output_bytes),
    )
}

/// Bill a stream that ended with no usage reported, at `usage`.
fn record_estimate(
    sink: &dyn UsageSink,
    model: String,
    usage: TokenUsage,
    duration: Duration,
    source: &str,
) {
    tracing::warn!(
        model = %model,
        prompt_tokens = usage.prompt_tokens,
        completion_tokens = usage.completion_tokens,
        source,
        "stream ended with no usage reported; billing the call at an estimate of its request and output"
    );
    sink.record_call(BilledCall {
        model,
        usage: Some(usage),
        cost_usd_ticks: None,
        duration,
    });
}

/// An `io::Write` that only counts what is written to it.
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Metered<T> {
    inner: BoxStream<'static, Result<T>>,
    meter: CallMeter,
    observe: Observe<T>,
}

impl<T> Stream for Metered<T> {
    type Item = Result<T>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let polled = this.inner.as_mut().poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(item))) => {
                if (this.observe)(&mut this.meter, item) {
                    this.meter.finish();
                }
            }
            Poll::Ready(None) => this.meter.finish(),
            Poll::Ready(Some(Err(_))) | Poll::Pending => {}
        }
        polled
    }
}

#[cfg(test)]
#[path = "usage_sink_tests.rs"]
mod tests;
