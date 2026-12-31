//! HTTP client for the xAI sampling APIs.
//!
//! Owns the `HttpClient`, default request headers, the credential, and per-method defaults.
//! Talks to three backend shapes:
//!
//! * Chat Completions (`/chat/completions`)
//! * Responses API (`/responses`)
//! * Anthropic Messages API (`/messages`)
//!
//! All trace-upload and URL-based header injection is intentionally *not* here.
//! The session puts per-request headers (proxy auth, OTel context, etc.) into [`SamplerConfig::extra_headers`] before constructing the client.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use futures_util::stream::{BoxStream, Stream};
use indexmap::IndexMap;
use serde::Serialize;
use tracing::Instrument;
use xai_grok_net::header::{
    ACCEPT, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    USER_AGENT,
};
use xai_grok_net::{Auth, HttpClient, KeyScheme, SentBearerSuffix, is_credential_header};

use xai_grok_sampling_types::error::{
    api_error_message_for_endpoint, error_chain, name_tool_indices, parse_error_code,
    try_parse_stream_error, user_facing_api_error_message,
};

/// The provider message with each `tools.N` path naming the tool at `N`.
fn name_rejected_tools<'a>(message: String, names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    if names.is_empty() {
        return message;
    }
    name_tool_indices(&message, &names)
}
use xai_grok_sampling_types::{
    ChatCompletionChunk, ChatCompletionRequest, ChatCompletionResponse, ConversationRequest,
    ConversationResponse, CreateResponseWrapper, DEFAULT_EXACT_REPETITION_MIN_TOKENS,
    DOOM_LOOP_CHECK_HEADER, EXACT_REPETITION_CHECK_HEADER, MessagesRequestWrapper, PriorityFields,
    RequestLane, RequestPriority, ResponseModelMetadata, Result, SamplingError, SentCredential,
    build_messages_request, is_check_event, messages, rs,
};

use crate::config::{AuthScheme, OriginClientInfo, RequestCompression, SamplerConfig};
use crate::events::SamplingErrorInfo;
use crate::request_compression::{
    BASE_HEADER, BASE_MISSING_HEADER, DELTA_HEADER, DELTA_VALUE, compress_body,
    compress_body_against, delta_capable, note_response_headers, pick_delta_base,
    remember_delta_base, should_compress,
};
use crate::span_timing::{ERROR, STATUS_CODE, SUCCESS, StreamSpanTiming};
use crate::stream_classify::{chat_chunk_class, message_event_class, responses_event_class};
use xai_grok_auth::bearer_suffix;

pub use xai_grok_sampling_types::ApiBackend;

const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");

/// A request this client is about to send. The credential stays an [`Auth`]
/// until `xai-grok-net` writes it, so `headers` never holds one.
struct HttpRequest {
    url: String,
    auth: Auth,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    /// The first header that did not parse. `send` fails with it.
    invalid_header: Option<&'static str>,
    /// Set when the body went to a delta relay, which keeps it as the next base.
    delta: Option<DeltaPlan>,
    /// The JSON body's size, set when `body` holds an encoded form of it.
    plain_len: Option<usize>,
}

/// What one send put on the wire.
struct SentBody {
    encoding: xai_grok_sampling_types::BodyEncoding,
    plain_bytes: u64,
    wire_bytes: u64,
}

impl SentBody {
    fn of(request: &HttpRequest) -> Self {
        use xai_grok_sampling_types::BodyEncoding;
        let wire = request.body.as_ref().map_or(0, Vec::len);
        let zstd = request
            .headers
            .get(CONTENT_ENCODING)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"zstd"));
        let encoding = match (zstd, request.headers.contains_key(BASE_HEADER)) {
            (false, _) => BodyEncoding::Plain,
            (true, false) => BodyEncoding::Zstd,
            (true, true) => BodyEncoding::ZstdDelta,
        };
        Self {
            encoding,
            plain_bytes: request.plain_len.unwrap_or(wire) as u64,
            wire_bytes: wire as u64,
        }
    }
}

/// What a delta relay keeps of one request, and how to resend it.
struct DeltaPlan {
    url: String,
    plain: Arc<[u8]>,
    /// The body was encoded against a kept base.
    against_base: bool,
}

impl HttpRequest {
    /// Append a header, as `RequestBuilder::header` does.
    fn header<K, V>(mut self, name: K, value: V) -> Self
    where
        K: TryInto<HeaderName>,
        V: TryInto<HeaderValue>,
    {
        match (name.try_into(), value.try_into()) {
            (Ok(name), Ok(value)) => {
                self.headers.append(name, value);
            }
            _ => {
                self.invalid_header.get_or_insert("Invalid request header");
            }
        }
        self
    }

    fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    fn url(&self) -> &str {
        &self.url
    }

    /// Every sampling request is a POST.
    fn method(&self) -> &'static str {
        "POST"
    }

    /// Serialize `payload` as the body. A caller-set `Content-Type` wins.
    fn json<T: Serialize + ?Sized>(mut self, payload: &T) -> Result<Self> {
        let json = serde_json::to_vec(payload).map_err(SamplingError::Serialization)?;
        let json = pinned_body(&json)?.unwrap_or(json);
        if !self.headers.contains_key(CONTENT_TYPE) {
            self.headers
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        self.body = Some(json);
        Ok(self)
    }
}

/// The body of a request whose model id pins an endpoint, with the pin in the
/// `provider` object. `None` for a plain model id.
fn pinned_body(json: &[u8]) -> Result<Option<Vec<u8>>> {
    use xai_grok_sampling_types::model_endpoint::{apply_endpoint_pin, split_pinned_model};

    #[derive(serde::Deserialize)]
    struct ModelOnly<'a> {
        #[serde(borrow, default)]
        model: Option<std::borrow::Cow<'a, str>>,
    }

    let pinned = serde_json::from_slice::<ModelOnly<'_>>(json)
        .ok()
        .and_then(|body| body.model)
        .is_some_and(|model| split_pinned_model(&model).is_some());
    if !pinned {
        return Ok(None);
    }
    let mut body = serde_json::from_slice(json).map_err(SamplingError::Serialization)?;
    apply_endpoint_pin(&mut body);
    serde_json::to_vec(&body)
        .map(Some)
        .map_err(SamplingError::Serialization)
}

/// The tail of the credential that produced `response`. `xai-grok-net` records it for a key
/// or a session. A configured header has no record, so the capture from [`SamplingClient::post`] stays.
fn wire_fragment(response: &xai_grok_net::Response, captured: Option<String>) -> Option<String> {
    response
        .extensions()
        .get::<SentBearerSuffix>()
        .map(|sent| sent.0.clone())
        .or(captured)
}

/// Process-level fallback for the `x-grok-client-identifier` header.
const DEFAULT_CLIENT_IDENTIFIER: &str = "grok-shell";

/// Product identifier baked into User-Agent strings.
const AGENT_PRODUCT: &str = "grok-shell";
const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 128_000;

/// Per-request `x-grok-*` headers. Optional fields are skipped when empty/`None`.
struct GrokRequestHeaders<'a> {
    conv_id: &'a str,
    req_id: &'a str,
    model_id: &'a str,
    session_id: &'a str,
    turn_idx: Option<&'a str>,
    /// Turn-level resubmit attempt; the proxy counts retry traffic by it.
    transient_retry: Option<&'a str>,
    agent_id: &'a str,
    deployment_id: Option<&'a str>,
    user_id: Option<&'a str>,
}

impl GrokRequestHeaders<'_> {
    fn apply(&self, builder: HttpRequest) -> HttpRequest {
        let mut b = builder
            .header("x-grok-conv-id", self.conv_id)
            .header("x-grok-req-id", self.req_id)
            .header("x-grok-model-override", self.model_id)
            .header("x-grok-session-id", self.session_id)
            .header("x-grok-agent-id", self.agent_id);
        if let Some(idx) = self.turn_idx {
            b = b.header("x-grok-turn-idx", idx);
        }
        if let Some(attempt) = self.transient_retry {
            b = b.header("x-grok-transient-retry", attempt);
        }
        if let Some(id) = self.deployment_id.filter(|s| !s.is_empty()) {
            b = b.header("x-grok-deployment-id", id);
        }
        if let Some(id) = self.user_id.filter(|s| !s.is_empty()) {
            b = b.header("x-grok-user-id", id);
        }
        b
    }
}

/// Deserialize a Responses SSE event, stripping unknown tools and rewriting terminal `total_tokens` from `context_details`.
pub(crate) fn deserialize_response_event(data: &str) -> Result<rs::ResponseStreamEvent> {
    let mut event = match from_sse_payload::<rs::ResponseStreamEvent>(data) {
        Ok(event) => event,
        Err(first_err) => {
            // Try sanitizing: parse as Value, repair the shapes a gateway
            // leaves out, strip unknown tools, retry.
            if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data) {
                null_lists_as_empty(&mut value);
                synthesized_fields_filled(&mut value);
                // Strip tools that async_openai's rs::Tool can't deserialize (e.g., xAI-specific "x_search")
                // Instead of maintaining a hardcoded allowlist, try deserializing each tool entry; if it fails, drop it
                if let Some(tools) = value
                    .pointer_mut("/response/tools")
                    .and_then(|v| v.as_array_mut())
                {
                    tools.retain(|t| serde_json::from_value::<rs::Tool>(t.clone()).is_ok());
                }
                // `rs::ServiceTier` is a closed enum with no `fast` or `ultrafast`. The terminal event keeps the name in its metadata.
                if let Some(tier) = value.pointer_mut("/response/service_tier")
                    && serde_json::from_value::<Option<rs::ServiceTier>>(tier.clone()).is_err()
                {
                    *tier = serde_json::Value::Null;
                }
                if let Ok(mut event) = serde_json::from_value::<rs::ResponseStreamEvent>(value) {
                    apply_terminal_event_overrides(&mut event, data);
                    return Ok(event);
                } else {
                    // The strict error names the nulls it saw; the rescue's own
                    // error names what is still missing after the repair.
                    tracing::debug!(
                        target: crate::sampling_log::TARGET,
                        event = "response_rescue_failed",
                        "the repair pass did not produce a parseable event"
                    );
                }
            }
            tracing::error!(
                error = %first_err,
                raw_data = %data,
                "Failed to deserialize ResponseStreamEvent from stream"
            );
            return Err(first_err);
        }
    };
    apply_terminal_event_overrides(&mut event, data);
    Ok(event)
}

/// Keys the wire schemas type as a list, so `null` there is a producer bug
/// rather than a value we would lose by rewriting it.
const NULL_TOLERANT_LIST_KEYS: &[&str] = &[
    "annotations",
    "bytes",
    "choices",
    "command",
    "content",
    "data",
    "env",
    "filters",
    "logprobs",
    "outputs",
    "output",
    "queries",
    "summary",
    "tool_calls",
    "tools",
    "top_logprobs",
    "vector_store_ids",
];

/// Keys the wire schemas type as a required sub-object, where a gateway sends
/// `null` for one it never filled in.
const NULL_TOLERANT_OBJECT_KEYS: &[(&str, &[(&str, u64)])] = &[
    ("input_tokens_details", &[("cached_tokens", 0)]),
    ("output_tokens_details", &[("reasoning_tokens", 0)]),
];

/// Rewrite `null` to `[]` at [`NULL_TOLERANT_LIST_KEYS`], recursively.
/// Reports whether anything changed, so a caller can skip a retry that cannot
/// differ. A gateway written in Go marshals an unset slice as `null`, so
/// `response.created` -- whose output list is empty by definition. Go arrives
/// as `"output": null` and fails the parse.
fn null_lists_as_empty(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            let mut changed = false;
            for (key, child) in map.iter_mut() {
                if child.is_null() && NULL_TOLERANT_LIST_KEYS.contains(&key.as_str()) {
                    *child = serde_json::Value::Array(Vec::new());
                    changed = true;
                } else if child.is_null()
                    && let Some((_, fields)) = NULL_TOLERANT_OBJECT_KEYS
                        .iter()
                        .find(|(name, _)| *name == key.as_str())
                {
                    *child = serde_json::Value::Object(
                        fields
                            .iter()
                            .map(|(name, value)| {
                                (name.to_string(), serde_json::Value::from(*value))
                            })
                            .collect(),
                    );
                    changed = true;
                } else {
                    changed |= null_lists_as_empty(child);
                }
            }
            changed
        }
        serde_json::Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| null_lists_as_empty(item) || changed),
        _ => false,
    }
}

/// Whether `value` looks like a Responses API response object: it carries the
/// identity fields an object of that kind always has.
fn is_response_object(value: &serde_json::Value) -> bool {
    let serde_json::Value::Object(map) = value else {
        return false;
    };
    map.contains_key("id") && map.contains_key("created_at") && map.contains_key("model")
}

/// The `status` an event's own type implies. `None` leaves the payload alone:
/// an unknown type states nothing about the outcome, and a status the payload
/// carries is never overwritten.
fn status_for_event_type(event_type: Option<&str>) -> Option<&'static str> {
    match event_type {
        Some("response.created" | "response.in_progress" | "response.output_item.added") => {
            Some("in_progress")
        }
        Some("response.completed") => Some("completed"),
        Some("response.failed") => Some("failed"),
        Some("response.incomplete") => Some("incomplete"),
        _ => None,
    }
}

/// Fill in the fields a synthesized frame omits, so the frame parses. A
/// gateway that speaks the streaming subset builds these frames itself rather
/// than forwarding the provider's. It fills in only what it has deciphered by
/// then. Omissions each kill the stream on the frame that carries them,
/// because `async_openai` types every one as required: * `response.status`.
/// Those Omissions are on the frames that open the stream. * a reasoning
/// item's `summary`, which arrives as a sibling event stream and is not yet
/// on the item when the item is announced. * a message item's `status`, which
/// appears only once the item is done. An omission is filled only where the
/// payload's own event type says what the value is, and a value the payload
/// carries is left alone.
fn synthesized_fields_filled(value: &mut serde_json::Value) -> bool {
    let serde_json::Value::Object(map) = value else {
        return false;
    };
    let event_type = map.get("type").and_then(|t| t.as_str()).map(str::to_owned);
    let status = status_for_event_type(event_type.as_deref());

    let mut changed = false;
    if let Some(response) = map.get_mut("response").filter(|v| is_response_object(v)) {
        changed |= insert_if_absent(response, "status", status);
        changed |= fill_output_items(response, status);
    }
    if let Some(item) = map.get_mut("item") {
        changed |= fill_output_item(item, status);
    }
    if let Some(output) = map.get_mut("output").and_then(|v| v.as_array_mut()) {
        for item in output {
            changed |= fill_output_item(item, status);
        }
    }
    changed |= fill_event_fields(map);
    changed
}

/// Top-level index fields an event omits, keyed by the event's own type. A
/// reasoning summary streams one part per reasoning item, and the item is
/// what the event identifies. The part index is therefore always the first
/// one, and the event carries no other reading.
fn fill_event_fields(map: &mut serde_json::Map<String, serde_json::Value>) -> bool {
    let Some(event_type) = map.get("type").and_then(|t| t.as_str()).map(str::to_owned) else {
        return false;
    };
    let field = match event_type.as_str() {
        "response.reasoning_summary_text.delta" | "response.reasoning_summary_text.done" => {
            "summary_index"
        }
        _ => return false,
    };
    if map.contains_key(field) {
        return false;
    }
    map.insert(field.to_string(), serde_json::Value::from(0));
    true
}

/// Fill the fields of every item in a response object's `output` list.
fn fill_output_items(response: &mut serde_json::Value, status: Option<&'static str>) -> bool {
    let Some(output) = response.get_mut("output").and_then(|v| v.as_array_mut()) else {
        return false;
    };
    let mut changed = false;
    for item in output {
        changed |= fill_output_item(item, status);
    }
    changed
}

/// Fill the fields one output item omits, keyed by the item's own `type`.
fn fill_output_item(item: &mut serde_json::Value, status: Option<&'static str>) -> bool {
    let Some(kind) = item.get("type").and_then(|t| t.as_str()).map(str::to_owned) else {
        return false;
    };
    match kind.as_str() {
        // A reasoning item's summary arrives as its own event stream, so the item is announced before it has one.
        "reasoning" => insert_if_absent(item, "summary", Some("")),
        "message" => insert_if_absent(item, "status", status),
        _ => false,
    }
}

/// Insert `key` as an empty list or as `value`, unless the object already
/// carries the key. An absent key with nothing to insert changes nothing.
fn insert_if_absent(
    object: &mut serde_json::Value,
    key: &str,
    value: Option<&'static str>,
) -> bool {
    let serde_json::Value::Object(map) = object else {
        return false;
    };
    if map.contains_key(key) {
        return false;
    }
    let Some(value) = value else {
        return false;
    };
    let replacement = if value.is_empty() {
        serde_json::Value::Array(Vec::new())
    } else {
        serde_json::Value::String(value.to_string())
    };
    map.insert(key.to_string(), replacement);
    true
}

/// Dotted paths of every `null` in the payload, for a failure that named no
/// field of its own. Keys only, never values: this text reaches the user's
/// screen, and the payload is their generated content.
fn null_key_paths(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
    const MAX: usize = 8;
    if out.len() >= MAX {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                if child.is_null() {
                    out.push(path);
                    if out.len() >= MAX {
                        return;
                    }
                } else {
                    null_key_paths(child, &path, out);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                null_key_paths(item, &format!("{prefix}[{index}]"), out);
            }
        }
        _ => {}
    }
}

/// Deserialize an SSE payload, naming the field that failed. serde_json alone
/// renders a rejected payload as "invalid type: null, expected a sequence".
/// And for a buffered (internally tagged) event it carries no line/column
/// either, so the message names neither the field nor the offset. That is the
/// whole error a user gets, and there is nothing in it to act on.
/// `serde_path_to_error` supplies the field path on a derived struct
/// (`choices[0].delta.content`). It cannot on a `#[serde(tag = "type")]`
/// event, because serde buffers the content before the variant is known. The
/// tracker never sees those keys — measured, not assumed.
fn from_sse_payload<T: serde::de::DeserializeOwned>(data: &str) -> Result<T> {
    let deserializer = &mut serde_json::Deserializer::from_str(data);
    serde_path_to_error::deserialize(deserializer).map_err(|err| {
        let path = err.path().to_string();
        let inner = err.into_inner();
        if !path.is_empty() && path != "." {
            return SamplingError::serialization_message(format!("{path}: {inner}"));
        }
        let mut nulls = Vec::new();
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(data) {
            null_key_paths(&value, "", &mut nulls);
        }
        if nulls.is_empty() {
            SamplingError::Serialization(inner)
        } else {
            SamplingError::serialization_message(format!(
                "{inner} (null in this payload: {})",
                nulls.join(", ")
            ))
        }
    })
}

/// Strict parse, then one retry with the payload's null lists read as empty.
/// The retry only runs when the strict parse failed. There was something to
/// rewrite. A retry that also fails reports the STRICT error — so a
/// malformed payload is never described in terms of the rewrite.
fn parse_sse_event<T: serde::de::DeserializeOwned>(data: &str) -> Result<T> {
    let strict = match from_sse_payload::<T>(data) {
        Ok(event) => return Ok(event),
        Err(err) => err,
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data) else {
        return Err(strict);
    };
    // Both repairs run: each sees a different kind of omission.
    let lists = null_lists_as_empty(&mut value);
    let synthesized = synthesized_fields_filled(&mut value);
    if lists || synthesized {
        match serde_json::from_value::<T>(value) {
            Ok(event) => return Ok(event),
            Err(rescue) => {
                tracing::debug!(
                    error = %rescue,
                    "the rescue pass did not produce a parseable event"
                );
            }
        }
    }
    Err(strict)
}

/// On `response.completed` / `response.incomplete`, rewrite `usage.total_tokens` to the live context length from `context_details`.
/// Billing fields stay on the cumulative wire values, so telemetry is unaffected.
fn apply_terminal_event_overrides(event: &mut rs::ResponseStreamEvent, data: &str) {
    let response = match event {
        rs::ResponseStreamEvent::ResponseCompleted(e) => &mut e.response,
        rs::ResponseStreamEvent::ResponseIncomplete(e) => &mut e.response,
        _ => return,
    };
    // Re-parse for fields async_openai's types omit (context total, cost ticks).
    let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
        return;
    };
    if let Some(tier) =
        xai_grok_sampling_types::served_tier(value.pointer("/response/service_tier"), None)
    {
        response
            .metadata
            .get_or_insert_with(Default::default)
            .insert(SERVED_TIER_METADATA_KEY.to_owned(), tier);
    }
    // Stash cost ticks in metadata for stream_responses. Wire forms are
    // supported: xAI `cost_in_usd_ticks` (integer, authoritative) and the
    // standard `usage.cost` USD float (OpenRouter, etc.) converted to ticks.
    // The `usage.cost` value may be a bare float or a Bifrost cost object
    // (`{"total_cost": ...}`); both are handled via `UsageCost`.
    let ticks = xai_grok_sampling_types::reported_cost_ticks(
        value
            .pointer("/response/usage/cost_in_usd_ticks")
            .and_then(|v| v.as_i64()),
    )
    .or_else(|| {
        xai_grok_sampling_types::usd_float_to_ticks(
            value
                .pointer("/response/usage/cost")
                .and_then(|v| {
                    serde_json::from_value::<xai_grok_sampling_types::UsageCost>(v.clone()).ok()
                })
                .map(|c| c.as_usd_float()),
        )
        .unwrap_or_else(|err| {
            tracing::error!(
                error = %err,
                "provider reported a usage.cost with no tick form; leaving the response unpriced"
            );
            None
        })
    });
    if let Some(ticks) = ticks {
        response
            .metadata
            .get_or_insert_with(Default::default)
            .insert(COST_USD_TICKS_METADATA_KEY.to_owned(), ticks.to_string());
    }
    let Some(usage) = response.usage.as_mut() else {
        return;
    };
    let Some(total) = extract_context_total(&value) else {
        return;
    };
    usage.total_tokens = total;
}

/// Metadata key that carries cost ticks through the typed Response events, which have no field for them.
pub(crate) const COST_USD_TICKS_METADATA_KEY: &str = "xai.cost_usd_ticks";

/// Metadata key that carries the served tier, because the typed field cannot hold every name.
pub(crate) const SERVED_TIER_METADATA_KEY: &str = "xai.served_tier";

/// Read `response.usage.context_details.{input_tokens, output_tokens}` from the parsed terminal-event JSON and return their sum.
/// Returns `None` if either field is missing or out of `u32` range.
fn extract_context_total(value: &serde_json::Value) -> Option<u32> {
    let cd = value.pointer("/response/usage/context_details")?;
    let i = u32::try_from(cd.get("input_tokens")?.as_u64()?).ok()?;
    let o = u32::try_from(cd.get("output_tokens")?.as_u64()?).ok()?;
    Some(i.saturating_add(o))
}

/// Splice the raw-JSON hosted-tool entries for `web_search` and `x_search` into a serialized Responses request body's `tools` array.
/// `x_search` has no `rs::Tool` variant, and `web_search`'s typed filters cannot carry `excluded_domains`, so both travel as raw JSON.
/// Neither may also be emitted as a typed `rs::Tool`; the API rejects the duplicate.
fn splice_extra_tool_entries(
    request_body: &mut serde_json::Value,
    entries: Vec<serde_json::Value>,
) {
    if entries.is_empty() {
        return;
    }
    if let Some(tools) = request_body.get_mut("tools").and_then(|v| v.as_array_mut()) {
        tools.extend(entries);
    } else {
        if let Some(obj) = request_body.as_object_mut() {
            obj.insert("tools".to_owned(), serde_json::Value::Array(entries));
        }
    }
}

/// Parse `Retry-After` as integer seconds, capped at 120; HTTP-dates yield `None`.
fn extract_retry_after(headers: &xai_grok_net::header::HeaderMap) -> Option<u64> {
    let retry_after = headers
        .get(xai_grok_net::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    // A token bucket answers a breach with the WHOLE window
    // ("Retry-After: 60" on a per-minute limit), while its own reset header
    // says when this caller's tokens come back. Take whichever is sooner.
    let bucket_reset = headers
        .iter()
        .filter(|(name, _)| {
            let name = name.as_str();
            name.starts_with("x-ratelimit-reset-") && name.contains("tokens")
        })
        .filter_map(|(_, value)| parse_reset_seconds(value.to_str().ok()?))
        .min();

    match (retry_after, bucket_reset) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (one, None) | (None, one) => one,
    }
    .map(|s| s.min(120))
}

/// Seconds from a rate-limit reset header, which is written as a bare number
/// or with a unit. A value with no `u64` second count is `None`: the same
/// unusable answer the parser already gives for a non-finite or negative
/// one. The caller uses its own backoff rather than a wait this header did
/// not state.
fn parse_reset_seconds(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let digits = raw.strip_suffix('s').unwrap_or(raw).trim();
    let secs = digits.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let whole = secs.ceil();
    const U64_SECONDS_BOUND: f64 = 18_446_744_073_709_551_616.0;
    if whole >= U64_SECONDS_BOUND {
        tracing::error!(
            header = %raw,
            seconds = whole,
            "rate-limit reset header has no u64 second count; ignoring it"
        );
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let seconds = whole as u64;
    Some(seconds)
}

fn extract_should_retry(headers: &xai_grok_net::header::HeaderMap) -> Option<bool> {
    headers
        .get("x-should-retry")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            if s.eq_ignore_ascii_case("true") {
                Some(true)
            } else if s.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None // unknown value, treat as absent
            }
        })
}

fn extract_model_metadata(
    headers: &xai_grok_net::header::HeaderMap,
) -> Option<ResponseModelMetadata> {
    let context_window = headers
        .get("x-grok-context-window")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let max_completion_tokens = headers
        .get("x-grok-max-completion-tokens")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u32>().ok());

    let models_etag = headers
        .get("x-models-etag")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    if context_window.is_some() || max_completion_tokens.is_some() || models_etag.is_some() {
        Some(ResponseModelMetadata {
            context_window,
            max_completion_tokens,
            models_etag,
            transport: None,
        })
    } else {
        None
    }
}

/// Wrapper for streaming chat completion requests that adds `stream` and `stream_options` without modifying the original `ChatCompletionRequest`.
#[derive(Serialize)]
struct StreamingChatRequest<'a> {
    #[serde(flatten)]
    inner: &'a ChatCompletionRequest,
    stream: bool,
    stream_options: StreamOptions,
}

/// A request body with the fields that ask for a priority.
#[derive(Serialize)]
struct WithPriority<'a, T: Serialize + ?Sized> {
    #[serde(flatten)]
    inner: &'a T,
    #[serde(flatten)]
    priority: PriorityFields,
}

/// Add `beta` to the `anthropic-beta` list that the request already has.
fn with_anthropic_beta(mut request: HttpRequest, beta: Option<&'static str>) -> HttpRequest {
    const NAME: HeaderName = HeaderName::from_static("anthropic-beta");
    let Some(beta) = beta else {
        return request;
    };
    let configured = request
        .headers
        .remove(NAME)
        .and_then(|value| value.to_str().map(str::to_owned).ok())
        .filter(|list| !list.trim().is_empty());
    let list = match configured {
        Some(list) if list.split(',').any(|item| item.trim() == beta) => list,
        Some(list) => format!("{list},{beta}"),
        None => beta.to_owned(),
    };
    request.header(NAME, list)
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

fn append_response_includes(body: &mut serde_json::Value, extra_includes: &[String]) {
    if extra_includes.is_empty() {
        return;
    }
    let Some(body) = body.as_object_mut() else {
        return;
    };
    let include = body.entry("include").or_insert(serde_json::Value::Null);
    if include.is_null() {
        *include = serde_json::Value::Array(Vec::new());
    }
    let Some(include) = include.as_array_mut() else {
        return;
    };
    for value in extra_includes {
        if !include
            .iter()
            .any(|existing| existing.as_str() == Some(value.as_str()))
        {
            include.push(serde_json::Value::String(value.clone()));
        }
    }
}

/// Resolve `env_http_headers` (`header -> env var`) into `headers` via `getenv`, trimming values. An unset, blank or invalid entry sends no header and logs its name.
fn apply_env_http_headers(
    env_http_headers: &IndexMap<String, String>,
    getenv: impl Fn(&str) -> Option<String>,
    headers: &mut HeaderMap,
) {
    for (key, env_var) in env_http_headers {
        let value = getenv(env_var).unwrap_or_default();
        let value = value.trim();
        if value.is_empty() {
            tracing::warn!(
                header = %key,
                env_var = %env_var,
                "env_http_headers variable is unset or blank; the header is not sent"
            );
            continue;
        }
        let (Ok(name), Ok(header_value)) = (
            HeaderName::try_from(key.as_str()),
            HeaderValue::from_str(value),
        ) else {
            tracing::warn!(
                header = %key,
                env_var = %env_var,
                "skipping env_http_header with an invalid header name or value"
            );
            continue;
        };
        headers.insert(name, header_value);
    }
}

/// HTTP client for sampling. Cheap to clone.
/// Carries an `Arc`-backed `HttpClient` and the default headers/request-defaults computed from a [`SamplerConfig`] at construction time.
#[derive(Clone)]
pub struct SamplingClient {
    http: HttpClient,
    /// Headers sent on every request. No credential header is here.
    default_headers: HeaderMap,
    /// The configured key, sent as `Auth::ApiKey` when no `bearer_resolver` is set.
    api_key: Option<String>,
    /// Credential-named headers from `extra_headers` and `env_http_headers`, sent as `Auth::Configured`.
    configured_credentials: HeaderMap,
    base_url: String,
    /// Extra top-level body fields merged into every request this client sends; see [`SamplerConfig::extra_body`].
    extra_body: serde_json::Map<String, serde_json::Value>,
    defaults: ClientDefaults,
    /// Optional 401-attribution hook.
    /// The shell wires this to emit a structured event at every UNAUTHORIZED arm so 401s can be bucketed by stale-snapshot vs. live-token-rejected.
    /// `None` for sampler-only callers and tests.
    attribution_callback: Option<crate::attribution::SharedAttributionCallback>,
    /// Receives the usage of every request this client sends.
    usage_sink: Option<crate::usage_sink::SharedUsageSink>,
    /// Per-request bearer override. See `SamplerConfig::bearer_resolver`.
    bearer_resolver: Option<crate::config::SharedBearerResolver>,
    /// Per-request header injection (OTel traceparent).
    header_injector: Option<crate::config::SharedHeaderInjector>,
    /// The credential every request carries in place of the configured one. See [`Self::with_request_auth`].
    auth_override: Option<Auth>,
    /// See [`SamplerConfig::request_lane`].
    request_lane: Option<RequestLane>,
    /// Endpoint URL builder, resolved once from `base_url` and `query_params`.
    endpoint: EndpointTemplate,
    first_use_noted: Arc<AtomicBool>,
}

impl std::fmt::Debug for SamplingClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SamplingClient")
            .field("base_url", &self.base_url)
            .field("defaults", &self.defaults)
            .field(
                "has_attribution_callback",
                &self.attribution_callback.is_some(),
            )
            .field("has_bearer_resolver", &self.bearer_resolver.is_some())
            .field("has_usage_sink", &self.usage_sink.is_some())
            .finish()
    }
}

#[derive(Clone, Debug, Default)]
struct ClientDefaults {
    model: String,
    /// What the provider's proxy chain puts before a model id on the wire.
    route_model_prefix: String,
    max_completion_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
    /// The window `max_completion_tokens` shares with the prompt. `0` means unknown, which claims nothing about either.
    context_window: u64,
    api_backend: ApiBackend,
    auth_scheme: AuthScheme,
    request_compression: RequestCompression,
    stream_tool_calls: bool,
    reasoning_summary: Option<xai_grok_sampling_types::ReasoningSummary>,
    extra_response_includes: Vec<String>,
    doom_loop_recovery: Option<xai_grok_sampling_types::DoomLoopRecoveryPolicy>,
    /// Per-model message-schema profile.
    chat_message_profile: xai_grok_sampling_types::ChatMessageProfile,
}

/// The refusal for a model with no URL. No default URL exists to fall back to.
pub const MISSING_BASE_URL: &str = "This model has no URL, so no request was sent. \
     Set base_url in its `models.definitions.<id>` block, or on the `models.providers.<id>` block it names.";

/// Endpoint URL builder, resolved once at client construction so each request only appends its path.
#[derive(Clone, Debug)]
enum EndpointTemplate {
    /// No query params and no query on the base URL (or an unparseable base): append the path to the base verbatim.
    Plain(String),
    /// Query params configured: `{prefix}/{path}{suffix}`.
    /// `suffix` starts with `?` and folds any base-URL params; a configured key wins over the same key in `base_url`.
    /// Pairs are percent-encoded with no duplicates.
    WithQuery { prefix: String, suffix: String },
}

impl EndpointTemplate {
    fn new(base_url: &str, query_params: &IndexMap<String, String>) -> Self {
        let base = base_url.trim_end_matches('/').to_string();
        // The fast path is safe only when there is nothing to fold: no configured params and no query already on the base
        // A base query would otherwise land before the appended path
        if query_params.is_empty() && !base.contains('?') {
            return Self::Plain(base);
        }
        let mut url = match xai_grok_net::Url::parse(&base) {
            Ok(url) => url,
            Err(error) => {
                tracing::warn!(
                    url = %base,
                    %error,
                    "failed to parse base URL for endpoint; sending without folded query"
                );
                return Self::Plain(base);
            }
        };
        let overridden: std::collections::HashSet<&str> =
            query_params.keys().map(String::as_str).collect();
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !overridden.contains(k.as_ref()))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let prefix = {
            let mut prefix_url = url.clone();
            prefix_url.set_query(None);
            prefix_url.as_str().trim_end_matches('/').to_string()
        };
        {
            let mut pairs = url.query_pairs_mut();
            pairs.clear();
            for (key, value) in &kept {
                pairs.append_pair(key, value);
            }
            for (key, value) in query_params {
                pairs.append_pair(key, value);
            }
        }
        let suffix = url.query().map(|q| format!("?{q}")).unwrap_or_default();
        Self::WithQuery { prefix, suffix }
    }

    fn url_for_path(&self, path: &str) -> String {
        let path = path.trim_start_matches('/');
        match self {
            Self::Plain(base) => format!("{base}/{path}"),
            Self::WithQuery { prefix, suffix } => format!("{prefix}/{path}{suffix}"),
        }
    }
}

// =============================================================================
// User-Agent helpers
// =============================================================================

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlatformInfo {
    os: String,
    arch: String,
}

impl PlatformInfo {
    fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "macos",
            "windows" => "windows",
            other => other,
        }
        .to_string();

        let arch = match std::env::consts::ARCH {
            "arm64" => "aarch64",
            "x86_64" => "x86_64",
            other => other,
        }
        .to_string();

        Self { os, arch }
    }
}

fn agent_version() -> String {
    xai_grok_version::version().to_string()
}

/// Render a User-Agent string for the given origin client.
/// Mirrors the shell's `user_agent_string_for` but uses sampler-local constants.
/// The session typically owns the canonical User-Agent rendering for process-wide HTTP clients.
pub fn user_agent_string_for(origin: &OriginClientInfo) -> String {
    let agent_version = agent_version();
    let platform = PlatformInfo::current();

    if origin.product == AGENT_PRODUCT && origin.version.as_deref() == Some(agent_version.as_str())
    {
        return format!(
            "{}/{} ({}; {})",
            AGENT_PRODUCT, agent_version, platform.os, platform.arch
        );
    }

    match origin.version.as_deref() {
        Some(origin_version) => format!(
            "{}/{} {}/{} ({}; {})",
            origin.product,
            origin_version,
            AGENT_PRODUCT,
            agent_version,
            platform.os,
            platform.arch
        ),
        None => format!(
            "{} {}/{} ({}; {})",
            origin.product, AGENT_PRODUCT, agent_version, platform.os, platform.arch
        ),
    }
}

/// A request builder coupled to the credential state it was built with, so a 401 arm cannot classify from anything but the build-time capture.
/// The wire default (`SentCredential::Unknown`, which charges the retry budget) stays the fail-closed one.
/// Only an explicit `sent_bearer: None` (a send the builder provably stamped no credential onto) reaches the uncharged lane via [`auth_rejected`].
struct SentRequest {
    builder: HttpRequest,
    /// Tail fragment of the credential the request carries (`None` means no credential).
    sent_bearer: Option<String>,
}

/// The one way a 401 becomes a `SamplingError::Auth` with a wire-derived credential classification: from the fragment its [`SentRequest`] captured.
fn auth_rejected(message: String, sent_bearer: Option<&str>) -> SamplingError {
    SamplingError::Auth {
        message,
        credential: SentCredential::from_sent_fragment(sent_bearer),
    }
}

// =============================================================================
// SamplingClient
// =============================================================================

impl SamplingClient {
    /// The same client on the shared HTTP/1.1 transport, which never pools.
    pub fn with_http1(&self) -> Result<Self> {
        let mut client = self.clone();
        client.http = crate::shared_http::client_http1().map_err(SamplingError::Http)?;
        Ok(client)
    }

    /// Uses an identity-specific client for configured mTLS; otherwise grabs the process-wide shared client.
    /// This does not perform any network I/O.
    pub fn new(mut config: SamplerConfig) -> Result<Self> {
        if config.base_url.trim().is_empty() {
            return Err(SamplingError::InvalidConfiguration(MISSING_BASE_URL));
        }
        // From here on `base_url` is the first hop that is on, not the provider.
        let route_model_prefix =
            crate::provider_route::apply(&mut config).map_err(SamplingError::EndpointNotAllowed)?;
        xai_grok_extra_ca::endpoint_allowlist::check(&config.base_url)
            .map_err(|refusal| SamplingError::EndpointNotAllowed(refusal.to_string()))?;
        let api_backend = crate::backend_detect::effective_api_backend(&config);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        // The key is sent as an `Auth`; check here that it is a valid header value.
        if let Some(ref api_key) = config.api_key {
            match config.auth_scheme {
                AuthScheme::XApiKey => {
                    HeaderValue::from_str(api_key).map_err(|_| {
                        tracing::debug!(
                            "Invalid api_key: cannot be converted to a valid HTTP header"
                        );
                        SamplingError::auth_unknown(
                            "Invalid api_key: cannot be converted to a valid HTTP header",
                        )
                    })?;
                }
                AuthScheme::Bearer => {
                    HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(|_| {
                        tracing::debug!(
                            "Invalid api_key: cannot be converted to a valid HTTP Authorization header"
                        );
                        SamplingError::auth_unknown(
                            "Invalid api_key: cannot be converted to a valid HTTP Authorization header",
                        )
                    })?;
                }
                AuthScheme::None => {}
            }
        }

        // Apply all extra headers verbatim
        // This is the single injection point for proxy-auth headers and any other URL- or environment-specific headers the session decides to set
        for (key, value) in &config.extra_headers {
            let header_name = HeaderName::try_from(key.as_str())
                .map_err(|_| SamplingError::InvalidConfiguration("Invalid extra header name"))?;
            let header_value = HeaderValue::from_str(value)
                .map_err(|_| SamplingError::InvalidConfiguration("Invalid extra header value"))?;
            headers.insert(header_name, header_value);
        }

        // Resolve here, not into `extra_headers`, so an env-sourced secret stays out of persisted state
        apply_env_http_headers(
            &config.env_http_headers,
            crate::env_source::var,
            &mut headers,
        );

        // A credential the user wrote in a header goes out as `Auth::Configured`.
        let mut configured_credentials = HeaderMap::new();
        let credential_names: Vec<HeaderName> = headers
            .keys()
            .filter(|name| is_credential_header(name))
            .cloned()
            .collect();
        for name in credential_names {
            for value in headers.get_all(&name) {
                configured_credentials.append(name.clone(), value.clone());
            }
            headers.remove(&name);
        }

        // Add x-grok-client-version header for version gating at the proxy.
        if let Some(client_version) = config.client_version.as_ref()
            && let Ok(header_value) = HeaderValue::from_str(client_version)
        {
            headers.insert(
                HeaderName::from_static("x-grok-client-version"),
                header_value,
            );
        }

        if let Some(deployment_id) = config.deployment_id.as_ref()
            && let Ok(header_value) = HeaderValue::from_str(deployment_id)
        {
            headers.insert(
                HeaderName::from_static("x-grok-deployment-id"),
                header_value,
            );
        }

        if let Some(user_id) = config.user_id.as_ref()
            && let Ok(header_value) = HeaderValue::from_str(user_id)
        {
            headers.insert(HeaderName::from_static("x-grok-user-id"), header_value);
        }

        if let Some(conversation_group_id) = config.conversation_group_id.as_ref()
            && let Ok(header_value) = HeaderValue::from_str(conversation_group_id.as_ref())
        {
            headers.insert(
                HeaderName::from_static("x-grok-conv-group-id"),
                header_value,
            );
        }

        {
            let client_id = config
                .client_identifier
                .clone()
                .unwrap_or_else(|| DEFAULT_CLIENT_IDENTIFIER.to_string());
            if let Ok(header_value) = HeaderValue::from_str(&client_id) {
                headers.insert(
                    HeaderName::from_static("x-grok-client-identifier"),
                    header_value,
                );
            }
        }

        // Always set User-Agent: per-session origin if available, else fallback.
        {
            let ua_string = match config.origin_client.as_ref() {
                Some(origin) => user_agent_string_for(origin),
                None => user_agent_string_for(&OriginClientInfo {
                    product: AGENT_PRODUCT.to_string(),
                    version: Some(agent_version()),
                }),
            };
            if let Ok(v) = HeaderValue::from_str(&ua_string) {
                headers.insert(USER_AGENT, v);
            }
        }

        if config.force_http1 {
            tracing::info!("Using HTTP/1.1 for sampling client (force_http1=true)");
        }
        let http = if let Some(cert_dir) = config.mtls_cert_dir.as_deref() {
            crate::shared_http::mtls_client(cert_dir, config.force_http1)?
        } else if config.force_http1 {
            crate::shared_http::client_http1().map_err(SamplingError::Http)?
        } else {
            crate::shared_http::client().map_err(SamplingError::Http)?
        };

        tracing::info!(
            target: crate::sampling_log::TARGET,
            event = "client_new",
            base_url = %config.base_url,
            model = %config.model,
            api_backend = ?config.api_backend,
            auth_scheme = ?config.auth_scheme,
            request_compression = ?config.request_compression,
            // "unset" (not "none"): `ReasoningEffort::None` is a real wire value; logging the absent Option as "none" looked like we were sending it
            reasoning_effort = config.reasoning_effort.map_or("unset", |e| e.into()),
            has_api_key = config.api_key.is_some(),
            has_bearer_resolver = config.bearer_resolver.is_some(),
            has_configured_credential_header = !configured_credentials.is_empty(),
            header_names = ?headers
                .keys()
                .chain(configured_credentials.keys())
                .map(HeaderName::as_str)
                .collect::<Vec<_>>(),
        );

        let defaults = ClientDefaults {
            model: config.model,
            route_model_prefix,
            max_completion_tokens: config.max_completion_tokens,
            temperature: config.temperature,
            top_p: config.top_p,
            context_window: config.context_window,
            api_backend,
            auth_scheme: config.auth_scheme,
            request_compression: config.request_compression,
            stream_tool_calls: config.stream_tool_calls,
            reasoning_summary: config.reasoning_summary,
            extra_response_includes: config.extra_response_includes,
            doom_loop_recovery: config.doom_loop_recovery,
            chat_message_profile: config.chat_message_profile,
        };

        // Ollama's native paths are siblings of the OpenAI-compatible
        // endpoint at the host root, not children of it.
        let endpoint_base = if defaults.api_backend == ApiBackend::Ollama {
            native_host_root(&config.base_url)
        } else {
            config.base_url.clone()
        };
        let endpoint = EndpointTemplate::new(&endpoint_base, &config.query_params);

        Ok(Self {
            http,
            default_headers: headers,
            api_key: config.api_key,
            configured_credentials,
            base_url: config.base_url,
            extra_body: config.extra_body,
            defaults,
            attribution_callback: config.attribution_callback,
            usage_sink: config.usage_sink,
            bearer_resolver: config.bearer_resolver,
            header_injector: config.header_injector,
            auth_override: None,
            request_lane: config.request_lane,
            endpoint,
            first_use_noted: Arc::new(AtomicBool::new(false)),
        })
    }

    /// The same client with `auth` as the credential of every request.
    pub fn with_request_auth(mut self, auth: Auth) -> Self {
        self.auth_override = Some(auth);
        self
    }

    pub fn api_backend(&self) -> ApiBackend {
        self.defaults.api_backend.clone()
    }

    /// The same client with `sink` as the receiver of every call's usage.
    pub fn with_usage_sink(mut self, sink: crate::usage_sink::SharedUsageSink) -> Self {
        self.usage_sink = Some(sink);
        self
    }

    /// The same client with its conversation requests at the priority of `lane`.
    pub fn with_request_lane(mut self, lane: RequestLane) -> Self {
        self.request_lane = Some(lane);
        self
    }

    pub fn request_lane(&self) -> Option<RequestLane> {
        self.request_lane
    }

    /// The priority to ask for. A tier that `extra_body` names wins over the setting.
    fn asked_priority(&self) -> RequestPriority {
        let in_extra_body = ["service_tier", "speed"]
            .iter()
            .any(|key| self.extra_body.contains_key(*key));
        // Ollama's native API has no tiers.
        if in_extra_body || self.defaults.api_backend == ApiBackend::Ollama {
            return RequestPriority::Auto;
        }
        self.request_lane
            .map(crate::request_priority::request_priority)
            .unwrap_or_default()
    }

    /// Whether this client reports its usage to a sink.
    pub fn has_usage_sink(&self) -> bool {
        self.usage_sink.is_some()
    }

    /// The id `model` goes out under: the provider chain's gateway prefix, then the model's own id.
    fn wire_model(&self, model: String) -> String {
        crate::provider_route::wire_model(&self.defaults.route_model_prefix, model)
    }

    /// The meter for one request to `model`, or the client's model when `model` is empty.
    fn meter(&self, model: Option<&str>) -> crate::usage_sink::CallMeter {
        let model = model
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.defaults.model)
            .to_owned();
        crate::usage_sink::CallMeter::new(self.usage_sink.clone(), model)
    }

    /// Give the bearer resolver its pre-send hook before [`Self::post`] reads it.
    /// Awaited separately because `post` is sync (its callers hand the builder straight to `send()`).
    async fn prepare_bearer(&self) {
        if let Some(resolver) = &self.bearer_resolver {
            resolver.prepare_for_send().await;
        }
    }

    /// The credential tail is captured at build time — see [`SentRequest`] for
    /// why a record-time re-read would race the recovery a 401 triggers.
    fn post(&self, url: impl Into<String>) -> SentRequest {
        if !self.first_use_noted.load(Ordering::Relaxed)
            && !self.first_use_noted.swap(true, Ordering::Relaxed)
        {
            crate::prewarm::note_first_sampling_use(&self.base_url);
        }
        let mut headers = self.default_headers.clone();
        let auth = self.request_auth();
        // Presence only: this fork never logs a credential, not even a
        // prefix of one. `Auth`'s Debug prints only its kind.
        tracing::info!(
            target: crate::sampling_log::TARGET,
            event = "client_post",
            base_url = %self.base_url,
            model = %self.defaults.model,
            api_backend = ?self.defaults.api_backend,
            auth_scheme = ?self.defaults.auth_scheme,
            has_bearer_resolver = self.bearer_resolver.is_some(),
            credential = ?auth,
        );
        let sent_bearer = Self::sent_fragment(&auth, &self.defaults.auth_scheme);
        if let Some(injector) = &self.header_injector {
            injector.inject(&mut headers);
        }
        SentRequest {
            builder: HttpRequest {
                url: url.into(),
                auth,
                headers,
                body: None,
                invalid_header: None,
                delta: None,
                plain_len: None,
            },
            sent_bearer,
        }
    }

    /// The credential the next request carries, read at send time. With a
    /// `bearer_resolver`, the live xAI session is the only credential.
    fn request_auth(&self) -> Auth {
        if let Some(auth) = &self.auth_override {
            return auth.clone();
        }
        if self.bearer_resolver.is_some() || self.configured_credentials.is_empty() {
            return self.key_auth();
        }
        Auth::Configured(self.configured_credentials.clone())
    }

    /// The key credential, without configured headers.
    fn key_auth(&self) -> Auth {
        let scheme = match self.defaults.auth_scheme {
            AuthScheme::None => return Auth::None,
            AuthScheme::Bearer => KeyScheme::Bearer,
            AuthScheme::XApiKey => KeyScheme::XApiKey,
        };
        if let Some(resolver) = &self.bearer_resolver {
            // Sole auth source: without a live bearer, send no credential rather than a stale seed key.
            return resolver
                .current_bearer()
                .map_or(Auth::None, Auth::XaiSession);
        }
        self.api_key
            .clone()
            .map_or(Auth::None, |key| Auth::ApiKey { key, scheme })
    }

    /// Tail fragment of the credential `auth` sends.
    fn sent_fragment(auth: &Auth, scheme: &AuthScheme) -> Option<String> {
        match auth {
            Auth::XaiSession(token) | Auth::ApiKey { key: token, .. } => {
                Some(bearer_suffix(token).to_string())
            }
            Auth::Configured(headers) => Self::sent_fragment_from_headers(headers, scheme),
            Auth::None | Auth::Source { .. } => None,
        }
    }

    /// Must run before the span gets its first child, which starts it and freezes its parent.
    fn adopt_traceparent(&self, span: &tracing::Span, traceparent: Option<&str>) {
        if let Some(injector) = &self.header_injector
            && let Some(traceparent) = traceparent
            && !span.is_disabled()
        {
            injector.set_span_parent(span, traceparent);
        }
    }

    /// Tail fragment of the credential in `headers`: `x-api-key` (Messages-API scheme) or `Authorization`.
    /// The fragment length is [`crate::attribution::BEARER_SUFFIX_LEN`].
    fn sent_fragment_from_headers(headers: &HeaderMap, scheme: &AuthScheme) -> Option<String> {
        let raw = match scheme {
            AuthScheme::XApiKey => headers.get(X_API_KEY).and_then(|v| v.to_str().ok()),
            AuthScheme::Bearer => headers
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer ")),
            AuthScheme::None => None,
        };
        raw.map(|s| bearer_suffix(s).to_string())
    }

    /// Best-effort *build-time* view of what the next request would carry (resolver-authoritative).
    /// For request-start diagnostics ([`Self::auth_info`]) only.
    /// 401 attribution must use the fragment captured by [`Self::post`], which cannot race a recovery.
    fn current_sent_bearer_suffix(&self) -> Option<String> {
        // A resolver stays wired when the endpoint opts out of auth; its
        // bearer is not what goes on the wire.
        if self.defaults.auth_scheme == AuthScheme::None {
            return None;
        }
        Self::sent_fragment(&self.request_auth(), &self.defaults.auth_scheme)
    }

    /// Invoke the optional 401 attribution callback for one logical 401 response.
    /// The emit happens at the lowest layer that saw the status, so higher layers that react to a 401 must not emit a duplicate event.
    /// `sent_suffix` is the fragment [`Self::post`] captured for the rejected request.
    fn record_401_attribution(
        &self,
        consumer: crate::attribution::SamplingConsumer,
        sent_suffix: Option<&str>,
    ) {
        if let Some(cb) = self.attribution_callback.as_ref() {
            cb.record_401(consumer, sent_suffix);
        }
    }

    pub fn auth_info(&self) -> crate::sampling_log::AuthInfo {
        let auth_prefix = self.current_sent_bearer_suffix();
        let auth_type = match (&self.defaults.auth_scheme, &auth_prefix) {
            (AuthScheme::XApiKey, Some(_)) => "x-api-key",
            (AuthScheme::Bearer, Some(_)) => "bearer",
            (AuthScheme::None, _) => "none",
            (_, None) => "none",
        };
        crate::sampling_log::AuthInfo {
            auth_type,
            auth_prefix,
        }
    }

    fn is_sensitive_header(name: &str) -> bool {
        let lower = name.to_lowercase();
        lower.contains("authorization")
            || lower.contains("api-key")
            || lower.contains("apikey")
            || lower.contains("token")
            || lower.contains("secret")
    }

    /// Short lossy body snippet for error logs (never user-facing).
    fn body_preview(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).chars().take(500).collect()
    }

    /// Log all headers from a request at debug level (redacting sensitive values).
    fn log_request_headers(request: &HttpRequest, endpoint_name: &str) {
        for (name, value) in request.headers().iter() {
            let value_str = if Self::is_sensitive_header(name.as_str()) {
                "[REDACTED]"
            } else {
                value.to_str().unwrap_or("[non-utf8]")
            };
            tracing::debug!(
                header_name = %name,
                header_value = %value_str,
                "Request header ({})",
                endpoint_name
            );
        }
    }

    fn endpoint(&self, path: &str) -> String {
        self.endpoint.url_for_path(path)
    }

    fn apply_defaults(&self, mut request: ChatCompletionRequest) -> Result<ChatCompletionRequest> {
        if request.model.is_none() {
            request.model = Some(self.defaults.model.clone());
        }
        request.model = request.model.map(|model| self.wire_model(model));

        if request.max_tokens.is_none() {
            request.max_tokens = self.defaults.max_completion_tokens;
        }

        if request.temperature.is_none() {
            request.temperature = self.defaults.temperature;
        }

        if request.top_p.is_none() {
            request.top_p = self.defaults.top_p;
        }

        Ok(request)
    }

    /// `sent_bearer` is the fragment [`Self::post`] captured for the request that produced `response` (401 attribution).
    async fn handle_response(
        &self,
        response: xai_grok_net::Response,
        sent_bearer: Option<&str>,
    ) -> Result<ChatCompletionResponse> {
        let status = response.status();
        let request_url = response.url().to_string();
        let model_metadata = extract_model_metadata(response.headers());
        let retry_after_secs = extract_retry_after(response.headers());
        let should_retry = extract_should_retry(response.headers());
        let bytes = read_body(response, status).await?;

        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::ChatCompletions,
                    sent_bearer,
                );
                let server_message = user_facing_api_error_message(status, bytes.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401): {server_message}"),
                    sent_bearer,
                ));
            }
            let message = api_error_message_for_endpoint(status, bytes.as_ref(), &request_url);
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let completion = serde_json::from_slice::<ChatCompletionResponse>(&bytes).map_err(|e| {
            let raw_body = String::from_utf8_lossy(&bytes);
            tracing::error!(
                error = %e,
                raw_body = %raw_body,
                "Failed to deserialize ChatCompletionResponse"
            );
            SamplingError::Serialization(e)
        })?;
        Ok(completion)
    }

    // =========================================================================
    // Chat Completions API
    // =========================================================================

    pub async fn chat_completion(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<ChatCompletionResponse> {
        let payload = self.apply_defaults(request)?;
        let _slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(payload.model.as_deref());
        let x_grok_conv_id = &payload.x_grok_conv_id.clone().unwrap_or_default();
        let x_grok_req_id = &payload.x_grok_req_id.clone().unwrap_or_default();
        let model_id = payload.model.clone().unwrap_or_default();

        let request_region = crate::span_timing::Region::from_span(tracing::info_span!(
            "sampling.nonstream_request",
            model = %model_id,
            status_code = tracing::field::Empty,
            success = tracing::field::Empty,
        ));

        tracing::debug!(
            base_url = %self.base_url,
            model_id = %model_id,
            "Sending chat completion request"
        );

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: payload.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: payload.x_grok_turn_idx.as_deref(),
            transient_retry: payload.x_grok_transient_retry.as_deref(),
            agent_id: payload.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: payload.x_grok_deployment_id.as_deref(),
            user_id: payload.x_grok_user_id.as_deref(),
        };
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("chat/completions"));
        let http_request = grok_headers.apply(builder);
        let built_request = if xai_grok_sampling_types::gemini_thinking::is_gemini_model(&model_id)
        {
            let mut body = serde_json::to_value(&payload).map_err(SamplingError::Serialization)?;
            xai_grok_sampling_types::gemini_thinking::fill_thought_signatures(&mut body);
            self.build_json_request(http_request, &body).await?
        } else {
            self.build_json_request(http_request, &payload).await?
        };
        let response = self.send(built_request).await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        request_region
            .span()
            .record("status_code", status.as_u16() as i64);
        request_region.span().record("success", status.is_success());

        let completion = self
            .handle_response(response, sent_bearer.as_deref())
            .await?;
        meter.observe_chat_response(&completion);
        meter.finish();
        Ok(completion)
    }

    /// Serialize `payload` onto `builder` the way `RequestBuilder::json` does
    /// (a caller-set `Content-Type` wins), zstd-compressing large bodies when
    /// the shell marked this endpoint as accepting it.
    async fn build_json_request<T: Serialize + ?Sized>(
        &self,
        builder: HttpRequest,
        payload: &T,
    ) -> Result<HttpRequest> {
        let priority = crate::request_priority::sending()
            .map(|priority| priority.sent.wire_fields(&self.defaults.api_backend))
            .unwrap_or_default();
        let built = if priority == PriorityFields::default() {
            builder.json(payload)
        } else {
            with_anthropic_beta(builder, priority.anthropic_beta).json(&WithPriority {
                inner: payload,
                priority,
            })
        };
        let mut request = built.inspect_err(|e| {
            tracing::error!("Failed to serialize request body: {}", e);
        })?;
        let Some(json) = request.body.take() else {
            return Ok(request);
        };
        if !should_compress(self.defaults.request_compression, &request.url, json.len()) {
            request.body = Some(json);
            return Ok(request);
        }
        request.plain_len = Some(json.len());
        if !delta_capable(&request.url) {
            request.body = Some(match compress_body(&json).await {
                Some(compressed) => {
                    request
                        .headers
                        .insert(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
                    compressed
                }
                None => json,
            });
            return Ok(request);
        }

        let plain: Arc<[u8]> = Arc::from(json);
        let base = pick_delta_base(&request.url, &plain);
        let mut against_base = false;
        let mut body = None;
        if let Some(base) = &base {
            body = compress_body_against(plain.clone(), base.body.clone()).await;
            against_base = body.is_some();
        }
        if body.is_none() {
            body = compress_body(&plain).await;
        }
        let Some(body) = body else {
            request.body = Some(plain.to_vec());
            return Ok(request);
        };
        request
            .headers
            .insert(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
        request
            .headers
            .insert(DELTA_HEADER, HeaderValue::from_static(DELTA_VALUE));
        if let Some(base) = base.filter(|_| against_base)
            && let Ok(value) = HeaderValue::from_str(&base.hash)
        {
            request.headers.insert(BASE_HEADER, value);
        }
        request.body = Some(body);
        request.delta = Some(DeltaPlan {
            url: request.url.clone(),
            plain,
            against_base,
        });
        Ok(request)
    }

    /// Send `request`. A body the relay accepted becomes the next base.
    async fn send_net(
        &self,
        mut request: HttpRequest,
    ) -> Result<(xai_grok_net::Response, SentBody)> {
        let plan = request.delta.take();
        let mut sent = SentBody::of(&request);
        let resend = plan.as_ref().filter(|plan| plan.against_base).map(|_| {
            (
                request.url.clone(),
                request.auth.clone(),
                request.headers.clone(),
            )
        });
        let response = self.net_request(request)?.send().await?;
        note_response_headers(response.url().as_str(), response.headers());
        let base_missing = response.status() == xai_grok_net::StatusCode::CONFLICT
            && response.headers().contains_key(BASE_MISSING_HEADER);
        let response = match (resend, &plan) {
            (Some((url, auth, mut headers)), Some(plan)) if base_missing => {
                tracing::info!(url = %plan.url, "delta relay lost the base; resending the full body");
                headers.remove(BASE_HEADER);
                let body = match compress_body(&plan.plain).await {
                    Some(compressed) => compressed,
                    None => {
                        headers.remove(CONTENT_ENCODING);
                        plan.plain.to_vec()
                    }
                };
                let retry = HttpRequest {
                    url,
                    auth,
                    headers,
                    body: Some(body),
                    invalid_header: None,
                    delta: None,
                    plain_len: Some(plan.plain.len()),
                };
                sent = SentBody::of(&retry);
                let response = self.net_request(retry)?.send().await?;
                note_response_headers(response.url().as_str(), response.headers());
                response
            }
            _ => response,
        };
        if let Some(plan) = plan {
            remember_delta_base(plan.url, plan.plain);
        }
        Ok((response, sent))
    }

    /// Hand `request` to `xai-grok-net`, which writes its credential.
    fn net_request(&self, request: HttpRequest) -> Result<xai_grok_net::Request> {
        self.net_request_as(xai_grok_net::Method::POST, request)
    }

    fn net_request_as(
        &self,
        method: xai_grok_net::Method,
        request: HttpRequest,
    ) -> Result<xai_grok_net::Request> {
        if let Some(problem) = request.invalid_header {
            tracing::error!("Failed to build HTTP request: {problem}");
            return Err(SamplingError::InvalidConfiguration(problem));
        }
        let mut net = self
            .http
            .request(method, request.url, request.auth)
            .headers(request.headers);
        if let Some(body) = request.body {
            net = net.body(body);
        }
        Ok(net)
    }

    async fn send(&self, request: HttpRequest) -> Result<xai_grok_net::Response> {
        self.send_net(request)
            .await
            .map(|(response, _sent)| response)
            .inspect_err(|e| tracing::debug!("HTTP request failed: {}", e))
    }

    async fn execute_stream_request(
        &self,
        built_request: HttpRequest,
        span_timing: &mut StreamSpanTiming,
    ) -> Result<xai_grok_net::Response> {
        span_timing.record_request_build();
        let sent_at = std::time::Instant::now();
        let (response, sent) = self.send_net(built_request).await.inspect_err(|e| {
            tracing::debug!("HTTP request failed: {}", e);
            span_timing.record_transport_failure(&e.to_string());
        })?;
        span_timing.record_response_headers();
        let server_timing = xai_grok_sampling_types::parse_server_timing(
            response
                .headers()
                .get_all("server-timing")
                .iter()
                .filter_map(|value| value.to_str().ok()),
        );
        span_timing.set_transport(xai_grok_sampling_types::RequestTransport {
            encoding: sent.encoding,
            plain_bytes: sent.plain_bytes,
            wire_bytes: sent.wire_bytes,
            headers_ms: u64::try_from(sent_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            server_timing,
            priority: crate::request_priority::sending(),
        });
        Ok(response)
    }

    /// Start a streaming chat completion request. Returns a stream of typed chunks.
    pub async fn chat_completion_stream(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<(
        BoxStream<'static, Result<ChatCompletionChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        let slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(request.model.as_deref());
        meter.estimate_request(&request);
        let region = crate::span_timing::stream_span!(
            "http.chat_completion_stream",
            endpoint = %self.endpoint("chat/completions"),
            model_id = request.model.as_deref().unwrap_or(""),
        );
        self.adopt_traceparent(region.span(), request.traceparent.as_deref());
        let (chunks, metadata) = if region.span().is_disabled() {
            self.chat_completion_stream_inner(request, region).await?
        } else {
            let span = region.span().clone();
            self.chat_completion_stream_inner(request, region)
                .instrument(span)
                .await?
        };
        let chunks =
            crate::usage_sink::meter_stream(chunks, meter, crate::usage_sink::observe_chat_chunk);
        Ok((hold_slot(chunks, slot), metadata))
    }

    async fn chat_completion_stream_inner(
        &self,
        request: ChatCompletionRequest,
        region: crate::span_timing::Region,
    ) -> Result<(
        BoxStream<'static, Result<ChatCompletionChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        let mut span_timing = StreamSpanTiming::start(region);
        let payload = self.apply_defaults(request)?;
        let x_grok_conv_id = &payload.x_grok_conv_id.clone().unwrap_or_default();
        let x_grok_req_id = &payload.x_grok_req_id.clone().unwrap_or_default();
        let model_id = payload.model.clone().unwrap_or_default();

        // Wrap the request with streaming fields and serialize once.
        let streaming_request = StreamingChatRequest {
            inner: &payload,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
        };

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: payload.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: payload.x_grok_turn_idx.as_deref(),
            transient_retry: payload.x_grok_transient_retry.as_deref(),
            agent_id: payload.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: payload.x_grok_deployment_id.as_deref(),
            user_id: payload.x_grok_user_id.as_deref(),
        };
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("chat/completions"));
        let http_request = grok_headers
            .apply(builder)
            .header(ACCEPT, HeaderValue::from_static("text/event-stream"));
        // The typed request is closed, so a per-deployment field only this target understands.
        let is_gemini = xai_grok_sampling_types::gemini_thinking::is_gemini_model(&model_id);
        let mut gemini_thoughts = false;
        let built_request = if self.extra_body.is_empty() && !is_gemini {
            self.build_json_request(http_request, &streaming_request)
                .await?
        } else {
            let mut body =
                serde_json::to_value(&streaming_request).map_err(SamplingError::Serialization)?;
            xai_grok_sampling_types::merge_extra_body(&mut body, &self.extra_body);
            // After the merge, so a `thinking_config` from the config wins.
            gemini_thoughts = xai_grok_sampling_types::gemini_thinking::request_thoughts(
                &mut body,
                &self.endpoint("chat/completions"),
            );
            let filled =
                xai_grok_sampling_types::gemini_thinking::fill_thought_signatures(&mut body);
            if filled > 0 {
                tracing::debug!(filled, "tool calls sent with the skip thought signature");
            }
            self.build_json_request(http_request, &body).await?
        };

        tracing::debug!(
            url = %built_request.url(),
            method = %built_request.method(),
            "Sending chat/completions request"
        );
        Self::log_request_headers(&built_request, "chat/completions");
        let response = self
            .execute_stream_request(built_request, &mut span_timing)
            .await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        span_timing
            .span()
            .record(STATUS_CODE, status.as_u16() as i64);
        span_timing.span().record(SUCCESS, status.is_success());
        let model_metadata = span_timing.with_transport(extract_model_metadata(response.headers()));
        let retry_after_secs = extract_retry_after(response.headers());
        let should_retry = extract_should_retry(response.headers());
        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                span_timing.span().record(ERROR, "unauthorized (401)");
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::ChatCompletionsStream,
                    sent_bearer.as_deref(),
                );
                let endpoint = self.endpoint("chat/completions");
                let body = response.bytes().await.unwrap_or_default();
                let server_message = user_facing_api_error_message(status, body.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }

            let bytes = read_body(response, status).await?;
            let message = name_rejected_tools(
                api_error_message_for_endpoint(status, bytes.as_ref(), &request_url),
                payload
                    .tools
                    .iter()
                    .flatten()
                    .map(|t| t.function.name.as_str()),
            );
            span_timing.span().record(ERROR, message.as_str());
            tracing::error!(
                status = %status,
                error_message = %message,
                body_preview = %Self::body_preview(bytes.as_ref()),
                model_id = %model_id,
                "chat/completions API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        // Strip UTF-8 BOM if present: eventsource-stream 0.2.3 incorrectly slices BOM at byte 1 instead of 3.
        const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
        let mut is_first = true;
        let byte_stream = response.bytes_stream().map(move |result| {
            result.map(|bytes| {
                if is_first {
                    is_first = false;
                    if bytes.starts_with(UTF8_BOM) {
                        return bytes.slice(UTF8_BOM.len()..);
                    }
                }
                bytes
            })
        });

        let event_stream = byte_stream.eventsource();

        // Map SSE events into ChatCompletionChunk.
        // Uses `scan` so that `[DONE]` and transport errors both terminate the stream (`None`)
        // The first transport error is emitted to the consumer, then subsequent polls return `None`
        let chunks = event_stream
            .scan(false, |had_transport_error, event_res| {
                if *had_transport_error {
                    return std::future::ready(None);
                }
                let item = match event_res {
                    Ok(event) => {
                        let data = &event.data;
                        if data == "[DONE]" {
                            return std::future::ready(None);
                        }

                        tracing::info!(
                            target: crate::sampling_log::TARGET,
                            event = "sse_chunk",
                            backend = "chat_completions",
                            data = %data,
                        );

                        if let Some(stream_error) = try_parse_stream_error(data) {
                            Some(Err(stream_error))
                        } else {
                            Some(parse_sse_event::<ChatCompletionChunk>(data).map_err(|e| {
                                tracing::error!(
                                    error = %e,
                                    raw_data = %data,
                                    "Failed to deserialize ChatCompletionChunk from stream"
                                );
                                e
                            }))
                        }
                    }
                    Err(e) => {
                        *had_transport_error = true;
                        Some(Err(SamplingError::EventStreamError(sse_error_text(&e))))
                    }
                };
                std::future::ready(item)
            })
            .boxed();
        let chunks = if gemini_thoughts {
            let mut splitter =
                xai_grok_sampling_types::gemini_thinking::ThoughtTagSplitter::default();
            chunks
                .map(move |item| {
                    item.map(|mut chunk| {
                        xai_grok_sampling_types::gemini_thinking::split_chunk(
                            &mut splitter,
                            &mut chunk,
                        );
                        chunk
                    })
                })
                .boxed()
        } else {
            chunks
        };

        Ok((
            span_timing.hold_until_first_content(chunks, chat_chunk_class),
            model_metadata,
        ))
    }

    // =========================================================================
    // Responses API
    // =========================================================================

    fn apply_response_defaults(&self, request: &mut CreateResponseWrapper) -> Result<()> {
        if request.inner.model.is_none() {
            request.inner.model = Some(self.defaults.model.clone());
        }
        request.inner.model = request
            .inner
            .model
            .take()
            .map(|model| self.wire_model(model));

        if request.inner.temperature.is_none() {
            request.inner.temperature = self.defaults.temperature;
        }

        if request.inner.top_p.is_none() {
            request.inner.top_p = self.defaults.top_p;
        }

        if request.inner.max_output_tokens.is_none() {
            request.inner.max_output_tokens = self.defaults.max_completion_tokens;
        }

        // The API defaults `store` to true, which breaks ZDR compliance
        if request.inner.store.is_none() {
            request.inner.store = Some(false);
        }

        if let Some(summary) = self.defaults.reasoning_summary {
            let summary = summary.to_responses_api();
            match request.inner.reasoning.as_mut() {
                Some(reasoning) => reasoning.summary = summary,
                None if summary.is_some() => {
                    request.inner.reasoning = Some(rs::Reasoning {
                        effort: None,
                        summary,
                    });
                }
                None => {}
            }
        }

        // Include encrypted reasoning content if not specified
        let includes = request.inner.include.get_or_insert_with(Vec::new);
        if !includes.contains(&rs::IncludeEnum::ReasoningEncryptedContent) {
            includes.push(rs::IncludeEnum::ReasoningEncryptedContent);
        }

        Ok(())
    }

    /// Create a response using the Responses API (non-streaming).
    pub async fn create_response(
        &self,
        mut request: CreateResponseWrapper,
    ) -> Result<rs::Response> {
        self.apply_response_defaults(&mut request)?;
        let _slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(request.inner.model.as_deref());

        let x_grok_conv_id = request.x_grok_conv_id.as_deref().unwrap_or_default();
        let x_grok_req_id = request.x_grok_req_id.as_deref().unwrap_or_default();
        let model_id = request.inner.model.clone().unwrap_or_default();

        let request_region = crate::span_timing::Region::from_span(tracing::info_span!(
            "sampling.nonstream_request",
            model = %model_id,
            status_code = tracing::field::Empty,
            success = tracing::field::Empty,
        ));

        // The trace field is process-local: upstream session code consumes it (and may upload a payload artifact); the sampler never forwards it
        // Drop it before we send
        request.trace.take();

        tracing::debug!("create_response: {:?}", &request);
        tracing::debug!("endpoint: {:?}", self.endpoint("responses"));

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: request.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: request.x_grok_turn_idx.as_deref(),
            transient_retry: request.x_grok_transient_retry.as_deref(),
            agent_id: request.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: request.x_grok_deployment_id.as_deref(),
            user_id: request.x_grok_user_id.as_deref(),
        };
        let extra_tool_entries = std::mem::take(&mut request.extra_tool_entries);
        let mut request_body = serde_json::to_value(&request.inner).map_err(|e| {
            tracing::error!("Failed to serialize responses request: {}", e);
            SamplingError::Serialization(e)
        })?;
        splice_extra_tool_entries(&mut request_body, extra_tool_entries);
        append_response_includes(&mut request_body, &self.defaults.extra_response_includes);
        // async-openai's ReasoningTextContent struct omits the `type` discriminator that the Responses API requires on input
        // Patch it in after serializing
        xai_grok_sampling_types::patch_reasoning_text_types(&mut request_body);
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("responses"));
        let built_request = self
            .build_json_request(grok_headers.apply(builder), &request_body)
            .await?;
        let response = self.send(built_request).await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        request_region
            .span()
            .record("status_code", status.as_u16() as i64);
        request_region.span().record("success", status.is_success());
        let model_metadata = extract_model_metadata(response.headers());
        let retry_after_secs = extract_retry_after(response.headers());
        let should_retry = extract_should_retry(response.headers());
        let bytes = read_body(response, status).await?;

        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::Responses,
                    sent_bearer.as_deref(),
                );
                let endpoint = self.endpoint("responses");
                let server_message = user_facing_api_error_message(status, bytes.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }

            let message = api_error_message_for_endpoint(status, bytes.as_ref(), &request_url);
            tracing::warn!(
                status = %status,
                error_message = %message,
                body_preview = %Self::body_preview(bytes.as_ref()),
                model_id = %model_id,
                "responses API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let response_obj = serde_json::from_slice::<rs::Response>(&bytes).map_err(|e| {
            let raw_body = String::from_utf8_lossy(&bytes);
            tracing::error!(
                error = %e,
                raw_body = %raw_body,
                "Failed to deserialize rs::Response"
            );
            SamplingError::Serialization(e)
        })?;
        meter.observe_responses_response(&response_obj);
        meter.finish();
        Ok(response_obj)
    }

    /// Create a streaming response using the Responses API.
    ///
    /// Third element is the doom-loop collector, `Some` only when `doom_loop_recovery` is set.
    #[allow(clippy::type_complexity)]
    pub async fn create_response_stream(
        &self,
        request: CreateResponseWrapper,
    ) -> Result<(
        BoxStream<'static, Result<rs::ResponseStreamEvent>>,
        Option<ResponseModelMetadata>,
        Option<crate::doom_loop::DoomLoopSignalCollector>,
    )> {
        let slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(request.inner.model.as_deref());
        meter.estimate_request(&request.inner);
        let region = crate::span_timing::stream_span!(
            "http.create_response_stream",
            endpoint = %self.endpoint("responses"),
            model_id = request.inner.model.as_deref().unwrap_or(""),
        );
        self.adopt_traceparent(region.span(), request.traceparent.as_deref());
        let (events, metadata, doom_loop) = if region.span().is_disabled() {
            self.create_response_stream_inner(request, region).await?
        } else {
            let span = region.span().clone();
            self.create_response_stream_inner(request, region)
                .instrument(span)
                .await?
        };
        let events = crate::usage_sink::meter_stream(
            events,
            meter,
            crate::usage_sink::observe_responses_event,
        );
        Ok((hold_slot(events, slot), metadata, doom_loop))
    }

    #[allow(clippy::type_complexity)]
    async fn create_response_stream_inner(
        &self,
        mut request: CreateResponseWrapper,
        region: crate::span_timing::Region,
    ) -> Result<(
        BoxStream<'static, Result<rs::ResponseStreamEvent>>,
        Option<ResponseModelMetadata>,
        Option<crate::doom_loop::DoomLoopSignalCollector>,
    )> {
        let mut span_timing = StreamSpanTiming::start(region);
        self.apply_response_defaults(&mut request)?;

        request.inner.stream = Some(true);

        let x_grok_conv_id = request.x_grok_conv_id.as_deref().unwrap_or_default();
        let x_grok_req_id = request.x_grok_req_id.as_deref().unwrap_or_default();
        let model_id = request.inner.model.clone().unwrap_or_default();

        // Drop process-local trace data (see note in `create_response`).
        request.trace.take();

        tracing::debug!(
            base_url = %self.base_url,
            model_id = model_id.as_str(),
            "Sending responses API stream request"
        );

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: request.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: request.x_grok_turn_idx.as_deref(),
            transient_retry: request.x_grok_transient_retry.as_deref(),
            agent_id: request.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: request.x_grok_deployment_id.as_deref(),
            user_id: request.x_grok_user_id.as_deref(),
        };
        let extra_tool_entries = std::mem::take(&mut request.extra_tool_entries);
        let mut request_body = serde_json::to_value(&request.inner).map_err(|e| {
            tracing::error!("Failed to serialize responses request: {}", e);
            SamplingError::Serialization(e)
        })?;
        // Inject xAI-specific fields not in async-openai's CreateResponse type.
        if self.defaults.stream_tool_calls
            && let Some(obj) = request_body.as_object_mut()
        {
            obj.insert("stream_tool_calls".to_owned(), serde_json::json!(true));
        }
        splice_extra_tool_entries(&mut request_body, extra_tool_entries);
        append_response_includes(&mut request_body, &self.defaults.extra_response_includes);
        xai_grok_sampling_types::patch_reasoning_text_types(&mut request_body);
        // Fresh per attempt so signals never leak across retries; `None` (check disabled) sends no header and does no peek work per event
        let doom_loop = self
            .defaults
            .doom_loop_recovery
            .map(crate::doom_loop::DoomLoopSignalCollector::new);
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("responses"));
        let mut http_request = grok_headers
            .apply(builder)
            .header(ACCEPT, HeaderValue::from_static("text/event-stream"));
        if let Some(policy) = self.defaults.doom_loop_recovery {
            http_request = http_request
                .header(DOOM_LOOP_CHECK_HEADER, policy.window_tokens.to_string())
                .header(
                    EXACT_REPETITION_CHECK_HEADER,
                    DEFAULT_EXACT_REPETITION_MIN_TOKENS.to_string(),
                );
        }
        let built_request = self.build_json_request(http_request, &request_body).await?;

        tracing::debug!(
            url = %built_request.url(),
            method = %built_request.method(),
            "Sending responses API stream request"
        );
        Self::log_request_headers(&built_request, "responses");
        let response = self
            .execute_stream_request(built_request, &mut span_timing)
            .await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        span_timing
            .span()
            .record(STATUS_CODE, status.as_u16() as i64);
        span_timing.span().record(SUCCESS, status.is_success());
        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                span_timing.span().record(ERROR, "unauthorized (401)");
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::ResponsesStream,
                    sent_bearer.as_deref(),
                );
                let endpoint = self.endpoint("responses");
                let body = response.bytes().await.unwrap_or_default();
                let server_message = user_facing_api_error_message(status, body.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }
            let model_metadata = extract_model_metadata(response.headers());
            let retry_after_secs = extract_retry_after(response.headers());
            let should_retry = extract_should_retry(response.headers());
            let bytes = read_body(response, status).await?;
            let message = api_error_message_for_endpoint(status, bytes.as_ref(), &request_url);
            span_timing.span().record(ERROR, message.as_str());
            tracing::error!(
                status = %status,
                error_message = %message,
                body_preview = %Self::body_preview(bytes.as_ref()),
                model_id = %model_id,
                "responses API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let model_metadata = span_timing.with_transport(extract_model_metadata(response.headers()));

        // Strip UTF-8 BOM if present
        const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
        let mut is_first = true;
        let byte_stream = response.bytes_stream().map(move |result| {
            result.map(|bytes| {
                if is_first {
                    is_first = false;
                    if bytes.starts_with(UTF8_BOM) {
                        return bytes.slice(UTF8_BOM.len()..);
                    }
                }
                bytes
            })
        });

        let event_stream = byte_stream.eventsource();

        let doom_loop_for_stream = doom_loop.clone();

        // The scan item is an `Option`: `Some(None)` skips an absorbed doom-loop event without terminating the stream (`filter_map` below)
        // An outer `None` still ends the stream
        let events = event_stream
            .scan(false, move |had_transport_error, event_res| {
                if *had_transport_error {
                    return std::future::ready(None);
                }
                let item = match event_res {
                    Ok(event) => {
                        let data = &event.data;
                        if data == "[DONE]" {
                            return std::future::ready(None);
                        }

                        tracing::info!(
                            target: crate::sampling_log::TARGET,
                            event = "sse_chunk",
                            backend = "responses",
                            data = %data,
                        );

                        // Intercept the non-standard doom-loop event before typed deserialization
                        // async-openai's event enum does not know it and would fail to parse it
                        // With the check disabled, `is_check_event` still guards against a server emitting it without opt-in (rollout skew)
                        let swallow = match &doom_loop_for_stream {
                            Some(collector) => collector.absorb(&event.event, data),
                            None => is_check_event(&event.event, data),
                        };
                        if swallow {
                            Some(None)
                        } else if let Some(stream_error) = try_parse_stream_error(data) {
                            Some(Some(Err(stream_error)))
                        } else {
                            Some(Some(deserialize_response_event(data)))
                        }
                    }
                    Err(e) => {
                        *had_transport_error = true;
                        Some(Some(Err(SamplingError::EventStreamError(sse_error_text(
                            &e,
                        )))))
                    }
                };
                std::future::ready(item)
            })
            .filter_map(std::future::ready)
            .boxed();

        Ok((
            span_timing.hold_until_first_content(events, responses_event_class),
            model_metadata,
            doom_loop,
        ))
    }

    // =========================================================================
    // Anthropic Messages API
    // =========================================================================

    fn apply_message_defaults(&self, request: &mut MessagesRequestWrapper) -> Result<()> {
        if request.inner.model.is_empty() {
            request.inner.model = self.defaults.model.clone();
        }
        request.inner.model = self.wire_model(std::mem::take(&mut request.inner.model));

        if request.inner.max_tokens == 0 {
            request.inner.max_tokens = self
                .defaults
                .max_completion_tokens
                .unwrap_or(ANTHROPIC_DEFAULT_MAX_TOKENS);
        }

        if request.inner.temperature.is_none() {
            request.inner.temperature = self.defaults.temperature;
        }

        if request.inner.top_p.is_none() {
            request.inner.top_p = self.defaults.top_p;
        }

        Ok(())
    }

    /// Create a message using the Anthropic Messages API (non-streaming).
    pub async fn create_message(
        &self,
        mut request: MessagesRequestWrapper,
    ) -> Result<messages::MessagesResponse> {
        self.apply_message_defaults(&mut request)?;
        let _slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(Some(&request.inner.model));

        let x_grok_conv_id = request.x_grok_conv_id.as_deref().unwrap_or_default();
        let x_grok_req_id = request.x_grok_req_id.as_deref().unwrap_or_default();
        let model_id = request.inner.model.clone();

        let request_region = crate::span_timing::Region::from_span(tracing::info_span!(
            "sampling.nonstream_request",
            model = %model_id,
            status_code = tracing::field::Empty,
            success = tracing::field::Empty,
        ));

        // Drop process-local trace data.
        request.trace.take();

        tracing::debug!("create_message: {:?}", &request.inner);
        tracing::debug!("endpoint: {:?}", self.endpoint("messages"));

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: request.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: request.x_grok_turn_idx.as_deref(),
            transient_retry: request.x_grok_transient_retry.as_deref(),
            agent_id: request.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: request.x_grok_deployment_id.as_deref(),
            user_id: request.x_grok_user_id.as_deref(),
        };
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("messages"));
        let built_request = self
            .build_json_request(grok_headers.apply(builder), &request.inner)
            .await?;
        let response = self.send(built_request).await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        request_region
            .span()
            .record("status_code", status.as_u16() as i64);
        request_region.span().record("success", status.is_success());
        let model_metadata = extract_model_metadata(response.headers());
        let retry_after_secs = extract_retry_after(response.headers());
        let should_retry = extract_should_retry(response.headers());
        let bytes = read_body(response, status).await?;

        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::Messages,
                    sent_bearer.as_deref(),
                );
                let endpoint = self.endpoint("messages");
                let server_message = user_facing_api_error_message(status, bytes.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }

            let message = name_rejected_tools(
                api_error_message_for_endpoint(status, bytes.as_ref(), &request_url),
                request
                    .inner
                    .tools
                    .iter()
                    .flatten()
                    .map(|t| t.name.as_str()),
            );
            tracing::warn!(
                status = %status,
                error_message = %message,
                body_preview = %Self::body_preview(bytes.as_ref()),
                model_id = %model_id,
                "messages API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let response_obj =
            serde_json::from_slice::<messages::MessagesResponse>(&bytes).map_err(|e| {
                let raw_body = String::from_utf8_lossy(&bytes);
                tracing::error!(
                    error = %e,
                    raw_body = %raw_body,
                    "Failed to deserialize MessagesResponse"
                );
                SamplingError::Serialization(e)
            })?;
        meter.observe_messages_response(&response_obj);
        meter.finish();
        Ok(response_obj)
    }

    /// Create a streaming message using the Anthropic Messages API.
    pub async fn create_message_stream(
        &self,
        request: MessagesRequestWrapper,
    ) -> Result<(
        BoxStream<'static, Result<messages::MessageStreamEvent>>,
        Option<ResponseModelMetadata>,
    )> {
        let slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(Some(&request.inner.model));
        meter.estimate_request(&request.inner);
        let region = crate::span_timing::stream_span!(
            "http.create_message_stream",
            endpoint = %self.endpoint("messages"),
            model_id = request.inner.model.as_str(),
        );
        self.adopt_traceparent(region.span(), request.traceparent.as_deref());
        let (events, metadata) = if region.span().is_disabled() {
            self.create_message_stream_inner(request, region).await?
        } else {
            let span = region.span().clone();
            self.create_message_stream_inner(request, region)
                .instrument(span)
                .await?
        };
        let events = crate::usage_sink::meter_stream(
            events,
            meter,
            crate::usage_sink::observe_messages_event,
        );
        Ok((hold_slot(events, slot), metadata))
    }

    async fn create_message_stream_inner(
        &self,
        mut request: MessagesRequestWrapper,
        region: crate::span_timing::Region,
    ) -> Result<(
        BoxStream<'static, Result<messages::MessageStreamEvent>>,
        Option<ResponseModelMetadata>,
    )> {
        let mut span_timing = StreamSpanTiming::start(region);
        self.apply_message_defaults(&mut request)?;

        request.inner.stream = Some(true);

        let x_grok_conv_id = request.x_grok_conv_id.as_deref().unwrap_or_default();
        let x_grok_req_id = request.x_grok_req_id.as_deref().unwrap_or_default();
        let model_id = request.inner.model.clone();

        // Drop process-local trace data.
        request.trace.take();

        tracing::debug!(
            base_url = %self.base_url,
            model_id = model_id.as_str(),
            "Sending Messages API stream request"
        );

        let grok_headers = GrokRequestHeaders {
            conv_id: x_grok_conv_id,
            req_id: x_grok_req_id,
            model_id: &model_id,
            session_id: request.x_grok_session_id.as_deref().unwrap_or_default(),
            turn_idx: request.x_grok_turn_idx.as_deref(),
            transient_retry: request.x_grok_transient_retry.as_deref(),
            agent_id: request.x_grok_agent_id.as_deref().unwrap_or_default(),
            deployment_id: request.x_grok_deployment_id.as_deref(),
            user_id: request.x_grok_user_id.as_deref(),
        };
        self.prepare_bearer().await;
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(self.endpoint("messages"));
        let http_request = grok_headers
            .apply(builder)
            .header(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let built_request = if self.extra_body.is_empty() {
            self.build_json_request(http_request, &request.inner)
                .await?
        } else {
            let mut body =
                serde_json::to_value(&request.inner).map_err(SamplingError::Serialization)?;
            xai_grok_sampling_types::merge_extra_body(&mut body, &self.extra_body);
            self.build_json_request(http_request, &body).await?
        };

        tracing::debug!(
            url = %built_request.url(),
            method = %built_request.method(),
            "Sending messages API stream request"
        );
        Self::log_request_headers(&built_request, "messages");
        let response = self
            .execute_stream_request(built_request, &mut span_timing)
            .await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        span_timing
            .span()
            .record(STATUS_CODE, status.as_u16() as i64);
        span_timing.span().record(SUCCESS, status.is_success());
        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                span_timing.span().record(ERROR, "unauthorized (401)");
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::MessagesStream,
                    sent_bearer.as_deref(),
                );
                let endpoint = self.endpoint("messages");
                let body = response.bytes().await.unwrap_or_default();
                let server_message = user_facing_api_error_message(status, body.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }
            let model_metadata = extract_model_metadata(response.headers());
            let retry_after_secs = extract_retry_after(response.headers());
            let should_retry = extract_should_retry(response.headers());
            let bytes = read_body(response, status).await?;
            let message = name_rejected_tools(
                api_error_message_for_endpoint(status, bytes.as_ref(), &request_url),
                request
                    .inner
                    .tools
                    .iter()
                    .flatten()
                    .map(|t| t.name.as_str()),
            );
            span_timing.span().record(ERROR, message.as_str());
            tracing::error!(
                status = %status,
                error_message = %message,
                body_preview = %Self::body_preview(bytes.as_ref()),
                model_id = %model_id,
                "messages API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let model_metadata = span_timing.with_transport(extract_model_metadata(response.headers()));

        // Strip UTF-8 BOM if present
        const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
        let mut is_first = true;
        let byte_stream = response.bytes_stream().map(move |result| {
            result.map(|bytes| {
                if is_first {
                    is_first = false;
                    if bytes.starts_with(UTF8_BOM) {
                        return bytes.slice(UTF8_BOM.len()..);
                    }
                }
                bytes
            })
        });

        let event_stream = byte_stream.eventsource();

        // Map SSE events into MessageStreamEvent.
        // Uses `scan` so transport errors terminate the stream after the first error (same pattern as `chat_completion_stream`)
        let events = event_stream
            .scan(false, |had_transport_error, event_res| {
                if *had_transport_error {
                    return std::future::ready(None);
                }
                let item = match event_res {
                    Ok(event) => {
                        let data = &event.data;
                        if data == "[DONE]" {
                            return std::future::ready(None);
                        }

                        tracing::info!(
                            target: crate::sampling_log::TARGET,
                            event = "sse_chunk",
                            backend = "messages",
                            data = %data,
                        );

                        if let Some(stream_error) = try_parse_stream_error(data) {
                            Some(Err(stream_error))
                        } else {
                            Some(
                                parse_sse_event::<messages::MessageStreamEvent>(data).map_err(
                                    |e| {
                                        tracing::error!(
                                            error = %e,
                                            raw_data = %data,
                                            "Failed to deserialize MessageStreamEvent from stream"
                                        );
                                        e
                                    },
                                ),
                            )
                        }
                    }
                    Err(e) => {
                        *had_transport_error = true;
                        Some(Err(SamplingError::EventStreamError(sse_error_text(&e))))
                    }
                };
                std::future::ready(item)
            })
            .boxed();

        Ok((
            span_timing.hold_until_first_content(events, message_event_class),
            model_metadata,
        ))
    }

    // =========================================================================
    // Unified Conversation API
    // =========================================================================

    fn apply_conversation_defaults(&self, request: &mut ConversationRequest) -> Result<()> {
        if request.model.is_none() {
            request.model = Some(self.defaults.model.clone());
        }

        if request.temperature.is_none() {
            request.temperature = self.defaults.temperature;
        }

        if request.top_p.is_none() {
            request.top_p = self.defaults.top_p;
        }

        if request.max_output_tokens.is_none() {
            request.max_output_tokens = self.defaults.max_completion_tokens;
        }

        // The per-model config is authoritative for the message schema, and
        // narrows (never widens) whatever the caller asked for.
        request.chat_message_profile = request
            .chat_message_profile
            .narrowed_by(self.defaults.chat_message_profile);

        // The provider counts the requested output against the same window as
        // the prompt, so the default applied above is not free.
        let usable_window =
            xai_token_estimation::window_less_estimate_slack(self.defaults.context_window);
        if let Some(clamp) =
            request.fit_output_budget(request.estimate_prompt_tokens(), usable_window)
        {
            tracing::warn!(
                requested = clamp.requested,
                applied = clamp.applied,
                estimated_prompt_tokens = clamp.prompt_tokens,
                usable_window = clamp.context_window,
                model = %request.model.as_deref().unwrap_or_default(),
                "output budget exceeded the context window with the prompt; cut it to fit"
            );
        }

        Ok(())
    }

    /// Run `send` with the priority fallback ([`crate::request_priority`]), the effort fallback ([`crate::effort_fallback`]) and the tool-schema fallback ([`crate::tool_schema_fallback`]).
    /// Every `conversation*` method goes through it.
    async fn with_tool_schema_fallback<T, Fut>(
        &self,
        request: ConversationRequest,
        send: impl Fn(ConversationRequest) -> Fut,
    ) -> Result<T>
    where
        Fut: std::future::Future<Output = Result<T>>,
    {
        let model = request
            .model
            .clone()
            .unwrap_or_else(|| self.defaults.model.clone());
        let route = format!("{} {model}", self.base_url);
        crate::request_priority::send(&route, self.asked_priority(), request, |r| {
            crate::effort_fallback::send(&route, r, |r| {
                crate::tool_schema_fallback::send(&model, r, &send)
            })
        })
        .await
    }

    /// Send a conversation request using the Chat Completions API (streaming).
    pub async fn conversation_stream(
        &self,
        request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<ChatCompletionChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        self.with_tool_schema_fallback(request, |r| self.conversation_stream_once(r))
            .await
    }

    async fn conversation_stream_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<ChatCompletionChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let mut chat_request: ChatCompletionRequest = request.into();
        if let Some(trace) = trace {
            chat_request.trace = Some(trace);
        }

        self.chat_completion_stream(chat_request).await
    }

    /// Send a conversation request using the Chat Completions API (non-streaming).
    pub async fn conversation(
        &self,
        request: ConversationRequest,
    ) -> Result<ChatCompletionResponse> {
        self.with_tool_schema_fallback(request, |r| self.conversation_once(r))
            .await
    }

    async fn conversation_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<ChatCompletionResponse> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let mut chat_request: ChatCompletionRequest = request.into();
        if let Some(trace) = trace {
            chat_request.trace = Some(trace);
        }

        self.chat_completion(chat_request).await
    }

    /// Send a conversation request using the Responses API (streaming).
    /// The third tuple element is the per-request doom-loop signal collector (see [`Self::create_response_stream`]).
    /// Callers that don't consume the signals can ignore it.
    #[allow(clippy::type_complexity)]
    pub async fn conversation_stream_responses(
        &self,
        request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<rs::ResponseStreamEvent>>,
        Option<ResponseModelMetadata>,
        Option<crate::doom_loop::DoomLoopSignalCollector>,
    )> {
        self.with_tool_schema_fallback(request, |r| self.conversation_stream_responses_once(r))
            .await
    }

    #[allow(clippy::type_complexity)]
    async fn conversation_stream_responses_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<rs::ResponseStreamEvent>>,
        Option<ResponseModelMetadata>,
        Option<crate::doom_loop::DoomLoopSignalCollector>,
    )> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let x_grok_conv_id = request.x_grok_conv_id.clone();
        let x_grok_req_id = request.x_grok_req_id.clone();
        let x_grok_session_id = request.x_grok_session_id.clone();
        let x_grok_turn_idx = request.x_grok_turn_idx.clone();
        let x_grok_transient_retry = request.x_grok_transient_retry.clone();
        let x_grok_agent_id = request.x_grok_agent_id.clone();

        // The hosted tools travel as raw JSON, spliced in after serialization by `splice_extra_tool_entries`, whose doc explains why each one does
        let extra_tools = xai_grok_sampling_types::extra_tool_entries(&request.hosted_tools);

        let responses_request: rs::CreateResponse = (&request).into();

        let mut wrapper = CreateResponseWrapper::new(responses_request);
        wrapper.x_grok_conv_id = x_grok_conv_id;
        wrapper.x_grok_req_id = x_grok_req_id;
        wrapper.x_grok_session_id = x_grok_session_id;
        wrapper.x_grok_turn_idx = x_grok_turn_idx;
        wrapper.x_grok_transient_retry = x_grok_transient_retry;
        wrapper.x_grok_agent_id = x_grok_agent_id;
        wrapper.extra_tool_entries = extra_tools;
        wrapper.traceparent = request.traceparent;

        if let Some(trace) = trace {
            wrapper.trace = Some(trace);
        }

        self.create_response_stream(wrapper).await
    }

    /// Send a conversation request using the Responses API (non-streaming).
    pub async fn conversation_responses(
        &self,
        request: ConversationRequest,
    ) -> Result<rs::Response> {
        self.with_tool_schema_fallback(request, |r| self.conversation_responses_once(r))
            .await
    }

    async fn conversation_responses_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<rs::Response> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let x_grok_conv_id = request.x_grok_conv_id.clone();
        let x_grok_req_id = request.x_grok_req_id.clone();
        let x_grok_session_id = request.x_grok_session_id.clone();
        let x_grok_turn_idx = request.x_grok_turn_idx.clone();
        let x_grok_transient_retry = request.x_grok_transient_retry.clone();
        let x_grok_agent_id = request.x_grok_agent_id.clone();

        // The hosted tools travel as raw JSON, spliced in by `create_response` via `splice_extra_tool_entries`, whose doc explains why
        let extra_tools = xai_grok_sampling_types::extra_tool_entries(&request.hosted_tools);

        let responses_request: rs::CreateResponse = (&request).into();

        let mut wrapper = CreateResponseWrapper::new(responses_request);
        wrapper.x_grok_conv_id = x_grok_conv_id;
        wrapper.x_grok_req_id = x_grok_req_id;
        wrapper.x_grok_session_id = x_grok_session_id;
        wrapper.x_grok_turn_idx = x_grok_turn_idx;
        wrapper.x_grok_transient_retry = x_grok_transient_retry;
        wrapper.x_grok_agent_id = x_grok_agent_id;
        wrapper.extra_tool_entries = extra_tools;

        if let Some(trace) = trace {
            wrapper.trace = Some(trace);
        }

        self.create_response(wrapper).await
    }

    /// Send a conversation request using the Anthropic Messages API (streaming).
    pub async fn conversation_stream_messages(
        &self,
        request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<messages::MessageStreamEvent>>,
        Option<ResponseModelMetadata>,
    )> {
        self.with_tool_schema_fallback(request, |r| self.conversation_stream_messages_once(r))
            .await
    }

    async fn conversation_stream_messages_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<messages::MessageStreamEvent>>,
        Option<ResponseModelMetadata>,
    )> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let x_grok_conv_id = request.x_grok_conv_id.clone();
        let x_grok_req_id = request.x_grok_req_id.clone();
        let x_grok_session_id = request.x_grok_session_id.clone();
        let x_grok_turn_idx = request.x_grok_turn_idx.clone();
        let x_grok_transient_retry = request.x_grok_transient_retry.clone();
        let x_grok_agent_id = request.x_grok_agent_id.clone();

        let messages_request = build_messages_request(&request);

        let mut wrapper = MessagesRequestWrapper::new(messages_request);
        wrapper.x_grok_conv_id = x_grok_conv_id;
        wrapper.x_grok_req_id = x_grok_req_id;
        wrapper.x_grok_session_id = x_grok_session_id;
        wrapper.x_grok_turn_idx = x_grok_turn_idx;
        wrapper.x_grok_transient_retry = x_grok_transient_retry;
        wrapper.x_grok_agent_id = x_grok_agent_id;
        wrapper.traceparent = request.traceparent;

        if let Some(trace) = trace {
            wrapper.trace = Some(trace);
        }

        self.create_message_stream(wrapper).await
    }

    /// Stream a conversation through Ollama's native `/api/chat`. The
    /// response is NDJSON: one whole JSON object per line, no SSE framing and
    /// no `[DONE]` sentinel. Lines are reassembled here because a chunk
    /// boundary lands at an arbitrary byte, so a line can straddle some of
    /// them.
    pub async fn conversation_stream_ollama(
        &self,
        request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<xai_grok_sampling_types::ollama::OllamaChatChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        self.with_tool_schema_fallback(request, |r| self.conversation_stream_ollama_once(r))
            .await
    }

    async fn conversation_stream_ollama_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<(
        BoxStream<'static, Result<xai_grok_sampling_types::ollama::OllamaChatChunk>>,
        Option<ResponseModelMetadata>,
    )> {
        use xai_grok_sampling_types::build_ollama_chat_request;

        self.apply_conversation_defaults(&mut request)?;
        request.trace.take();

        let model_id = request.model.clone().unwrap_or_default();
        let chat_request = build_ollama_chat_request(&request);
        let slot = crate::request_slots::acquire_unless_held().await;
        let mut meter = self.meter(Some(&model_id));
        meter.estimate_request(&chat_request);

        let mut body = serde_json::to_value(&chat_request).map_err(SamplingError::Serialization)?;
        xai_grok_sampling_types::merge_extra_body(&mut body, &self.extra_body);

        let endpoint = self.endpoint("api/chat");
        tracing::debug!(url = %endpoint, model_id = %model_id, "Sending ollama /api/chat request");
        let SentRequest {
            builder,
            sent_bearer,
        } = self.post(endpoint.clone());
        let built_request = builder
            .header(ACCEPT, HeaderValue::from_static("application/x-ndjson"))
            .json(&body)
            .inspect_err(|e| tracing::error!("Failed to build HTTP request: {}", e))?;
        Self::log_request_headers(&built_request, "ollama");

        let response = self.send(built_request).await?;
        let sent_bearer = wire_fragment(&response, sent_bearer);

        let status = response.status();
        let request_url = response.url().to_string();
        if !status.is_success() {
            if status == xai_grok_net::StatusCode::UNAUTHORIZED {
                self.record_401_attribution(
                    crate::attribution::SamplingConsumer::ChatCompletionsStream,
                    sent_bearer.as_deref(),
                );
                let body = response.bytes().await.unwrap_or_default();
                let server_message = user_facing_api_error_message(status, body.as_ref());
                return Err(auth_rejected(
                    format!("Unauthorized (401) from {endpoint}: {server_message}"),
                    sent_bearer.as_deref(),
                ));
            }
            let model_metadata = extract_model_metadata(response.headers());
            let retry_after_secs = extract_retry_after(response.headers());
            let should_retry = extract_should_retry(response.headers());
            let bytes = read_body(response, status).await?;
            let message = name_rejected_tools(
                api_error_message_for_endpoint(status, bytes.as_ref(), &request_url),
                chat_request
                    .tools
                    .iter()
                    .flatten()
                    .map(|t| t.function.name.as_str()),
            );
            tracing::error!(
                status = %status,
                error_message = %message,
                model_id = %model_id,
                "ollama API error"
            );
            return Err(SamplingError::Api {
                status,
                message,
                model_metadata,
                retry_after_secs,
                should_retry,
                error_code: parse_error_code(bytes.as_ref()),
            });
        }

        let model_metadata = extract_model_metadata(response.headers());
        let chunks = ndjson_chunk_stream(response.bytes_stream()).boxed();
        let chunks =
            crate::usage_sink::meter_stream(chunks, meter, crate::usage_sink::observe_ollama_chunk);
        Ok((hold_slot(chunks, slot), model_metadata))
    }

    /// Send a conversation request using the Anthropic Messages API (non-streaming).
    pub async fn conversation_messages(
        &self,
        request: ConversationRequest,
    ) -> Result<messages::MessagesResponse> {
        self.with_tool_schema_fallback(request, |r| self.conversation_messages_once(r))
            .await
    }

    async fn conversation_messages_once(
        &self,
        mut request: ConversationRequest,
    ) -> Result<messages::MessagesResponse> {
        self.apply_conversation_defaults(&mut request)?;

        let trace = request.trace.take();
        let x_grok_conv_id = request.x_grok_conv_id.clone();
        let x_grok_req_id = request.x_grok_req_id.clone();
        let x_grok_session_id = request.x_grok_session_id.clone();
        let x_grok_turn_idx = request.x_grok_turn_idx.clone();
        let x_grok_transient_retry = request.x_grok_transient_retry.clone();
        let x_grok_agent_id = request.x_grok_agent_id.clone();

        let messages_request = build_messages_request(&request);

        let mut wrapper = MessagesRequestWrapper::new(messages_request);
        wrapper.x_grok_conv_id = x_grok_conv_id;
        wrapper.x_grok_req_id = x_grok_req_id;
        wrapper.x_grok_session_id = x_grok_session_id;
        wrapper.x_grok_turn_idx = x_grok_turn_idx;
        wrapper.x_grok_transient_retry = x_grok_transient_retry;
        wrapper.x_grok_agent_id = x_grok_agent_id;

        if let Some(trace) = trace {
            wrapper.trace = Some(trace);
        }

        self.create_message(wrapper).await
    }

    /// Backend-aware streaming call that collects the full response.
    /// Honors the request's [`LengthPolicy`](xai_grok_sampling_types::LengthPolicy) like the actor path.
    /// The default still fails a text-only or empty `Length` stop, so side callers never persist a silently truncated result.
    pub async fn conversation_collect(
        &self,
        request: ConversationRequest,
    ) -> Result<ConversationResponse> {
        self.conversation_collect_with_idle_timeout(request, DEFAULT_COLLECT_IDLE_TIMEOUT)
            .await
    }

    /// [`Self::conversation_collect`] with a caller-chosen idle timeout, for short side calls (autocomplete, memory notes) that must give up fast.
    /// A backend-mismatch error sends the request again on the other backends ([`crate::backend_detect`]).
    pub async fn conversation_collect_with_idle_timeout(
        &self,
        request: ConversationRequest,
        idle_timeout: std::time::Duration,
    ) -> Result<ConversationResponse> {
        let model = request
            .model
            .clone()
            .unwrap_or_else(|| self.defaults.model.clone());
        let length_policy = request.length_policy;
        let response = self
            .collect_switching_backends(request, idle_timeout, &model)
            .await?;
        apply_length_policy(length_policy, response)
    }

    /// Collect one response before the length policy. A model the provider refuses on this backend goes out on the others.
    /// A stream that stops part-way is sent again, with the budget and backoff the actor gives a turn.
    async fn collect_switching_backends(
        &self,
        request: ConversationRequest,
        idle_timeout: std::time::Duration,
        model: &str,
    ) -> Result<ConversationResponse> {
        let mut probe = crate::backend_detect::BackendProbe::default();
        let mut client = self.clone();
        let mut stream_retries = 0;
        loop {
            let err = match client
                .collect_on_backend(request.clone(), idle_timeout)
                .await
            {
                Ok(response) => {
                    if probe.switched() {
                        crate::backend_detect::remember(
                            &self.base_url,
                            model,
                            client.api_backend(),
                        );
                    }
                    return Ok(response);
                }
                Err(err) => err,
            };
            if err.is_stream_interrupted()
                && stream_retries < crate::retry::STREAM_INTERRUPT_MAX_RETRIES
            {
                stream_retries += 1;
                let backoff = crate::retry::retry_backoff_with_jitter(stream_retries);
                tracing::warn!(
                    model = %model,
                    stream_retries,
                    backoff_ms = backoff.as_millis() as u64,
                    error = %err,
                    "side call stream interrupted; sending it again"
                );
                tokio::time::sleep(backoff).await;
                continue;
            }
            if !probe.should_switch(&err) {
                return Err(err);
            }
            let current = client.api_backend();
            let Some(next) = probe.next(&current, &err) else {
                return Err(if probe.switched() {
                    probe.exhausted_error(&err)
                } else {
                    err
                });
            };
            tracing::warn!(
                model = %model,
                from = ?current,
                to = ?next,
                error = %err,
                "model refused on this API backend; sending the side call on another"
            );
            client = self.with_api_backend(next);
        }
    }

    /// This client with requests sent on `backend`. Ollama's native API has
    /// its own path root, so the fallback never moves to or from it.
    pub(crate) fn with_api_backend(&self, backend: ApiBackend) -> Self {
        let mut client = self.clone();
        client.defaults.api_backend = backend;
        client
    }

    async fn collect_on_backend(
        &self,
        request: ConversationRequest,
        idle_timeout: std::time::Duration,
    ) -> Result<ConversationResponse> {
        let request_id = crate::types::RequestId::random();
        let result = match self.api_backend() {
            ApiBackend::ChatCompletions => {
                let (raw, meta) = self.conversation_stream(request).await?;
                let events =
                    crate::stream::stream_chat_completions(raw, meta, request_id, idle_timeout);
                crate::stream::collect_response(events).await
            }
            ApiBackend::Responses => {
                let (raw, meta, doom_loop) = self.conversation_stream_responses(request).await?;
                let events =
                    crate::stream::stream_responses(raw, meta, request_id, idle_timeout, doom_loop);
                crate::stream::collect_response(events).await
            }
            ApiBackend::Messages => {
                let (raw, meta) = self.conversation_stream_messages(request).await?;
                let events = crate::stream::stream_messages(raw, meta, request_id, idle_timeout);
                crate::stream::collect_response(events).await
            }
            ApiBackend::Ollama => {
                let (raw, meta) = self.conversation_stream_ollama(request).await?;
                let events = crate::stream::stream_ollama(raw, meta, request_id, idle_timeout);
                crate::stream::collect_response(events).await
            }
        };
        result.map(|(response, _metrics)| response).map_err(|info| {
            // An `Http` failure after the stream opened is a body that
            // stopped arriving. Keep that class, so the caller can retry it.
            if info.kind == crate::events::SamplingErrorKind::Http {
                SamplingError::EventStreamError(info.message)
            } else {
                stream_collect_error(info)
            }
        })
    }
}

/// The idle timeout [`SamplingClient::conversation_collect`] uses.
pub const DEFAULT_COLLECT_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Keep `slot` until the stream is dropped: the request is in flight for as
/// long as its body is read.
fn hold_slot<T: Send + 'static>(
    stream: BoxStream<'static, T>,
    slot: Option<crate::request_slots::RequestSlot>,
) -> BoxStream<'static, T> {
    match slot {
        None => stream,
        Some(slot) => stream
            .map(move |item| {
                let _held = &slot;
                item
            })
            .boxed(),
    }
}

/// The host root Ollama's native API lives under. A provider names ONE base
/// URL and it points at the OpenAI-compatible endpoint, because that is what
/// every other client wants. `/api/chat` is a sibling of that endpoint rather
/// than a child, so the suffix comes off.
fn native_host_root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    for suffix in ["/api/v1", "/api/v0", "/v1", "/api"] {
        if let Some(root) = trimmed.strip_suffix(suffix) {
            return root.trim_end_matches('/').to_owned();
        }
    }
    trimmed.to_owned()
}

/// The text of an SSE stream failure, with the transport's full cause chain.
fn sse_error_text<E: std::error::Error + 'static>(
    error: &eventsource_stream::EventStreamError<E>,
) -> String {
    match error {
        eventsource_stream::EventStreamError::Transport(inner) => error_chain(inner),
        other => other.to_string(),
    }
}

/// Parse an NDJSON byte stream into a single object for each line. A
/// transport chunk boundary lands at an arbitrary byte, so a line can
/// straddle some of them and the tail has to be carried across. The final
/// line often arrives without a trailing newline, so what is left in the
/// buffer at end of stream is a line too.
fn ndjson_chunk_stream<S, B, E, T>(byte_stream: S) -> impl Stream<Item = Result<T>> + Send
where
    S: Stream<Item = std::result::Result<B, E>> + Send + 'static,
    E: std::error::Error + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    T: serde::de::DeserializeOwned + Send + 'static,
{
    async_stream::stream! {
        let mut buffer: Vec<u8> = Vec::new();
        let mut stream = std::pin::pin!(byte_stream);
        let mut failed = false;

        while let Some(next) = stream.next().await {
            let bytes = match next {
                Ok(bytes) => bytes,
                Err(error) => {
                    // A body that stopped arriving mid-read is transient, and the sampler's stream-interrupt budget is what answers it.
                    failed = true;
                    yield Err(SamplingError::EventStreamError(error_chain(&error)));
                    break;
                }
            };
            buffer.extend_from_slice(bytes.as_ref());

            while let Some(newline) = buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=newline).collect();
                if let Some(item) = parse_ndjson_line(line.strip_suffix(b"\n").unwrap_or(&line)) {
                    yield item;
                }
            }
        }

        if !failed && !buffer.is_empty() {
            if let Some(item) = parse_ndjson_line(&buffer) {
                yield item;
            }
        }
    }
}

/// Parse one NDJSON line, or `None` for a line carrying nothing.
fn parse_ndjson_line<T: serde::de::DeserializeOwned>(line: &[u8]) -> Option<Result<T>> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    tracing::info!(
        target: crate::sampling_log::TARGET,
        event = "ndjson_chunk",
        backend = "ollama",
        data = %text,
    );
    match serde_json::from_str::<T>(text) {
        Ok(item) => Some(Ok(item)),
        Err(error) => {
            tracing::error!(%error, raw_data = %text, "failed to deserialize an NDJSON line");
            Some(Err(SamplingError::StreamError {
                error_type: "malformed_ndjson".to_owned(),
                message: format!("malformed NDJSON line from the model endpoint: {error}"),
                code: None,
            }))
        }
    }
}

/// Read a whole response body. The error that request gives for a body that
/// stops mid-read carries no status, so this logs the status that the
/// headers already gave.
async fn read_body(
    response: xai_grok_net::Response,
    status: xai_grok_net::StatusCode,
) -> Result<bytes::Bytes> {
    let url = response.url().to_string();
    response.bytes().await.map_err(|error| {
        tracing::error!(
            status = %status,
            url = %url,
            %error,
            "the response body could not be read"
        );
        SamplingError::Http(error.into())
    })
}

/// Rebuild `Api` from stream-collected info, preserving status,
/// `Retry-After`, and `x-should-retry` (kind is lost on this path).
/// Applies the request's [`xai_grok_sampling_types::LengthPolicy`] to a collected response.
/// Fails a `Length` stop the policy rejects, logs the salvage breadcrumb otherwise.
/// The single gate shared by `drive_l2` and the direct-collect path so the two cannot drift.
pub(crate) fn apply_length_policy(
    policy: xai_grok_sampling_types::LengthPolicy,
    response: xai_grok_sampling_types::ConversationResponse,
) -> Result<xai_grok_sampling_types::ConversationResponse> {
    use xai_grok_sampling_types::LengthVerdict;
    match policy.verdict(&response) {
        LengthVerdict::Pass => Ok(response),
        LengthVerdict::Fail => Err(SamplingError::MaxTokensTruncation),
        LengthVerdict::Salvage => {
            // Breadcrumb for "why did the user get half an answer".
            tracing::info!(
                content_len = response.assistant().map_or(0, |a| a.content.len()),
                completion_tokens = response.usage.as_ref().map(|u| u.completion_tokens),
                "salvaging Length-truncated response per LengthPolicy::CompletePartial"
            );
            Ok(response)
        }
        LengthVerdict::SalvageToolCalls => {
            // Breadcrumb for counting turns rescued from max_tokens_truncation.
            tracing::info!(
                tool_calls = response.tool_calls().len(),
                content_len = response.assistant().map_or(0, |a| a.content.len()),
                completion_tokens = response.usage.as_ref().map(|u| u.completion_tokens),
                "completing Length-truncated response with completed tool calls"
            );
            Ok(response)
        }
    }
}

/// Rebuild `Api` from stream-collected info, preserving status, `Retry-After`, and `x-should-retry` (kind is lost on this path).
fn stream_collect_error(info: SamplingErrorInfo) -> SamplingError {
    SamplingError::Api {
        status: info
            .status_code
            .and_then(|c| xai_grok_net::StatusCode::from_u16(c).ok())
            .unwrap_or(xai_grok_net::StatusCode::INTERNAL_SERVER_ERROR),
        message: info.message,
        model_metadata: info.model_metadata,
        retry_after_secs: info.retry_after_secs,
        should_retry: info.should_retry,
        error_code: info.error_code,
    }
}

#[path = "client_endpoints.rs"]
mod endpoints;
pub use endpoints::{EndpointResponse, WebSocketSession};

#[cfg(test)]
mod tests {
    use super::*;

    fn nth<T>(xs: &[T], i: usize) -> &T {
        let Some(x) = xs.get(i) else {
            panic!("expected item {i}, got {} items", xs.len());
        };
        x
    }
    use axum::{Router, body::Bytes, routing::post};
    use indexmap::IndexMap;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use xai_grok_sampling_types::ApiErrorCode;
    use xai_grok_sampling_types::types::ChatRequestMessage;

    /// A reset header naming seconds that no `u64` can hold states no wait the
    /// client can honour. It parses as absent rather than as a saturated wait
    /// of `u64::MAX` seconds.
    #[test]
    fn a_reset_header_beyond_the_u64_second_range_is_not_a_wait() {
        assert_eq!(parse_reset_seconds("1e300"), None);
        assert_eq!(parse_reset_seconds("18446744073709551616"), None);
        assert_eq!(
            parse_reset_seconds("1e19"),
            Some(10_000_000_000_000_000_000),
            "a magnitude that fits u64 converts exactly"
        );
    }

    /// Values that fit are unchanged: fractional rounds up, unit suffix strips.
    #[test]
    fn reset_headers_that_fit_still_parse_to_the_same_waits() {
        assert_eq!(parse_reset_seconds("1.5s"), Some(2));
        assert_eq!(parse_reset_seconds("30"), Some(30));
        assert_eq!(parse_reset_seconds("30s"), Some(30));
        assert_eq!(parse_reset_seconds("-1"), None);
    }

    /// An unusable token-reset header leaves the server's own `Retry-After`
    /// standing; with no usable header at all the client states no wait.
    #[test]
    fn an_unusable_reset_header_does_not_replace_retry_after() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(
            xai_grok_net::header::RETRY_AFTER,
            xai_grok_net::header::HeaderValue::from_static("60"),
        );
        headers.insert(
            xai_grok_net::header::HeaderName::from_static("x-ratelimit-reset-tokens"),
            xai_grok_net::header::HeaderValue::from_static("1e300"),
        );
        assert_eq!(extract_retry_after(&headers), Some(60));

        let mut only_reset = xai_grok_net::header::HeaderMap::new();
        only_reset.insert(
            xai_grok_net::header::HeaderName::from_static("x-ratelimit-reset-tokens"),
            xai_grok_net::header::HeaderValue::from_static("1e300"),
        );
        assert_eq!(extract_retry_after(&only_reset), None);
    }

    /// The sampler's own default output budget is what a caller that sets none
    /// sends. The default is where an impossible request is born: the provider
    /// adds it to the prompt and rejects the sum. Nothing downstream can fix
    /// that, so the sum is held inside the window here.
    #[test]
    fn the_default_output_budget_cannot_carry_a_request_past_the_window() {
        let mut cfg = minimal_config();
        cfg.context_window = 1_000_000;
        cfg.max_completion_tokens = Some(262_144);
        let client = SamplingClient::new(cfg).expect("client should build");

        let mut request =
            ConversationRequest::from_items(vec![xai_grok_sampling_types::ConversationItem::user(
                "x".repeat(737_857 * 4),
            )]);
        client
            .apply_conversation_defaults(&mut request)
            .expect("defaults apply");

        let budget = u64::from(request.max_output_tokens.expect("a budget is applied"));
        assert!(
            budget < 262_144,
            "the default must be cut, not sent whole: {budget}"
        );
        assert!(
            request.estimate_prompt_tokens() + budget <= 1_000_000,
            "prompt + output must fit the window"
        );
    }

    /// The same default on an ordinary conversation is the configured one.
    #[test]
    fn a_conversation_with_room_keeps_the_configured_output_budget() {
        let mut cfg = minimal_config();
        cfg.context_window = 1_000_000;
        cfg.max_completion_tokens = Some(262_144);
        let client = SamplingClient::new(cfg).expect("client should build");

        let mut request =
            ConversationRequest::from_items(vec![xai_grok_sampling_types::ConversationItem::user(
                "hello",
            )]);
        client
            .apply_conversation_defaults(&mut request)
            .expect("defaults apply");
        assert_eq!(request.max_output_tokens, Some(262_144));
    }

    /// The banner a user reads is this message, so a rejected payload has to
    /// say WHICH field it rejected. Both wire surfaces are covered: a chunk
    /// (derived struct, positioned error) and a Responses event (internally
    /// tagged, so serde buffers it and drops the position).
    #[test]
    fn a_rejected_payload_names_the_field_that_failed() {
        let chunk = from_sse_payload::<ChatCompletionChunk>(
            r#"{"id":"c","object":"chat.completion.chunk","created":0,"model":"m",
                "choices":[{"index":0,"delta":{"content":[]}}]}"#,
        )
        .expect_err("an array where content wants a string must be rejected");
        assert!(
            chunk.to_string().contains("choices[0].delta.content"),
            "chunk error must name the field: {chunk}"
        );

        // An internally tagged event gets no path from serde. The message
        // falls back to where the payload's nulls are — the thing that
        // makes a bare "expected a sequence" actionable.
        let event = from_sse_payload::<rs::ResponseStreamEvent>(
            r#"{"type":"response.created","sequence_number":0,
                "response":{"id":"r","object":"response","created_at":0,"model":"m",
                            "status":"in_progress","output":null}}"#,
        )
        .expect_err("a null output list must be rejected by the strict parse");
        let event = event.to_string();
        assert!(
            event.contains("response.output"),
            "event error must locate the null: {event}"
        );
        assert!(
            event.contains("invalid type: null"),
            "and must keep serde's own reason: {event}"
        );
    }

    /// The same event the strict parse rejects above must come back alive from
    /// the retry, so naming the failure never replaces surviving it.
    #[test]
    fn a_null_list_is_rescued_on_every_surface() {
        let event = parse_sse_event::<rs::ResponseStreamEvent>(
            r#"{"type":"response.created","sequence_number":0,
                "response":{"id":"r","object":"response","created_at":0,"model":"m",
                            "status":"in_progress","output":null,"tools":null}}"#,
        )
        .expect("responses: a null output list must be rescued");
        assert!(matches!(event, rs::ResponseStreamEvent::ResponseCreated(_)));

        let chunk = parse_sse_event::<ChatCompletionChunk>(
            r#"{"id":"c","object":"chat.completion.chunk","created":0,"model":"m",
                "choices":null,"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        )
        .expect("chat completions: a null choices list must be rescued");
        assert!(chunk.choices.is_empty());
        assert_eq!(chunk.usage.map(|u| u.total_tokens), Some(3));

        let start = parse_sse_event::<messages::MessageStreamEvent>(
            r#"{"type":"message_start","message":{"id":"m","type":"message","role":"assistant",
                "content":null,"model":"m","stop_reason":null,
                "usage":{"input_tokens":1,"output_tokens":0}}}"#,
        )
        .expect("messages: a null content list must be rescued");
        assert!(matches!(
            start,
            messages::MessageStreamEvent::MessageStart { .. }
        ));
    }

    /// Every field a synthesized frame may omit must round-trip. A Go gateway
    /// builds these frames itself rather than forwarding the provider's. It
    /// carries every unset slice as `null`, leaves `status` off the response
    /// object, announces a reasoning item before its `summary` exists. It
    /// stamps a message item's `status` only once the item is done.
    #[test]
    fn a_synthesized_frame_missing_required_fields_is_rescued() {
        let created = parse_sse_event::<rs::ResponseStreamEvent>(
            r#"{"type":"response.created","sequence_number":0,"response":{
                "id":"chatcmpl-x","object":"","created_at":1792078655,
                "completed_at":null,"error":null,"incomplete_details":null,
                "instructions":null,"max_output_tokens":null,"max_tool_calls":null,
                "metadata":null,"model":"","output":null,"previous_response_id":null,
                "prompt_cache_key":null,"reasoning":null,"safety_identifier":null,
                "service_tier":null,"tools":null,"usage":null,
                "extra_fields":{"request_type":"","routing_info":{},"latency":0}}}"#,
        )
        .expect("a statusless created frame must be rescued");
        assert!(matches!(
            created,
            rs::ResponseStreamEvent::ResponseCreated(_)
        ));

        let reasoning = parse_sse_event::<rs::ResponseStreamEvent>(
            r#"{"type":"response.output_item.added","sequence_number":2,"output_index":0,
                "item":{"id":"msg_x_reasoning","type":"reasoning","role":"assistant",
                        "content":[]}}"#,
        )
        .expect("a reasoning item with no summary must be rescued");
        assert!(matches!(
            reasoning,
            rs::ResponseStreamEvent::ResponseOutputItemAdded(_)
        ));

        let message = parse_sse_event::<rs::ResponseStreamEvent>(
            r#"{"type":"response.output_item.added","sequence_number":3,"output_index":1,
                "item":{"id":"msg_x_item_1","type":"message","role":"assistant",
                        "content":[]}}"#,
        )
        .expect("a message item with no status must be rescued");
        assert!(matches!(
            message,
            rs::ResponseStreamEvent::ResponseOutputItemAdded(_)
        ));

        // The summary streams one part per reasoning item, so the part index
        // is the first one and the event names only the item.
        for (event_type, data) in [
            (
                "response.reasoning_summary_text.delta",
                r#"{"type":"response.reasoning_summary_text.delta","sequence_number":3,
                    "output_index":0,"item_id":"msg_x_reasoning","delta":"The"}"#,
            ),
            (
                "response.reasoning_summary_text.done",
                r#"{"type":"response.reasoning_summary_text.done","sequence_number":4,
                    "output_index":0,"item_id":"msg_x_reasoning","text":"The gist"}"#,
            ),
        ] {
            parse_sse_event::<rs::ResponseStreamEvent>(data)
                .unwrap_or_else(|e| panic!("{event_type} with no summary_index: {e}"));
        }
    }

    /// One frame of each shape a gateway synthesizes, repaired end to end.
    /// Each fixture is a real frame trimmed to the fields that matter: one
    /// `null` where a list belongs, one missing `status`, one reasoning item.
    /// This holds before its `summary` exists, one summary event with no part
    /// index, and one `null` where a required sub-object belongs. Together
    /// they are every omission a captured 1779-frame stream from the gateway
    /// contained.
    #[test]
    fn every_synthesized_omission_is_repaired() {
        for (label, data) in [
            (
                "created with null lists and no status",
                r#"{"type":"response.created","sequence_number":0,"response":{
                    "id":"r","object":"","created_at":1,"completed_at":null,
                    "error":null,"incomplete_details":null,"instructions":null,
                    "max_output_tokens":null,"max_tool_calls":null,"metadata":null,
                    "model":"","output":null,"previous_response_id":null,
                    "prompt_cache_key":null,"reasoning":null,"safety_identifier":null,
                    "service_tier":null,"tools":null,"usage":null}}"#,
            ),
            (
                "reasoning item announced before its summary",
                r#"{"type":"response.output_item.added","sequence_number":2,"output_index":0,
                    "item":{"id":"r1","type":"reasoning","role":"assistant","content":[]}}"#,
            ),
            (
                "message item before its status",
                r#"{"type":"response.output_item.added","sequence_number":3,"output_index":1,
                    "item":{"id":"m1","type":"message","role":"assistant","content":[]}}"#,
            ),
            (
                "summary delta with no part index",
                r#"{"type":"response.reasoning_summary_text.delta","sequence_number":4,
                    "output_index":0,"item_id":"r1","delta":"The"}"#,
            ),
            (
                "completed with a nested item and a null details object",
                r#"{"type":"response.completed","sequence_number":5,"response":{
                    "id":"r","object":"","created_at":1,"model":"m","status":"completed",
                    "output":[{"id":"r1","type":"reasoning","role":"assistant","content":[]}],
                    "completed_at":null,"error":null,"incomplete_details":null,
                    "instructions":null,"max_output_tokens":null,"max_tool_calls":null,
                    "metadata":null,"previous_response_id":null,"prompt_cache_key":null,
                    "reasoning":null,"safety_identifier":null,"service_tier":null,
                    "tools":null,
                    "usage":{"input_tokens":1,
                             "input_tokens_details":{"cached_tokens":0},
                             "output_tokens":1,"output_tokens_details":null,
                             "total_tokens":2}}}"#,
            ),
        ] {
            deserialize_response_event(data)
                .unwrap_or_else(|e| panic!("{label} must be rescued: {e}"));
        }
    }

    /// A sub-object the schema types as required, and the gateway sends as
    /// `null`, is replaced by the object it stands for. The replacement
    /// carries the sub-object's own required fields, or the parse still fails.
    /// Both usage breakdowns are covered: the gateway omits either.
    #[test]
    fn a_null_required_object_becomes_the_empty_one() {
        let mut value = serde_json::json!({
            "usage": {
                "input_tokens": 297,
                "input_tokens_details": null,
                "output_tokens": 100,
                "output_tokens_details": null,
                "total_tokens": 397
            }
        });
        assert!(null_lists_as_empty(&mut value));
        assert_eq!(
            value.pointer("/usage/input_tokens_details/cached_tokens"),
            Some(&serde_json::json!(0))
        );
        assert_eq!(
            value.pointer("/usage/output_tokens_details/reasoning_tokens"),
            Some(&serde_json::json!(0))
        );
    }

    /// An index the event states is its own.
    #[test]
    fn a_stated_index_is_never_overwritten() {
        let mut value = serde_json::json!({
            "type": "response.reasoning_summary_text.delta",
            "sequence_number": 3,
            "output_index": 0,
            "item_id": "r",
            "summary_index": 2,
            "delta": "x"
        });
        assert!(!synthesized_fields_filled(&mut value));
        assert_eq!(
            value.pointer("/summary_index").and_then(|v| v.as_u64()),
            Some(2)
        );
    }

    /// A terminal frame carries its items inside `response.output`, not on a
    /// top-level `item`, so a repair keyed only on the latter would miss them.
    #[test]
    fn nested_output_items_are_filled_too() {
        let mut value = serde_json::json!({
            "type": "response.incomplete",
            "response": {
                "id": "chatcmpl-x", "created_at": 1, "model": "m",
                "status": "incomplete",
                "output": [
                    {"id": "r", "type": "reasoning", "role": "assistant", "content": []},
                    {"id": "m", "type": "message", "role": "assistant", "content": []}
                ]
            }
        });
        assert!(synthesized_fields_filled(&mut value));
        assert_eq!(
            value.pointer("/response/output/0/summary"),
            Some(&serde_json::json!([]))
        );
        assert_eq!(
            value
                .pointer("/response/output/1/status")
                .and_then(|v| v.as_str()),
            Some("incomplete")
        );
    }

    /// A status the payload carries is its own, and an unknown event type
    /// states nothing about the response.
    #[test]
    fn a_response_status_is_never_overwritten() {
        let mut stated = serde_json::json!({
            "type": "response.completed",
            "response": {"id": "r", "created_at": 1, "model": "m", "status": "incomplete"}
        });
        assert!(!synthesized_fields_filled(&mut stated));
        assert_eq!(
            stated.pointer("/response/status"),
            Some(&serde_json::json!("incomplete"))
        );

        let mut unknown = serde_json::json!({
            "type": "response.some_future_event",
            "response": {"id": "r", "created_at": 1, "model": "m"}
        });
        assert!(!synthesized_fields_filled(&mut unknown));
        assert!(unknown.pointer("/response/status").is_none());
    }

    #[test]
    fn a_terminal_frame_states_its_own_outcome() {
        for (event_type, expected) in [
            ("response.completed", "completed"),
            ("response.failed", "failed"),
            ("response.incomplete", "incomplete"),
            ("response.in_progress", "in_progress"),
        ] {
            let mut value = serde_json::json!({
                "type": event_type,
                "response": {"id": "r", "created_at": 1, "model": "m"}
            });
            assert!(
                synthesized_fields_filled(&mut value),
                "{event_type} must be filled in"
            );
            assert_eq!(
                value.pointer("/response/status").and_then(|v| v.as_str()),
                Some(expected),
                "{event_type} must resolve to {expected}"
            );
        }
    }

    /// A value the payload states is kept, on both an item and the response.
    #[test]
    fn a_stated_item_field_is_never_overwritten() {
        let mut value = serde_json::json!({
            "type": "response.output_item.done",
            "item": {
                "id": "m", "type": "message", "role": "assistant",
                "content": [], "status": "completed"
            }
        });
        assert!(!synthesized_fields_filled(&mut value));
        assert_eq!(
            value.pointer("/item/status").and_then(|v| v.as_str()),
            Some("completed")
        );

        let mut reasoning = serde_json::json!({
            "type": "response.output_item.done",
            "item": {
                "id": "r", "type": "reasoning", "role": "assistant",
                "content": [], "summary": [{"type": "summary_text", "text": "done"}]
            }
        });
        assert!(!synthesized_fields_filled(&mut reasoning));
        assert_eq!(
            reasoning
                .pointer("/item/summary/0/text")
                .and_then(|v| v.as_str()),
            Some("done")
        );
    }

    #[test]
    fn splice_extra_tool_entries_extends_existing_tools_array() {
        let mut body = serde_json::json!({ "tools": [{ "type": "function" }] });
        splice_extra_tool_entries(&mut body, vec![serde_json::json!({ "type": "web_search" })]);
        assert_eq!(
            body.get("tools"),
            Some(&serde_json::json!([{ "type": "function" }, { "type": "web_search" }]))
        );
    }

    #[test]
    fn splice_extra_tool_entries_creates_tools_array_when_absent() {
        let mut body = serde_json::json!({});
        splice_extra_tool_entries(&mut body, vec![serde_json::json!({ "type": "web_search" })]);
        assert_eq!(
            body.get("tools"),
            Some(&serde_json::json!([{ "type": "web_search" }]))
        );
    }

    #[test]
    fn splice_extra_tool_entries_noop_when_empty() {
        let mut body = serde_json::json!({ "tools": [{ "type": "function" }] });
        splice_extra_tool_entries(&mut body, vec![]);
        assert_eq!(
            body.get("tools"),
            Some(&serde_json::json!([{ "type": "function" }]))
        );
    }

    #[test]
    fn stream_collect_error_preserves_should_retry() {
        let info = SamplingErrorInfo {
            kind: crate::events::SamplingErrorKind::Api,
            status_code: Some(529),
            message: "Overloaded".into(),
            is_retryable: true,
            retry_after_secs: Some(3),
            should_retry: Some(false),
            error_code: Some(ApiErrorCode::InvalidImage),
            model_metadata: None,
            empty_response_context: None,
            doom_loop_triggers: None,
            doom_loop_aborted_at_chunk: None,
            output_rate: None,
            credential: xai_grok_sampling_types::SentCredential::Unknown,
        };
        // SamplingError is not PartialEq (it carries request/serde errors), so destructure once and compare all fields in a single assert
        let SamplingError::Api {
            status,
            message,
            model_metadata,
            retry_after_secs,
            should_retry,
            error_code,
        } = stream_collect_error(info)
        else {
            panic!("expected Api");
        };
        assert_eq!(
            (
                status.as_u16(),
                message.as_str(),
                model_metadata.is_none(),
                retry_after_secs,
                should_retry,
                error_code,
            ),
            (
                529,
                "Overloaded",
                true,
                Some(3),
                Some(false),
                Some(ApiErrorCode::InvalidImage)
            ),
        );
    }

    fn minimal_config() -> SamplerConfig {
        SamplerConfig {
            api_key: Some("test-key".to_string()),
            base_url: "https://example.test".to_string(),
            model: "test-model".to_string(),
            context_window: 8192,
            ..Default::default()
        }
    }

    /// The serialized StreamingChatRequest flattens all ChatCompletionRequest fields at top level.
    /// The wrapper adds `stream: true` and `stream_options.include_usage: true`.
    #[test]
    fn streaming_chat_request_serializes_correctly() {
        let request = ChatCompletionRequest {
            model: Some("test-model".into()),
            messages: vec![ChatRequestMessage::user("hello")],
            temperature: Some(0.7),
            max_tokens: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            user: None,
            tools: None,
            tool_choice: None,
            search_parameters: None,
            response_format: None,
            reasoning_effort: None,
            x_grok_conv_id: None,
            x_grok_req_id: None,
            x_grok_session_id: None,
            x_grok_turn_idx: None,
            x_grok_transient_retry: None,
            x_grok_agent_id: None,
            x_grok_deployment_id: None,
            x_grok_user_id: None,
            trace: None,
            traceparent: None,
        };

        let wrapper = StreamingChatRequest {
            inner: &request,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
        };

        let json: serde_json::Value = serde_json::to_value(&wrapper).unwrap();
        let obj = json.as_object().unwrap();

        assert_eq!(obj.get("stream").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            obj.get("stream_options")
                .and_then(|v| v.get("include_usage"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(
            !obj.keys().any(|k| k.starts_with("x_grok_")),
            "x_grok_* are header fields and must never serialize into the body: {:?}",
            obj.keys().collect::<Vec<_>>()
        );
        assert!(
            obj.get("traceparent").is_none(),
            "traceparent rides the span, never the body"
        );

        assert!(
            obj.get("inner").is_none(),
            "inner field should be flattened"
        );
        assert_eq!(
            obj.get("model").and_then(|v| v.as_str()),
            Some("test-model")
        );
        assert!(obj.get("messages").is_some());
        let temp = obj.get("temperature").and_then(|v| v.as_f64()).unwrap();
        assert!((temp - 0.7).abs() < 0.001, "temperature should be ~0.7");

        assert!(obj.get("max_tokens").is_none());
        assert!(obj.get("tools").is_none());
    }

    const EMPTY_RESPONSE_JSON: &str = r#"{"id":"resp","object":"response","created_at":0,"model":"test-model","status":"completed","output":[],"usage":{"input_tokens":0,"input_tokens_details":{"cached_tokens":0},"output_tokens":0,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":0}}"#;

    async fn capture_response_body(streaming: bool) -> serde_json::Value {
        let (body_tx, body_rx) = oneshot::channel();
        let body_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(body_tx)));
        let app = Router::new().route(
            "/v1/responses",
            post(move |body: Bytes| {
                let body_tx = body_tx.clone();
                async move {
                    let _ = body_tx.lock().unwrap().take().unwrap().send(body);
                    if streaming {
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from("data: [DONE]\n\n"))
                            .unwrap()
                    } else {
                        axum::response::Response::builder()
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(EMPTY_RESPONSE_JSON))
                            .unwrap()
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = SamplingClient::new(SamplerConfig {
            base_url: format!("http://{addr}/v1"),
            api_backend: ApiBackend::Responses,
            extra_response_includes: vec!["no_inline_citations".to_owned()],
            ..minimal_config()
        })
        .unwrap();
        let mut request = rs::CreateResponse {
            input: rs::InputParam::Text("hi".to_owned()),
            include: Some(vec![rs::IncludeEnum::ReasoningEncryptedContent]),
            tools: Some(vec![rs::Tool::WebSearch(rs::WebSearchTool::default())]),
            ..Default::default()
        };
        let mut wrapper = CreateResponseWrapper::new(request.clone());
        wrapper.extra_tool_entries = vec![serde_json::json!({"type": "x_search"})];
        if streaming {
            let (_stream, _model_metadata, _doom_loop_collector) = client
                .create_response_stream(wrapper)
                .await
                .expect("streaming request should succeed");
        } else {
            request.tools = None;
            client
                .create_response(CreateResponseWrapper::new(request))
                .await
                .expect("unary request should succeed");
        }
        let body = body_rx.await.unwrap();
        server.abort();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn response_call_sites_emit_final_includes_and_stream_fields() {
        let unary = capture_response_body(false).await;
        assert_eq!(
            Some(&serde_json::json!([
                "reasoning.encrypted_content",
                "no_inline_citations"
            ])),
            unary.get("include"),
        );

        let stream = capture_response_body(true).await;
        assert_eq!(
            Some(&serde_json::json!([
                "reasoning.encrypted_content",
                "no_inline_citations"
            ])),
            stream.get("include"),
        );
        assert_eq!(Some(true), stream.get("stream").and_then(|v| v.as_bool()));
        assert!(
            stream
                .get("tools")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .any(|tool| tool.get("type") == Some(&serde_json::json!("x_search")))
        );
    }

    const EMPTY_CHAT_COMPLETION_JSON: &str =
        r#"{"id":"chat","object":"chat.completion","created":0,"model":"test-model","choices":[]}"#;
    const EMPTY_MESSAGE_JSON: &str = r#"{"id":"msg","type":"message","role":"assistant","content":[],"model":"test-model","stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0}}"#;

    /// One conversation request through `backend` (unary or SSE) against a mock
    /// that hands back the request's headers and raw body.
    async fn capture_request(
        backend: ApiBackend,
        streaming: bool,
        request_compression: RequestCompression,
        input: &str,
    ) -> (axum::http::HeaderMap, Bytes) {
        use xai_grok_sampling_types::{ContentPart, ConversationItem, UserItem};

        let (content_type, reply) = match (streaming, &backend) {
            (true, _) => ("text/event-stream", "data: [DONE]\n\n"),
            (false, ApiBackend::Responses) => ("application/json", EMPTY_RESPONSE_JSON),
            (false, ApiBackend::ChatCompletions) => {
                ("application/json", EMPTY_CHAT_COMPLETION_JSON)
            }
            (false, ApiBackend::Messages) => ("application/json", EMPTY_MESSAGE_JSON),
            (false, ApiBackend::Ollama) => unreachable!("capture_request does not cover Ollama"),
        };
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
        let handler = post(move |headers: axum::http::HeaderMap, body: Bytes| {
            let tx = tx.clone();
            async move {
                let _ = tx.lock().unwrap().take().unwrap().send((headers, body));
                axum::response::Response::builder()
                    .header("content-type", content_type)
                    .body(axum::body::Body::from(reply))
                    .unwrap()
            }
        });
        let app = Router::new()
            .route("/v1/chat/completions", handler.clone())
            .route("/v1/responses", handler.clone())
            .route("/v1/messages", handler);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = SamplingClient::new(SamplerConfig {
            base_url: format!("http://{addr}/v1"),
            api_backend: backend.clone(),
            request_compression,
            ..minimal_config()
        })
        .unwrap();
        let request = ConversationRequest {
            items: vec![ConversationItem::User(UserItem {
                content: vec![ContentPart::Text {
                    text: Arc::from(input),
                }],
                ..Default::default()
            })],
            ..Default::default()
        };
        let sent = match (streaming, &backend) {
            (false, ApiBackend::ChatCompletions) => client.conversation(request).await.map(drop),
            (true, ApiBackend::ChatCompletions) => {
                client.conversation_stream(request).await.map(drop)
            }
            (false, ApiBackend::Responses) => {
                client.conversation_responses(request).await.map(drop)
            }
            (true, ApiBackend::Responses) => client
                .conversation_stream_responses(request)
                .await
                .map(drop),
            (false, ApiBackend::Messages) => client.conversation_messages(request).await.map(drop),
            (true, ApiBackend::Messages) => {
                client.conversation_stream_messages(request).await.map(drop)
            }
            (_, ApiBackend::Ollama) => unreachable!("capture_request does not cover Ollama"),
        };
        sent.unwrap_or_else(|e| panic!("{backend:?} streaming={streaming}: {e}"));
        let captured = rx.await.unwrap();
        server.abort();
        captured
    }

    fn large_input() -> String {
        "x".repeat(2 * crate::request_compression::MIN_COMPRESS_BYTES)
    }

    /// Text zstd cannot shrink by itself, so only a delta makes it small.
    fn incompressible_text(seed: u64, len: usize) -> String {
        let mut state = seed;
        let mut out = String::with_capacity(len);
        while out.len() < len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            out.push_str(&format!("{:016x} ", state));
        }
        out
    }

    struct RelayHit {
        wire_len: usize,
        base: Option<String>,
        status: u16,
        plain: Option<String>,
    }

    async fn delta_relay() -> (
        String,
        Arc<std::sync::Mutex<Vec<RelayHit>>>,
        Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let hits = Arc::new(std::sync::Mutex::new(Vec::<RelayHit>::new()));
        let store = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
            String,
            Vec<u8>,
        >::new()));
        let handler = post({
            let (hits, store) = (hits.clone(), store.clone());
            move |headers: axum::http::HeaderMap, body: Bytes| {
                let (hits, store) = (hits.clone(), store.clone());
                async move {
                    let base = header(&headers, BASE_HEADER.parse().unwrap()).map(str::to_owned);
                    let zstd = header(&headers, CONTENT_ENCODING) == Some("zstd");
                    let base_body = base.as_ref().map(|h| store.lock().unwrap().get(h).cloned());
                    let (status, plain) = match base_body {
                        Some(None) => (409, None),
                        Some(Some(base)) => {
                            let mut decoder =
                                zstd::stream::read::Decoder::with_ref_prefix(&body[..], &base)
                                    .unwrap();
                            decoder.window_log_max(31).unwrap();
                            let mut out = Vec::new();
                            std::io::Read::read_to_end(&mut decoder, &mut out).unwrap();
                            (200, Some(out))
                        }
                        None if zstd => (200, Some(zstd::decode_all(&body[..]).unwrap())),
                        None => (200, Some(body.to_vec())),
                    };
                    if let Some(plain) = &plain
                        && header(&headers, DELTA_HEADER.parse().unwrap()).is_some()
                    {
                        store
                            .lock()
                            .unwrap()
                            .insert(crate::request_compression::sha256_hex(plain), plain.clone());
                    }
                    hits.lock().unwrap().push(RelayHit {
                        wire_len: body.len(),
                        base,
                        status,
                        plain: plain.map(|p| String::from_utf8(p).unwrap()),
                    });
                    let mut response = axum::response::Response::builder()
                        .status(status)
                        .header("content-type", "application/json")
                        .header("accept-encoding", "zstd")
                        .header(DELTA_HEADER, DELTA_VALUE);
                    if status == 409 {
                        response = response.header(BASE_MISSING_HEADER, "1");
                    }
                    let reply = if status == 409 {
                        r#"{"type":"error","error":{"type":"zstd_base_missing","message":"gone"}}"#
                    } else {
                        EMPTY_MESSAGE_JSON
                    };
                    response.body(axum::body::Body::from(reply)).unwrap()
                }
            }
        });
        let app = Router::new().route("/v1/messages", handler);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/v1"), hits, store, server)
    }

    /// The whole delta protocol against a relay: a full frame first, then a
    /// small delta on the prior body. Then a full resend after the relay
    /// forgets its bases.
    #[tokio::test]
    async fn delta_relay_receives_small_deltas_and_full_resends() {
        use xai_grok_sampling_types::{ContentPart, ConversationItem, UserItem};

        let (base_url, hits, store, server) = delta_relay().await;
        let history = incompressible_text(7, 3 * crate::request_compression::MIN_COMPRESS_BYTES);
        let user = |text: &str| {
            ConversationItem::User(UserItem {
                content: vec![ContentPart::Text {
                    text: Arc::from(text),
                }],
                ..Default::default()
            })
        };
        // A session builds a new client for each turn, so each send does too.
        let send = |items: Vec<ConversationItem>| {
            let client = SamplingClient::new(SamplerConfig {
                base_url: base_url.clone(),
                api_backend: ApiBackend::Messages,
                ..minimal_config()
            })
            .unwrap();
            async move {
                client
                    .conversation_messages(ConversationRequest {
                        items,
                        ..Default::default()
                    })
                    .await
                    .map(drop)
            }
        };

        send(vec![user(&history)]).await.expect("learns the relay");
        send(vec![user(&history), user("second turn")])
            .await
            .expect("full frame");
        send(vec![
            user(&history),
            user("second turn"),
            user("third turn"),
        ])
        .await
        .expect("delta");
        store.lock().unwrap().clear();
        send(vec![user(&history), user("fourth turn")])
            .await
            .expect("resend after a lost base");
        server.abort();

        let hits = hits.lock().unwrap();
        assert_eq!(hits.len(), 5, "learn, full, delta, 409, resend");
        assert!(hits[0].base.is_none() && hits[1].base.is_none());
        let full = &hits[1];
        let delta = &hits[2];
        assert!(
            delta.base.is_some(),
            "the third request names the second as its base"
        );
        assert_eq!(delta.status, 200);
        assert!(
            delta.plain.as_deref().unwrap().contains("third turn")
                && delta.plain.as_deref().unwrap().contains(&history[..64]),
            "the relay rebuilt the whole body"
        );
        assert!(
            delta.wire_len * 20 < full.wire_len,
            "a delta carries only the new turn: delta {} bytes, full {} bytes",
            delta.wire_len,
            full.wire_len
        );
        assert_eq!(hits[3].status, 409);
        assert!(hits[4].base.is_none(), "the resend drops the base");
        assert!(hits[4].plain.as_deref().unwrap().contains("fourth turn"));
    }

    /// RFC 7694: a server that answers with `Accept-Encoding: zstd` gets zstd
    /// bodies from the next request on, on the plain and the streaming path.
    #[tokio::test]
    async fn server_advertised_zstd_compresses_the_next_request() {
        use xai_grok_sampling_types::{ContentPart, ConversationItem, UserItem};

        for (backend, streaming) in [
            (ApiBackend::Messages, false),
            (ApiBackend::ChatCompletions, true),
        ] {
            let seen = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
            let (content_type, reply) = if streaming {
                ("text/event-stream", "data: [DONE]\n\n")
            } else {
                ("application/json", EMPTY_MESSAGE_JSON)
            };
            let handler = post({
                let seen = seen.clone();
                move |headers: axum::http::HeaderMap| {
                    let seen = seen.clone();
                    async move {
                        seen.lock()
                            .unwrap()
                            .push(header(&headers, CONTENT_ENCODING).map(str::to_owned));
                        axum::response::Response::builder()
                            .header("content-type", content_type)
                            .header("accept-encoding", "zstd")
                            .body(axum::body::Body::from(reply))
                            .unwrap()
                    }
                }
            });
            let app = Router::new()
                .route("/v1/chat/completions", handler.clone())
                .route("/v1/messages", handler);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = xai_spawn::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            let client = SamplingClient::new(SamplerConfig {
                base_url: format!("http://{addr}/v1"),
                api_backend: backend.clone(),
                ..minimal_config()
            })
            .unwrap();
            let input = large_input();
            for _ in 0..2 {
                let request = ConversationRequest {
                    items: vec![ConversationItem::User(UserItem {
                        content: vec![ContentPart::Text {
                            text: Arc::from(input.as_str()),
                        }],
                        ..Default::default()
                    })],
                    ..Default::default()
                };
                let sent = if streaming {
                    client.conversation_stream(request).await.map(drop)
                } else {
                    client.conversation_messages(request).await.map(drop)
                };
                sent.unwrap_or_else(|e| panic!("{backend:?}: {e}"));
            }
            server.abort();
            assert_eq!(
                *seen.lock().unwrap(),
                vec![None, Some("zstd".to_owned())],
                "{backend:?} streaming={streaming}"
            );
        }
    }

    /// A pinned model id reaches the wire as a plain id and a `provider` object, on every API.
    #[tokio::test]
    async fn a_pinned_model_goes_only_to_its_endpoint() {
        for backend in [
            ApiBackend::ChatCompletions,
            ApiBackend::Responses,
            ApiBackend::Messages,
        ] {
            let seen = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
            let handler = post({
                let seen = seen.clone();
                move |body: Bytes| {
                    let seen = seen.clone();
                    async move {
                        *seen.lock().unwrap() = serde_json::from_slice(&body).ok();
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from("data: [DONE]\n\n"))
                            .unwrap()
                    }
                }
            });
            let app = Router::new()
                .route("/v1/chat/completions", handler.clone())
                .route("/v1/responses", handler.clone())
                .route("/v1/messages", handler);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = xai_spawn::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            let client = SamplingClient::new(SamplerConfig {
                base_url: format!("http://{addr}/v1"),
                api_backend: backend.clone(),
                model: "deepseek/deepseek-v4.1-flash-1017#fireworks/ultrafast".to_owned(),
                ..minimal_config()
            })
            .unwrap();
            let request = large_user_request();
            let sent = match backend {
                ApiBackend::Responses => client
                    .conversation_stream_responses(request)
                    .await
                    .map(drop),
                ApiBackend::Messages => {
                    client.conversation_stream_messages(request).await.map(drop)
                }
                _ => client.conversation_stream(request).await.map(drop),
            };
            sent.unwrap_or_else(|e| panic!("{backend:?}: {e}"));
            server.abort();
            let body = seen.lock().unwrap().take().expect("a JSON body");
            assert_eq!(
                body["model"], "deepseek/deepseek-v4.1-flash-1017",
                "{backend:?}"
            );
            assert_eq!(
                body["provider"],
                serde_json::json!({
                    "order": ["fireworks/ultrafast"],
                    "allow_fallbacks": false,
                }),
                "{backend:?}"
            );
        }
    }

    fn header<'a>(headers: &'a axum::http::HeaderMap, name: HeaderName) -> Option<&'a str> {
        headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn large_user_request() -> ConversationRequest {
        use xai_grok_sampling_types::{ContentPart, ConversationItem, UserItem};
        ConversationRequest {
            items: vec![ConversationItem::User(UserItem {
                content: vec![ContentPart::Text {
                    text: Arc::from(large_input().as_str()),
                }],
                ..Default::default()
            })],
            ..Default::default()
        }
    }

    /// The record a streaming request reports of its own trip: plain at
    /// first, zstd once the server said it takes it. The streaming
    /// request also reports what a hop said about its own time.
    #[tokio::test]
    async fn a_streaming_request_reports_how_its_body_travelled() {
        use xai_grok_sampling_types::BodyEncoding;

        let handler = post(|| async {
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .header("accept-encoding", "zstd")
                .header(
                    "server-timing",
                    r#"ai-proxy;dur=12.5;desc="upstream, first byte", edge;dur=3"#,
                )
                .body(axum::body::Body::from("data: [DONE]\n\n"))
                .unwrap()
        });
        let app = Router::new().route("/v1/chat/completions", handler);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = SamplingClient::new(SamplerConfig {
            base_url: format!("http://{addr}/v1"),
            api_backend: ApiBackend::ChatCompletions,
            ..minimal_config()
        })
        .unwrap();

        let mut seen = Vec::new();
        for _ in 0..2 {
            let (_chunks, metadata) = client
                .conversation_stream(large_user_request())
                .await
                .expect("the request is answered");
            seen.push(
                metadata
                    .and_then(|metadata| metadata.transport)
                    .expect("a streaming response carries its transport record"),
            );
        }
        server.abort();

        assert_eq!(seen[0].encoding, BodyEncoding::Plain);
        assert_eq!(seen[0].plain_bytes, seen[0].wire_bytes);
        assert!(seen[0].wire_bytes as usize > large_input().len());
        assert_eq!(seen[0].saved_percent(), None);

        assert_eq!(seen[1].encoding, BodyEncoding::Zstd);
        assert_eq!(seen[1].plain_bytes, seen[0].plain_bytes);
        assert!(
            seen[1].wire_bytes * 10 < seen[1].plain_bytes,
            "a repeated letter compresses well: {} of {} bytes",
            seen[1].wire_bytes,
            seen[1].plain_bytes
        );
        assert!(seen[1].saved_percent().is_some_and(|saved| saved >= 90));

        let timing = &seen[0].server_timing;
        assert_eq!(timing.len(), 2, "{timing:?}");
        assert_eq!(timing[0].name, "ai-proxy");
        assert_eq!(timing[0].dur_ms, Some(12.5));
        assert_eq!(timing[0].desc.as_deref(), Some("upstream, first byte"));
        assert_eq!(timing[1].name, "edge");
        assert_eq!(timing[1].dur_ms, Some(3.0));
        assert_eq!(timing[1].desc, None);
    }

    /// The route table is one per process. A test that sets it builds its client under this lock.
    static ROUTE_TABLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A client built for a provider with a chain sends to the first hop. The
    /// hop's model prefix, header and key go with it.
    #[tokio::test]
    async fn a_provider_route_moves_the_request_to_its_first_hop() {
        use crate::provider_route::{ProviderRoute, RouteTarget, set_provider_routes};

        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
        let handler = post(move |headers: axum::http::HeaderMap, body: Bytes| {
            let tx = tx.clone();
            async move {
                let _ = tx.lock().unwrap().take().unwrap().send((headers, body));
                axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from("data: [DONE]\n\n"))
                    .unwrap()
            }
        });
        // Only the hop's path exists.
        let app = Router::new().route("/bifrost/v1/chat/completions", handler);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let provider_base_url = format!("http://{addr}/provider/v1");

        let client = {
            let _table = ROUTE_TABLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut extra_headers = IndexMap::new();
            extra_headers.insert("x-hop".to_owned(), "on".to_owned());
            set_provider_routes(vec![ProviderRoute {
                provider_id: "openrouter".to_owned(),
                provider_base_url: provider_base_url.clone(),
                target: Ok(RouteTarget {
                    base_url: format!("http://{addr}/bifrost/v1"),
                    model_prefix: "openrouter/".to_owned(),
                    extra_headers,
                    env_http_headers: IndexMap::new(),
                    api_key: Some("hop-key".to_owned()),
                }),
                hop_names: vec!["Bifrost".to_owned()],
            }]);
            SamplingClient::new(SamplerConfig {
                // The trailing slash and the case differ from the table's entry. The match ignores both.
                base_url: format!("HTTP://{addr}/provider/v1/"),
                api_backend: ApiBackend::ChatCompletions,
                model: "deepseek/deepseek-chat".to_owned(),
                ..minimal_config()
            })
            .expect("the route resolves")
        };
        let (_chunks, _metadata) = client
            .conversation_stream(large_user_request())
            .await
            .expect("the hop answers");
        let (headers, body) = rx.await.expect("the hop got the request");
        server.abort();

        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["model"], "openrouter/deepseek/deepseek-chat");
        assert_eq!(header(&headers, "x-hop".parse().unwrap()), Some("on"));
        assert_eq!(
            header(&headers, xai_grok_net::header::AUTHORIZATION),
            Some("Bearer hop-key")
        );
    }

    /// A chain that cannot resolve sends nothing, and says why.
    #[test]
    fn a_broken_provider_route_refuses_the_client() {
        use crate::provider_route::{ProviderRoute, set_provider_routes};

        let _table = ROUTE_TABLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set_provider_routes(vec![ProviderRoute {
            provider_id: "openrouter".to_owned(),
            provider_base_url: "http://127.0.0.1:9/broken/v1".to_owned(),
            target: Err("relay `nas` has no `routes.bifrost` entry".to_owned()),
            hop_names: Vec::new(),
        }]);
        let refusal = SamplingClient::new(SamplerConfig {
            base_url: "http://127.0.0.1:9/broken/v1".to_owned(),
            ..minimal_config()
        })
        .err()
        .expect("a broken chain refuses the client");
        let text = refusal.to_string();
        assert!(
            matches!(refusal, SamplingError::EndpointNotAllowed(_)),
            "{text}"
        );
        assert!(text.contains("models.providers.openrouter.hops"), "{text}");
        assert!(text.contains("routes.bifrost"), "{text}");
    }

    #[tokio::test]
    async fn every_chat_route_compresses_large_bodies_when_configured() {
        let input = large_input();
        for backend in [
            ApiBackend::ChatCompletions,
            ApiBackend::Responses,
            ApiBackend::Messages,
        ] {
            for streaming in [false, true] {
                let route = format!("{backend:?} streaming={streaming}");
                let (headers, body) =
                    capture_request(backend.clone(), streaming, RequestCompression::Zstd, &input)
                        .await;
                assert_eq!(Some("zstd"), header(&headers, CONTENT_ENCODING), "{route}");
                assert_eq!(
                    Some("application/json"),
                    header(&headers, CONTENT_TYPE),
                    "{route}: the encoding wraps a JSON body"
                );
                // cli-chat-proxy rejects a zstd body it cannot attribute from headers.
                assert!(
                    header(&headers, HeaderName::from_static("x-grok-model-override"))
                        .is_some_and(|model| !model.is_empty()),
                    "{route}: a compressed body must carry the model override"
                );
                assert!(
                    body.len() < input.len() / 10,
                    "{route}: zstd body should shrink the padding"
                );
                let decoded = String::from_utf8(zstd::decode_all(body.as_ref()).unwrap()).unwrap();
                serde_json::from_str::<serde_json::Value>(&decoded).expect("decoded body is JSON");
                assert!(decoded.contains(&input), "{route}: payload lost");
            }
        }
    }

    /// Bodies past the offload threshold compress on the blocking pool; the
    /// wire result must be indistinguishable from the inline path.
    #[tokio::test]
    async fn offloaded_large_body_compresses_like_the_inline_path() {
        let input = "y".repeat(3 * 1024 * 1024);
        let (headers, body) = capture_request(
            ApiBackend::Responses,
            false,
            RequestCompression::Zstd,
            &input,
        )
        .await;
        assert_eq!(Some("zstd"), header(&headers, CONTENT_ENCODING));
        let decoded = String::from_utf8(zstd::decode_all(body.as_ref()).unwrap()).unwrap();
        assert!(decoded.contains(&input), "payload lost on the offload path");
    }

    #[tokio::test]
    async fn small_body_is_sent_plain_even_when_configured() {
        let (headers, body) = capture_request(
            ApiBackend::Responses,
            false,
            RequestCompression::Zstd,
            "small-plain-body",
        )
        .await;
        assert_eq!(None, header(&headers, CONTENT_ENCODING));
        assert_eq!(Some("application/json"), header(&headers, CONTENT_TYPE));
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .contains("small-plain-body")
        );
    }

    #[tokio::test]
    async fn large_body_stays_plain_when_not_configured() {
        let input = large_input();
        let (headers, body) = capture_request(
            ApiBackend::Responses,
            true,
            RequestCompression::Auto,
            &input,
        )
        .await;
        assert_eq!(None, header(&headers, CONTENT_ENCODING));
        assert_eq!(Some("application/json"), header(&headers, CONTENT_TYPE));
        assert!(std::str::from_utf8(&body).unwrap().contains(&input));
    }

    #[test]
    fn append_response_includes_preserves_typed_values_and_deduplicates() {
        let typed = [
            "reasoning.encrypted_content",
            "web_search_call.action.sources",
        ];
        let mut body = serde_json::json!({ "include": typed });
        append_response_includes(
            &mut body,
            &[
                "no_inline_citations".to_owned(),
                "no_inline_citations".to_owned(),
            ],
        );
        assert_eq!(
            Some(&serde_json::json!([
                "reasoning.encrypted_content",
                "web_search_call.action.sources",
                "no_inline_citations",
            ])),
            body.get("include"),
        );

        let mut unchanged = serde_json::json!({ "include": typed });
        let expected = unchanged.clone();
        append_response_includes(&mut unchanged, &[]);
        assert_eq!(expected, unchanged);

        for mut body in [
            serde_json::json!({}),
            serde_json::json!({ "include": null }),
        ] {
            append_response_includes(&mut body, &["no_inline_citations".to_owned()]);
            assert_eq!(
                Some(&serde_json::json!(["no_inline_citations"])),
                body.get("include")
            );
        }
    }

    #[test]
    fn extract_retry_after_parses_seconds() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(xai_grok_net::header::RETRY_AFTER, "30".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(30));
    }

    #[test]
    fn extract_retry_after_caps_at_120() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(xai_grok_net::header::RETRY_AFTER, "3600".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(120));
    }

    #[test]
    fn extract_retry_after_zero_is_valid() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(xai_grok_net::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(0));
    }

    #[test]
    fn extract_retry_after_ignores_http_date() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(
            xai_grok_net::header::RETRY_AFTER,
            "Fri, 31 Dec 2025 23:59:59 GMT".parse().unwrap(),
        );
        assert_eq!(extract_retry_after(&headers), None);
    }

    #[test]
    fn extract_retry_after_none_when_missing() {
        let headers = xai_grok_net::header::HeaderMap::new();
        assert_eq!(extract_retry_after(&headers), None);
    }

    /// A token bucket answers a breach with the whole window, while its own
    /// reset says when the tokens come back. The sooner one is the wait.
    #[test]
    fn a_token_bucket_reset_beats_the_whole_window() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(xai_grok_net::header::RETRY_AFTER, "60".parse().unwrap());
        headers.insert("x-ratelimit-reset-tokens-minute", "12.4".parse().unwrap());
        assert_eq!(
            extract_retry_after(&headers),
            Some(13),
            "fractions round up"
        );
    }

    /// Several token buckets can be breached at once. The request bucket is
    /// not one of them and must not shorten a token wait.
    #[test]
    fn the_soonest_token_bucket_wins_and_requests_are_ignored() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(
            "x-ratelimit-reset-uncached-tokens-minute",
            "18s".parse().unwrap(),
        );
        headers.insert("x-ratelimit-reset-tokens-day", "4000".parse().unwrap());
        headers.insert("x-ratelimit-reset-requests-minute", "1".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(18));
    }

    #[test]
    fn a_token_reset_alone_is_the_wait() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert("x-ratelimit-reset-tokens-minute", "7".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(7));
    }

    #[test]
    fn an_unparseable_token_reset_leaves_retry_after_alone() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert(xai_grok_net::header::RETRY_AFTER, "45".parse().unwrap());
        headers.insert("x-ratelimit-reset-tokens-minute", "soon".parse().unwrap());
        assert_eq!(extract_retry_after(&headers), Some(45));
    }

    #[test]
    fn extract_should_retry_true() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert("x-should-retry", "true".parse().unwrap());
        assert_eq!(extract_should_retry(&headers), Some(true));
    }

    #[test]
    fn extract_should_retry_true_case_insensitive() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert("x-should-retry", "TRUE".parse().unwrap());
        assert_eq!(extract_should_retry(&headers), Some(true));
    }

    #[test]
    fn extract_should_retry_false() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert("x-should-retry", "false".parse().unwrap());
        assert_eq!(extract_should_retry(&headers), Some(false));
    }

    #[test]
    fn extract_should_retry_unknown_value_is_none() {
        let mut headers = xai_grok_net::header::HeaderMap::new();
        headers.insert("x-should-retry", "banana".parse().unwrap());
        assert_eq!(extract_should_retry(&headers), None);
    }

    #[test]
    fn extract_should_retry_absent_is_none() {
        let headers = xai_grok_net::header::HeaderMap::new();
        assert_eq!(extract_should_retry(&headers), None);
    }

    #[test]
    fn new_with_minimal_config_succeeds() {
        let client = SamplingClient::new(minimal_config()).expect("client should construct");
        assert_eq!(client.api_backend(), ApiBackend::ChatCompletions);
    }

    #[test]
    fn a_blank_base_url_is_refused_before_any_request() {
        for blank in ["", "   "] {
            let mut cfg = minimal_config();
            cfg.base_url = blank.to_string();
            cfg.api_backend = ApiBackend::Messages;
            match SamplingClient::new(cfg) {
                Err(SamplingError::InvalidConfiguration(msg)) => {
                    assert!(msg.contains("base_url"), "{msg}");
                }
                Err(other) => panic!("wrong error for {blank:?}: {other}"),
                Ok(_) => panic!("a blank base_url must not build a client"),
            }
        }
    }

    #[test]
    fn an_endpoint_nobody_allowed_is_refused_before_any_request() {
        for url in [
            "https://cli-chat-proxy.grok.alt/v1",
            "https://api.example.alt/v1",
            "https://api.anthropic.com/v1",
        ] {
            let mut cfg = minimal_config();
            cfg.base_url = url.to_string();
            match SamplingClient::new(cfg) {
                Err(SamplingError::EndpointNotAllowed(msg)) => {
                    assert!(msg.contains("allowed_endpoints"), "{msg}");
                }
                Err(other) => panic!("wrong error for {url}: {other}"),
                Ok(_) => panic!("{url} is in no allowlist and must not build a client"),
            }
        }
    }

    #[test]
    fn apply_env_http_headers_resolves_trims_skips_and_overrides() {
        let mut map = IndexMap::new();
        map.insert("x-tenant-token".to_string(), "TENANT".to_string());
        map.insert("x-blank".to_string(), "BLANK".to_string());
        map.insert("x-missing".to_string(), "MISSING".to_string());
        map.insert("x-override".to_string(), "OVERRIDE".to_string());
        map.insert("x invalid".to_string(), "INVALID".to_string());

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-override"),
            HeaderValue::from_static("static"),
        );

        apply_env_http_headers(
            &map,
            |var| match var {
                // Leading space and trailing newline exercise trimming
                "TENANT" => Some(" tenant-secret\n".to_string()),
                "BLANK" => Some("   ".to_string()),
                "OVERRIDE" => Some("from-env".to_string()),
                "INVALID" => Some("value".to_string()),
                _ => None,
            },
            &mut headers,
        );

        assert_eq!(headers.get("x-tenant-token").unwrap(), "tenant-secret");
        assert!(headers.get("x-blank").is_none());
        assert!(headers.get("x-missing").is_none());
        // A resolved env value overrides an existing header of the same name.
        assert_eq!(headers.get("x-override").unwrap(), "from-env");
        // An invalid header name is skipped rather than panicking.
        assert!(headers.get("x invalid").is_none());
    }

    #[test]
    fn endpoint_appends_path_before_a_base_url_query_without_configured_params() {
        let template =
            EndpointTemplate::new("https://gateway.example/v1?api-version=x", &IndexMap::new());
        let url = template.url_for_path("responses");
        assert!(
            url.starts_with("https://gateway.example/v1/responses?"),
            "url: {url}"
        );
        assert!(url.contains("api-version=x"), "url: {url}");
        assert!(!url.contains("x/responses"), "url: {url}");
    }

    /// The headers a `post()` request carries on the wire, read by a loopback mock.
    async fn wire_headers(client: &SamplingClient) -> axum::http::HeaderMap {
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
        let app = Router::new().route(
            "/v1/probe",
            post(move |headers: axum::http::HeaderMap| {
                let tx = tx.clone();
                async move {
                    let _ = tx.lock().unwrap().take().unwrap().send(headers);
                    ""
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = xai_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let SentRequest { builder, .. } = client.post(format!("http://{addr}/v1/probe"));
        client.send(builder).await.expect("the mock answers");
        let headers = rx.await.unwrap();
        server.abort();
        headers
    }

    #[tokio::test]
    async fn messages_plus_anthropic_api_key_uses_x_api_key_and_not_authorization() {
        let cfg = SamplerConfig {
            api_key: Some("anthropic-key-abc123".to_string()),
            api_backend: ApiBackend::Messages,
            auth_scheme: AuthScheme::XApiKey,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        assert_eq!(header(&headers, X_API_KEY), Some("anthropic-key-abc123"));
        assert!(headers.get(AUTHORIZATION).is_none());
    }

    #[tokio::test]
    async fn messages_plus_bearer_uses_authorization_and_not_x_api_key() {
        let cfg = SamplerConfig {
            api_key: Some("bearer-key-abc123".to_string()),
            api_backend: ApiBackend::Messages,
            auth_scheme: AuthScheme::Bearer,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        assert_eq!(
            header(&headers, AUTHORIZATION),
            Some("Bearer bearer-key-abc123")
        );
        assert!(headers.get(X_API_KEY).is_none());
    }

    #[tokio::test]
    async fn a_configured_credential_header_is_sent_as_written_and_not_as_a_plain_header() {
        let mut extra_headers = IndexMap::new();
        extra_headers.insert(
            "Authorization".to_string(),
            "Basic dXNlcjpwdw==".to_string(),
        );
        extra_headers.insert("X-Corp".to_string(), "corp".to_string());
        let cfg = SamplerConfig {
            api_key: Some("overwritten-key".to_string()),
            extra_headers,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        assert!(client.default_headers.get(AUTHORIZATION).is_none());
        assert!(matches!(client.request_auth(), Auth::Configured(_)));
        let headers = wire_headers(&client).await;
        assert_eq!(header(&headers, AUTHORIZATION), Some("Basic dXNlcjpwdw=="));
        assert_eq!(
            header(&headers, HeaderName::from_static("x-corp")),
            Some("corp")
        );
        assert!(
            headers.get("x-bf-vk").is_none(),
            "the overwritten key is not sent"
        );
    }

    #[tokio::test]
    async fn no_auth_ignores_configured_key_and_live_bearer() {
        let cfg = SamplerConfig {
            api_key: Some("must-not-be-sent".to_string()),
            auth_scheme: AuthScheme::None,
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver(
                "also-must-not-be-sent",
            ))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;

        assert!(headers.get(AUTHORIZATION).is_none());
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("x-bf-vk").is_none());
        assert_eq!(client.auth_info().auth_type, "none");
        assert!(client.auth_info().auth_prefix.is_none());
    }

    #[tokio::test]
    async fn api_key_is_copied_into_the_virtual_key_header() {
        for scheme in [AuthScheme::Bearer, AuthScheme::XApiKey] {
            let cfg = SamplerConfig {
                api_key: Some("sk-gateway".to_string()),
                auth_scheme: scheme,
                ..minimal_config()
            };
            let client = SamplingClient::new(cfg).expect("client should build");
            let headers = wire_headers(&client).await;
            assert_eq!(
                header(&headers, HeaderName::from_static("x-bf-vk")),
                Some("sk-gateway"),
                "{scheme:?}",
            );
        }
    }

    /// The live bearer is the xAI session. It replaces the stale seed, and it never
    /// rides the virtual-key header, which a gateway reads.
    #[tokio::test]
    async fn live_bearer_replaces_the_virtual_key_header() {
        let cfg = SamplerConfig {
            api_key: Some("stale-seed".to_string()),
            auth_scheme: AuthScheme::Bearer,
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver("fresh-bearer"))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        let values: Vec<_> = headers.get_all("x-bf-vk").iter().collect();
        assert!(values.is_empty(), "{values:?}");
        assert_eq!(header(&headers, AUTHORIZATION), Some("Bearer fresh-bearer"));
    }

    // Regression: a past change dropped User-Agent from sampling requests.
    #[test]
    fn sampling_client_always_has_user_agent() {
        let client = SamplingClient::new(minimal_config()).expect("build");
        assert!(client.default_headers.contains_key(USER_AGENT));
    }

    // Regression: a past change dropped HeaderInjector (traceparent) from sampling requests.
    #[test]
    fn header_injector_is_called_in_post() {
        #[derive(Debug)]
        struct TestInjector;
        impl crate::config::HeaderInjector for TestInjector {
            fn inject(&self, headers: &mut HeaderMap) {
                headers.insert(
                    HeaderName::from_static("traceparent"),
                    HeaderValue::from_static("00-test-trace-id-00"),
                );
            }
        }

        let mut config = minimal_config();
        config.header_injector = Some(std::sync::Arc::new(TestInjector));
        let client = SamplingClient::new(config).expect("build");
        let SentRequest { builder: req, .. } = client.post("http://localhost/test");
        assert!(
            req.headers().contains_key("traceparent"),
            "HeaderInjector should inject traceparent into post() requests"
        );
    }

    /// Nothing listens on port 1: each send fails right after the hook runs.
    #[tokio::test]
    async fn stream_span_adopts_request_traceparent_on_every_backend() {
        #[derive(Debug)]
        struct RecordingInjector(tokio::sync::mpsc::UnboundedSender<String>);
        impl crate::config::HeaderInjector for RecordingInjector {
            fn inject(&self, _headers: &mut HeaderMap) {}
            fn set_span_parent(&self, _span: &tracing::Span, traceparent: &str) {
                self.0
                    .send(traceparent.to_owned())
                    .expect("test receiver alive");
            }
        }

        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel();
        let injector = Arc::new(RecordingInjector(seen_tx));
        let traceparent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let client = {
            let mut config = minimal_config();
            config.base_url = "http://127.0.0.1:1".to_string();
            config.header_injector = Some(injector);
            SamplingClient::new(config).expect("build")
        };
        let request = || ConversationRequest {
            items: vec![xai_grok_sampling_types::ConversationItem::user("hi")],
            traceparent: Some(traceparent.to_owned()),
            ..Default::default()
        };

        // Second registered dispatcher: other tests' threads cannot cache callsite interest as
        // `never` for this one.
        let _interest_pin = tracing::Dispatch::new(tracing_subscriber::Registry::default());
        let disabled =
            tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::default());
        let refused = client.conversation_stream(request()).await;
        assert!(refused.is_err(), "chat completions: port 1 refuses");
        assert!(
            seen_rx.try_recv().is_err(),
            "a disabled span must not reach the hook"
        );
        drop(disabled);

        let _subscriber = tracing::subscriber::set_default(tracing_subscriber::Registry::default());
        let refused = client.conversation_stream(request()).await;
        assert!(refused.is_err(), "chat completions: port 1 refuses");
        let refused = client.conversation_stream_responses(request()).await;
        assert!(refused.is_err(), "responses: port 1 refuses");
        let refused = client.conversation_stream_messages(request()).await;
        assert!(refused.is_err(), "messages: port 1 refuses");

        let mut seen = Vec::new();
        while let Ok(tp) = seen_rx.try_recv() {
            seen.push(tp);
        }
        assert_eq!(vec![traceparent; 3], seen);
    }

    #[test]
    fn user_agent_includes_origin_and_agent_product() {
        let origin = OriginClientInfo {
            product: "my-client".to_string(),
            version: Some("1.2.3".to_string()),
        };
        let ua = user_agent_string_for(&origin);
        assert!(ua.contains("my-client/1.2.3"));
        assert!(ua.contains(AGENT_PRODUCT));
    }

    #[test]
    fn user_agent_omits_origin_version_when_absent() {
        let origin = OriginClientInfo {
            product: "my-client".to_string(),
            version: None,
        };
        let ua = user_agent_string_for(&origin);
        // No slash between product and the grok-shell agent product.
        assert!(ua.starts_with("my-client grok-shell/"));
    }

    #[test]
    fn user_agent_collapses_when_origin_matches_agent() {
        let agent_version = xai_grok_version::version().to_string();
        let origin = OriginClientInfo {
            product: AGENT_PRODUCT.to_string(),
            version: Some(agent_version.clone()),
        };
        let ua = user_agent_string_for(&origin);
        // Single product/version slot when the origin and agent match.
        assert!(ua.starts_with(&format!("{}/{}", AGENT_PRODUCT, agent_version)));
    }

    /// Counts callbacks for assertions in the tests below.
    #[derive(Default, Debug)]
    struct CountingCallback {
        invocations: std::sync::Mutex<Vec<(crate::attribution::SamplingConsumer, Option<String>)>>,
    }

    #[derive(Debug)]
    struct StaticBearerResolver(&'static str);

    impl crate::config::BearerResolver for StaticBearerResolver {
        fn current_bearer(&self) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    impl crate::attribution::Auth401AttributionCallback for CountingCallback {
        fn record_401(
            &self,
            consumer: crate::attribution::SamplingConsumer,
            sent_bearer: Option<&str>,
        ) {
            self.invocations
                .lock()
                .unwrap()
                .push((consumer, sent_bearer.map(|s| s.to_string())));
        }
    }

    /// `post()` strips the `"Bearer "` scheme prefix off `Authorization` and captures the tail fragment (see `BEARER_SUFFIX_LEN`).
    #[test]
    fn post_captures_bearer_tail_for_openai_compat() {
        let cfg = SamplerConfig {
            api_key: Some("test-bearer-1234567890".to_string()),
            api_backend: ApiBackend::ChatCompletions,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest {
            sent_bearer: bearer,
            ..
        } = client.post("https://example.test/v1/chat/completions");
        assert_eq!(bearer.as_deref(), Some("r-1234567890"));
        assert_eq!(
            bearer.as_deref().map(str::len),
            Some(crate::attribution::BEARER_SUFFIX_LEN),
        );
    }

    /// `post()` captures `x-api-key` for Messages-API backends and keeps the value's tail fragment.
    #[test]
    fn post_captures_x_api_key_tail_for_messages() {
        let cfg = SamplerConfig {
            api_key: Some("anthropic-key-abc123".to_string()),
            api_backend: ApiBackend::Messages,
            auth_scheme: AuthScheme::XApiKey,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest {
            sent_bearer: bearer,
            ..
        } = client.post("https://example.test/v1/messages");
        assert_eq!(bearer.as_deref(), Some("c-key-abc123"));
        assert_eq!(
            bearer.as_deref().map(str::len),
            Some(crate::attribution::BEARER_SUFFIX_LEN),
        );
    }

    /// `post()` captures `None` when the request carries no auth header.
    #[test]
    fn post_captures_none_when_no_header() {
        let cfg = SamplerConfig {
            api_key: None,
            api_backend: ApiBackend::ChatCompletions,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest {
            sent_bearer: bearer,
            ..
        } = client.post("https://example.test/v1/chat/completions");
        assert!(bearer.is_none());
    }

    /// The race this design closes: a 401 triggers a recovery that rotates the resolver.
    /// A record-time re-read would then attribute a bearer the rejected request never carried.
    /// The attributed fragment must be the one captured when the request was built.
    #[test]
    fn post_capture_is_immune_to_resolver_rotation_after_build() {
        #[derive(Debug)]
        struct RotatingResolver(std::sync::Mutex<String>);
        impl crate::config::BearerResolver for RotatingResolver {
            fn current_bearer(&self) -> Option<String> {
                Some(self.0.lock().unwrap().clone())
            }
        }

        let resolver = std::sync::Arc::new(RotatingResolver(std::sync::Mutex::new(
            "rejected-token-oldtail1".to_string(),
        )));
        let cfg = SamplerConfig {
            api_key: None,
            api_backend: ApiBackend::Responses,
            bearer_resolver: Some(resolver.clone()),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");

        let SentRequest {
            sent_bearer: sent_at_build,
            ..
        } = client.post("https://example.test/v1/responses");
        // The 401 kicks recovery; the resolver rotates before the callback runs.
        *resolver.0.lock().unwrap() = "fresh-token-newtail99".to_string();

        assert_eq!(
            sent_at_build.as_deref(),
            Some("ken-oldtail1"),
            "attribution must describe the bearer the rejected request carried"
        );
        // A record-time re-read would report the rotated token, not the build-time capture.
        assert_eq!(
            client.current_sent_bearer_suffix().as_deref(),
            Some("en-newtail99"),
            "sanity: the build-time capture and a live re-read now differ"
        );
    }

    #[tokio::test]
    async fn live_bearer_resolver_uses_authorization_for_messages_plus_bearer() {
        let cfg = SamplerConfig {
            api_key: Some("stale-bearer".to_string()),
            api_backend: ApiBackend::Messages,
            auth_scheme: AuthScheme::Bearer,
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver("fresh-bearer"))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        assert_eq!(header(&headers, AUTHORIZATION), Some("Bearer fresh-bearer"));
        assert!(headers.get("x-api-key").is_none());
    }

    /// Regression: `api_key` seeds `default_headers` with `Authorization: Bearer ...`.
    /// With a `bearer_resolver` also set, `post()` must produce exactly one `Authorization` header on the wire.
    /// `RequestBuilder::header(AUTHORIZATION, ...)` appends rather than replaces, causing two identical headers and a 400 from cli-chat-proxy.
    #[tokio::test]
    async fn post_emits_single_authorization_with_api_key_and_bearer_resolver() {
        let cfg = SamplerConfig {
            api_key: Some("stale-bearer".to_string()),
            api_backend: ApiBackend::Responses,
            auth_scheme: AuthScheme::Bearer,
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver("fresh-bearer"))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        let auth_count = headers.get_all(AUTHORIZATION).iter().count();
        assert_eq!(
            auth_count, 1,
            "expected exactly one Authorization header, got {auth_count}"
        );
        assert_eq!(header(&headers, AUTHORIZATION), Some("Bearer fresh-bearer"));
    }

    /// The live bearer is the xAI session, and `xai-grok-net` sends it only as
    /// `Authorization: Bearer`, whatever the key scheme. The stale key is not sent.
    #[tokio::test]
    async fn live_bearer_resolver_sends_the_session_for_messages_plus_anthropic_api_key() {
        let cfg = SamplerConfig {
            api_key: Some("stale-anthropic".to_string()),
            api_backend: ApiBackend::Messages,
            auth_scheme: AuthScheme::XApiKey,
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver("fresh-anthropic"))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let headers = wire_headers(&client).await;
        assert_eq!(
            header(&headers, AUTHORIZATION),
            Some("Bearer fresh-anthropic")
        );
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("x-bf-vk").is_none());
    }

    /// The xAI session goes only to an xAI host. Nothing is sent to any other.
    #[tokio::test]
    async fn live_bearer_is_refused_for_a_host_xai_does_not_operate() {
        let cfg = SamplerConfig {
            bearer_resolver: Some(std::sync::Arc::new(StaticBearerResolver("session-x"))),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest { builder, .. } = client.post("https://example.test/v1/responses");
        let err = client.send(builder).await.expect_err("must be refused");
        match err {
            SamplingError::Http(e) => assert!(e.auth_refusal().is_some(), "{e}"),
            other => panic!("expected a refusal, got {other}"),
        }
    }

    /// The callback receives the `post()`-captured fragment only; the full bearer never crosses the crate boundary.
    #[test]
    fn record_401_attribution_invokes_callback_with_captured_bearer() {
        let cb = std::sync::Arc::new(CountingCallback::default());
        let cb_dyn: crate::attribution::SharedAttributionCallback = cb.clone();
        let cfg = SamplerConfig {
            api_key: Some("the-bearer-1234567890-extra-tail".to_string()),
            api_backend: ApiBackend::ChatCompletions,
            attribution_callback: Some(cb_dyn),
            bearer_resolver: None,
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest { sent_bearer, .. } =
            client.post("https://example.test/v1/chat/completions");
        client.record_401_attribution(
            crate::attribution::SamplingConsumer::ChatCompletionsStream,
            sent_bearer.as_deref(),
        );
        let calls = cb.invocations.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            nth(&calls, 0).0,
            crate::attribution::SamplingConsumer::ChatCompletionsStream
        );
        assert_eq!(nth(&calls, 0).1.as_deref(), Some("0-extra-tail"));
        assert_eq!(
            nth(&calls, 0).1.as_deref().map(str::len),
            Some(crate::attribution::BEARER_SUFFIX_LEN),
        );
    }

    /// When a bearer_resolver is wired but returns `None`, attribution must report no sent bearer (not the construction-time default header seed).
    #[test]
    fn bearer_resolver_none_attribution_ignores_default_headers() {
        #[derive(Debug)]
        struct EmptyResolver;
        impl crate::config::BearerResolver for EmptyResolver {
            fn current_bearer(&self) -> Option<String> {
                None
            }
        }

        let cfg = SamplerConfig {
            api_key: Some("stale-seed-token".to_string()),
            api_backend: ApiBackend::Responses,
            bearer_resolver: Some(std::sync::Arc::new(EmptyResolver)),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        assert_eq!(
            client.current_sent_bearer_suffix(),
            None,
            "resolver None must not attribute a stripped default seed"
        );
    }

    /// A wired bearer_resolver that returns `None` means a hard-expired session with no live access token.
    /// Default Authorization / x-api-key must be stripped so a stale seed key cannot ride the wire.
    #[tokio::test]
    async fn bearer_resolver_none_strips_default_authorization() {
        #[derive(Debug)]
        struct EmptyResolver;
        impl crate::config::BearerResolver for EmptyResolver {
            fn current_bearer(&self) -> Option<String> {
                None
            }
        }

        let cfg = SamplerConfig {
            api_key: Some("stale-token".to_string()),
            api_backend: ApiBackend::Responses,
            bearer_resolver: Some(std::sync::Arc::new(EmptyResolver)),
            ..minimal_config()
        };
        let client = SamplingClient::new(cfg).expect("client should build");
        let SentRequest {
            sent_bearer: sent, ..
        } = client.post("https://example.test/v1/responses");
        assert_eq!(sent, None, "capture must agree: nothing was sent");
        let headers = wire_headers(&client).await;
        assert!(
            headers.get(AUTHORIZATION).is_none(),
            "stale default Authorization must not be sent when resolver is empty"
        );
        assert!(headers.get("x-bf-vk").is_none());
    }

    /// `response.completed` carrying `usage.context_details.{input_tokens, output_tokens}` rewrites `usage.total_tokens` in place.
    /// The new value is the live context length (`ctx.input + ctx.output`).
    /// Billing fields stay on the wire's cumulative values.
    #[test]
    fn deserialize_response_event_overrides_total_tokens_from_context_details() {
        let sse = r#"{
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 0,
                "model": "grok-build",
                "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 6003,
                    "input_tokens_details": { "cached_tokens": 1984 },
                    "output_tokens": 711,
                    "output_tokens_details": { "reasoning_tokens": 388 },
                    "total_tokens": 6714,
                    "context_details": {
                        "input_tokens": 5022,
                        "output_tokens": 571
                    }
                }
            }
        }"#;
        let event = deserialize_response_event(sse).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        let usage = e.response.usage.expect("usage present");
        // Billing fields stay cumulative, unchanged by context_details
        assert_eq!(usage.input_tokens, 6003);
        assert_eq!(usage.output_tokens, 711);
        assert_eq!(usage.input_tokens_details.cached_tokens, 1984);
        assert_eq!(usage.output_tokens_details.reasoning_tokens, 388);
        // total_tokens is rewritten to ctx.input + ctx.output (5022 + 571), not the wire's cumulative total (6714)
        assert_eq!(usage.total_tokens, 5_593);
    }

    #[test]
    fn deserialize_response_event_stashes_cost_in_metadata() {
        let make = |ticks: i64| {
            format!(
                r#"{{
                "type": "response.completed",
                "sequence_number": 0,
                "response": {{
                    "id": "resp_1", "object": "response", "created_at": 0,
                    "model": "grok-build", "status": "completed", "output": [],
                    "usage": {{
                        "input_tokens": 10,
                        "input_tokens_details": {{ "cached_tokens": 0 }},
                        "output_tokens": 5,
                        "output_tokens_details": {{ "reasoning_tokens": 0 }},
                        "total_tokens": 15,
                        "cost_in_usd_ticks": {ticks}
                    }}
                }}
            }}"#
            )
        };

        let event = deserialize_response_event(&make(78)).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        assert_eq!(
            e.response
                .metadata
                .as_ref()
                .and_then(|m| m.get(COST_USD_TICKS_METADATA_KEY))
                .map(String::as_str),
            Some("78")
        );

        // The REST mapper backfills 0 for unbilled requests: no stash.
        let event = deserialize_response_event(&make(0)).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        assert!(e.response.metadata.is_none());
    }

    #[test]
    fn cost_usd_float_converted_to_ticks_when_no_ticks_field_responses() {
        // OpenRouter-style: `usage.cost` (USD float) with no `cost_in_usd_ticks`.
        // The override must convert the float to integer ticks and stash it
        // in metadata for `stream_responses`.
        let sse = r#"{
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 0,
                "model": "grok-build",
                "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 10,
                    "input_tokens_details": { "cached_tokens": 0 },
                    "output_tokens": 5,
                    "output_tokens_details": { "reasoning_tokens": 0 },
                    "total_tokens": 15,
                    "cost": 0.0000416
                }
            }
        }"#;
        let event = deserialize_response_event(sse).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        assert_eq!(
            e.response
                .metadata
                .as_ref()
                .and_then(|m| m.get(COST_USD_TICKS_METADATA_KEY))
                .map(String::as_str),
            Some("416000")
        );
    }

    #[test]
    fn cost_usd_ticks_preferred_over_cost_float_responses() {
        // When BOTH are present, the ticks field wins.
        let sse = r#"{
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 0,
                "model": "grok-build",
                "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 10,
                    "input_tokens_details": { "cached_tokens": 0 },
                    "output_tokens": 5,
                    "output_tokens_details": { "reasoning_tokens": 0 },
                    "total_tokens": 15,
                    "cost_in_usd_ticks": 42,
                    "cost": 0.0000999
                }
            }
        }"#;
        let event = deserialize_response_event(sse).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        assert_eq!(
            e.response
                .metadata
                .as_ref()
                .and_then(|m| m.get(COST_USD_TICKS_METADATA_KEY))
                .map(String::as_str),
            Some("42")
        );
    }

    #[test]
    fn deserialize_response_event_total_tokens_unchanged_when_context_details_absent() {
        // Older / non-Responses backends omit `context_details`.
        // `total_tokens` passes through from the wire unchanged.
        let sse = r#"{
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 0,
                "model": "grok-build",
                "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 10000,
                    "input_tokens_details": { "cached_tokens": 0 },
                    "output_tokens": 100,
                    "output_tokens_details": { "reasoning_tokens": 0 },
                    "total_tokens": 10100
                }
            }
        }"#;
        let event = deserialize_response_event(sse).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        let usage = e.response.usage.expect("usage present");
        assert_eq!(usage.total_tokens, 10_100);
    }

    #[test]
    fn deserialize_response_event_total_tokens_unchanged_when_context_details_partial() {
        // Defensive: if the backend ever ships only one of the two context_details fields, we can't know the live context size
        // Leave `total_tokens` on the wire's cumulative value instead of guessing; treating the missing half as 0 would silently under-report
        let sse = r#"{
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 0,
                "model": "grok-build",
                "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 6003,
                    "input_tokens_details": { "cached_tokens": 1984 },
                    "output_tokens": 711,
                    "output_tokens_details": { "reasoning_tokens": 388 },
                    "total_tokens": 6714,
                    "context_details": {
                        "input_tokens": 5022
                    }
                }
            }
        }"#;
        let event = deserialize_response_event(sse).expect("parse");
        let rs::ResponseStreamEvent::ResponseCompleted(e) = event else {
            panic!("expected ResponseCompleted");
        };
        let usage = e.response.usage.expect("usage present");
        assert_eq!(usage.total_tokens, 6_714);
    }

    #[test]
    fn deserialize_response_event_ignores_context_details_on_non_terminal_events() {
        // Non-terminal events don't carry final usage; even if the backend ever echoed `context_details` on one, we don't touch it
        let sse = r#"{
            "type": "response.output_text.delta",
            "sequence_number": 0,
            "item_id": "item-1",
            "output_index": 0,
            "content_index": 0,
            "delta": "hello",
            "logprobs": []
        }"#;
        let event = deserialize_response_event(sse).expect("non-terminal event parses");
        assert!(matches!(
            event,
            rs::ResponseStreamEvent::ResponseOutputTextDelta(_)
        ));
    }

    /// A request as the builder emits it: `reasoning.summary` already set to the built-in default.
    fn built_response_request() -> CreateResponseWrapper {
        CreateResponseWrapper::new(rs::CreateResponse {
            reasoning: Some(rs::Reasoning {
                effort: Some(rs::ReasoningEffort::High),
                summary: Some(rs::ReasoningSummary::Concise),
            }),
            ..Default::default()
        })
    }

    fn client_with_summary(
        summary: Option<xai_grok_sampling_types::ReasoningSummary>,
    ) -> SamplingClient {
        SamplingClient::new(SamplerConfig {
            reasoning_summary: summary,
            ..minimal_config()
        })
        .expect("client should construct")
    }

    #[test]
    fn reasoning_summary_unset_keeps_the_built_request() {
        let client = client_with_summary(None);
        let mut request = built_response_request();
        client.apply_response_defaults(&mut request).unwrap();
        let reasoning = request.inner.reasoning.expect("reasoning block kept");
        assert_eq!(reasoning.effort, Some(rs::ReasoningEffort::High));
        assert_eq!(reasoning.summary, Some(rs::ReasoningSummary::Concise));
    }

    #[test]
    fn reasoning_summary_none_omits_the_field_but_keeps_effort() {
        let client = client_with_summary(Some(xai_grok_sampling_types::ReasoningSummary::None));
        let mut request = built_response_request();
        client.apply_response_defaults(&mut request).unwrap();
        let body = serde_json::to_value(&request.inner).unwrap();
        assert_eq!(
            body.get("reasoning"),
            Some(&serde_json::json!({ "effort": "high" }))
        );
        let reasoning = request
            .inner
            .reasoning
            .expect("reasoning block kept for effort");
        assert_eq!(reasoning.effort, Some(rs::ReasoningEffort::High));
        assert_eq!(reasoning.summary, None);
    }

    #[test]
    fn reasoning_summary_override_replaces_the_built_value() {
        let client = client_with_summary(Some(xai_grok_sampling_types::ReasoningSummary::Detailed));
        let mut request = built_response_request();
        client.apply_response_defaults(&mut request).unwrap();
        assert_eq!(
            request.inner.reasoning.unwrap().summary,
            Some(rs::ReasoningSummary::Detailed)
        );
    }

    #[test]
    fn reasoning_summary_adds_a_reasoning_block_only_when_there_is_something_to_send() {
        let with_summary =
            client_with_summary(Some(xai_grok_sampling_types::ReasoningSummary::Auto));
        let mut request = CreateResponseWrapper::new(rs::CreateResponse::default());
        with_summary.apply_response_defaults(&mut request).unwrap();
        assert_eq!(
            request.inner.reasoning,
            Some(rs::Reasoning {
                effort: None,
                summary: Some(rs::ReasoningSummary::Auto),
            })
        );

        let without = client_with_summary(Some(xai_grok_sampling_types::ReasoningSummary::None));
        let mut request = CreateResponseWrapper::new(rs::CreateResponse::default());
        without.apply_response_defaults(&mut request).unwrap();
        assert_eq!(request.inner.reasoning, None);
    }
}
