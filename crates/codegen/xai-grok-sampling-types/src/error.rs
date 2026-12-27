//! TODO: Move from xai-grok-shell/src/sampling/error.rs

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use xai_circuit_breaker::RetryPolicy;
use xai_grok_net::StatusCode;

use crate::provider_error::{parse_provider_error, parse_provider_error_str};

pub type Result<T> = std::result::Result<T, SamplingError>;

/// Why the model's response was classified as "empty" by [`ConversationResponse::empty_reason`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::AsRefStr, strum::IntoStaticStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum EmptyReason {
    /// The model emitted reasoning tokens but produced no visible content and no tool calls.
    /// The stream completed normally (has `finish_reason`).
    ReasoningOnly,
    /// The stream carried at least one `choice` but the final assistant message has empty `content` and no tool calls (and no reasoning).
    NoVisibleContent,
}
impl fmt::Display for EmptyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Structured context captured at L2 stream completion time when the response is classified as empty.
/// Carries everything needed to root-cause the issue from a single log line or error payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyResponseContext {
    pub reason: EmptyReason,
    /// Whether the response contained reasoning tokens.
    pub had_reasoning: bool,
    /// Byte length of the accumulated `content` string (0 for truly empty).
    pub content_len: usize,
    /// Number of tool calls in the final response.
    pub tool_call_count: usize,
    /// The `finish_reason` from the stream, if any.
    pub finish_reason: Option<String>,
    /// Token usage from the response (when available).
    pub completion_tokens: Option<u32>,
    pub reasoning_tokens: Option<u32>,
    pub prompt_tokens: Option<u32>,
    /// Model that produced the response.
    pub model: String,
    /// Whether at least one `choice` was seen in the stream.
    pub first_choice_seen: bool,
}

impl EmptyResponseContext {
    pub fn finish_reason_str(&self) -> &str {
        self.finish_reason.as_deref().unwrap_or("none")
    }
}

/// Model metadata from response headers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResponseModelMetadata {
    pub context_window: Option<u64>,
    pub max_completion_tokens: Option<u32>,
    /// `x-models-etag`: triggers model catalog refresh when changed.
    pub models_etag: Option<String>,
    /// How the request that got these headers travelled. Streaming requests set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<RequestTransport>,
}

/// The form a request body went out in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyEncoding {
    #[default]
    Plain,
    /// A full zstd frame.
    Zstd,
    /// A zstd frame against the body the relay kept from the request before.
    ZstdDelta,
}

impl BodyEncoding {
    pub fn is_compressed(self) -> bool {
        !matches!(self, Self::Plain)
    }
}

/// One `Server-Timing` metric: a hop's own account of the time it spent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerTiming {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dur_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
}

/// How one request travelled: the body it sent and the wait for the response headers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestTransport {
    pub encoding: BodyEncoding,
    /// The JSON body's size before any encoding.
    pub plain_bytes: u64,
    /// The size that went on the wire.
    pub wire_bytes: u64,
    /// From the send to the response headers, a resend after a lost delta base included.
    pub headers_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_timing: Vec<ServerTiming>,
    /// `None` when the request asked for no priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::SentPriority>,
}

/// The `Server-Timing` metric a relay reports for its body decode.
pub const RELAY_DECODE_METRIC: &str = "relay-decode";
/// The `Server-Timing` metric a relay reports for its wait on the upstream's headers.
pub const RELAY_UPSTREAM_METRIC: &str = "relay-upstream";

impl RequestTransport {
    /// The part of the header wait that a relay did not spend: the round trip
    /// on the link to it. `None` when no relay reported its own share.
    pub fn link_ms(&self) -> Option<u64> {
        let metric = |name: &str| {
            self.server_timing
                .iter()
                .find(|metric| metric.name == name)
                .and_then(|metric| metric.dur_ms)
        };
        let upstream = metric(RELAY_UPSTREAM_METRIC)?;
        let relay = upstream + metric(RELAY_DECODE_METRIC).unwrap_or(0.0);
        // The relay's durations are fractional milliseconds, so `Duration` carries them without a truncating cast.
        let relay = Duration::try_from_secs_f64(relay / 1000.0).ok()?;
        let link = Duration::from_millis(self.headers_ms).checked_sub(relay)?;
        u64::try_from((link.as_nanos() + 500_000) / 1_000_000).ok()
    }

    pub fn saved_percent(&self) -> Option<u8> {
        if !self.encoding.is_compressed() || self.plain_bytes == 0 {
            return None;
        }
        let saved = self.plain_bytes.saturating_sub(self.wire_bytes);
        u8::try_from((saved.saturating_mul(100) / self.plain_bytes).min(100)).ok()
    }
}

/// Read every `Server-Timing` header line. A metric with no name is dropped.
pub fn parse_server_timing<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<ServerTiming> {
    let mut out = Vec::new();
    for line in lines {
        for metric in split_outside_quotes(line, ',') {
            let mut parts = split_outside_quotes(metric, ';').into_iter();
            let name = parts.next().unwrap_or_default().trim();
            if name.is_empty() {
                continue;
            }
            let mut entry = ServerTiming {
                name: name.to_owned(),
                dur_ms: None,
                desc: None,
            };
            for param in parts {
                let Some((key, value)) = param.split_once('=') else {
                    continue;
                };
                let value = value.trim().trim_matches('"');
                match key.trim().to_ascii_lowercase().as_str() {
                    "dur" => entry.dur_ms = value.parse::<f64>().ok().filter(|d| d.is_finite()),
                    "desc" if !value.is_empty() => entry.desc = Some(value.to_owned()),
                    _ => {}
                }
            }
            out.push(entry);
        }
    }
    out
}

/// Split on `separator`, leaving one inside a quoted string alone.
fn split_outside_quotes(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (index, ch) in text.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == separator && !quoted {
            parts.push(&text[start..index]);
            start = index + ch.len_utf8();
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Wire-credential provenance of a request that failed authentication. A 401 for a request that went out with no
/// credential header is not evidence against the credential itself. Such a send is fail-closed: the bearer resolver had
/// nothing wire-valid. Retry policies use this to avoid charging credential-rejection budgets for such sends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SentCredential {
    /// The request carried a credential; the server rejected it.
    Sent,
    /// The request went out with no credential header.
    Missing,
    /// Provenance unknown (synthesized or legacy errors).
    /// Retry policies treat this like [`SentCredential::Sent`]: fail closed toward terminating rather than retrying forever.
    #[default]
    Unknown,
}

/// Hand-written so an unrecognized value from a newer peer degrades to `Unknown` instead of failing the whole containing payload.
/// `#[serde(other)]` is not available on externally-tagged enums.
impl<'de> Deserialize<'de> for SentCredential {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(
            match std::borrow::Cow::<str>::deserialize(deserializer)?.as_ref() {
                "sent" => Self::Sent,
                "missing" => Self::Missing,
                _ => Self::Unknown,
            },
        )
    }
}

impl SentCredential {
    /// Classify from the credential fragment captured when the request was built (`None` means no credential header was stamped on the wire).
    pub fn from_sent_fragment(fragment: Option<&str>) -> Self {
        if fragment.is_some() {
            Self::Sent
        } else {
            Self::Missing
        }
    }

    pub fn is_missing(self) -> bool {
        matches!(self, Self::Missing)
    }

    /// By reference so it can serve as a serde `skip_serializing_if`.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

/// Display prefix of [`SamplingError::Serialization`].
/// Shared with the variant's `#[error(...)]` template so [`SamplingError::serialization_from_rendered`] can never drift from what Display emits.
const SERIALIZATION_DISPLAY_PREFIX: &str = "serialization error: ";

/// Display text of [`SamplingError::MaxTokensTruncation`].
/// Public: the pager sniffs it to recover the kind from rails predating the typed `errorKind` field.
/// Sharing the const with the `#[error(...)]` template prevents drift.
pub const MAX_TOKENS_TRUNCATION_MESSAGE: &str = "response truncated by max_tokens";

#[derive(Debug, Error)]
pub enum SamplingError {
    #[error("{message}")]
    Auth {
        message: String,
        /// Whether the rejected request carried a credential.
        credential: SentCredential,
    },
    #[error("invalid client configuration: {0}")]
    InvalidConfiguration(&'static str),
    /// The URL is not in `[endpoints] allowed_endpoints`, so nothing was sent.
    #[error("{0}")]
    EndpointNotAllowed(String),
    /// The model's mTLS endpoint or local client identity cannot be used safely.
    #[error("invalid mTLS client configuration: {0}")]
    MtlsConfiguration(String),
    #[error("request error: {}", error_chain(.0))]
    Http(xai_grok_net::Error),
    #[error("{prefix}{0}", prefix = SERIALIZATION_DISPLAY_PREFIX)]
    Serialization(serde_json::Error),
    #[error("API error (status {status}): {message}")]
    Api {
        status: StatusCode,
        message: String,
        model_metadata: Option<ResponseModelMetadata>,
        /// Parsed from the `Retry-After` response header (seconds).
        retry_after_secs: Option<u64>,
        /// Parsed from the `x-should-retry` response header. `Some(true)`: transient, retry may help. `Some(false)`:
        /// request-content error, don't retry. `None`: header absent (old server or non-proxy origin).
        should_retry: Option<bool>,
        /// The error envelope's `code` slot; `None` when the body has no envelope or carries no code.
        /// Dedicated code slots (nested envelopes, Responses-stream error events) pass through verbatim.
        /// The flat envelope's `code` slot is overloaded, so only semantic values surface from it.
        error_code: Option<ApiErrorCode>,
    },
    #[error("request stream error: {0}")]
    EventStreamError(String),
    /// Server-side stream error (sent as JSON within the SSE stream)
    #[error("stream error ({error_type}): {message}")]
    StreamError {
        error_type: String,
        message: String,
        /// The stream error envelope's `code` slot, when present.
        code: Option<ApiErrorCode>,
    },
    /// Per-chunk idle timeout: no SSE chunk received from the model within the configured deadline.
    /// NOT retryable: the model (or network path) is stuck, and replaying the same request would likely stall again.
    #[error("inference idle timeout after {elapsed_secs}s with no chunks")]
    IdleTimeout { elapsed_secs: u64 },
    #[error("empty response from model ({})", context.reason)]
    EmptyResponse { context: EmptyResponseContext },
    #[error("{text}", text = MAX_TOKENS_TRUNCATION_MESSAGE)]
    MaxTokensTruncation,
    /// A confident server-reported doom loop on the attempt (mid-stream or on the completed response). Carries the raw
    /// trigger labels (never generation content) and, for telemetry only, the stream chunk index the mid-stream abort fired
    /// at. `aborted_at_chunk` is `None` when the signal was only seen on the completed response.
    #[error("doom loop detected: {}", triggers.join(", "))]
    DoomLoopDetected {
        triggers: Vec<String>,
        aborted_at_chunk: Option<u64>,
    },
    /// The model's output rate stayed under the configured floor for a whole
    /// measurement window.
    #[error(
        "output rate collapsed to {observed_tokens_per_sec:.1} tok/s over {window_secs}s (floor {floor_tokens_per_sec:.1})"
    )]
    OutputRateCollapsed {
        observed_tokens_per_sec: f64,
        floor_tokens_per_sec: f64,
        window_secs: u64,
    },
    /// The attempt produced no output within the time-to-first-token limit.
    #[error("no output after {waited_secs}s (time-to-first-token limit {limit_secs}s)")]
    FirstTokenTimeout { waited_secs: u64, limit_secs: u64 },
}

/// Semantic `error.code` the server stamps on invalid-image rejections, on both non-stream error bodies and mid-stream SSE error events.
pub const INVALID_IMAGE_ERROR_CODE: &str = "invalid_image";

/// Content path some upstream providers key codeless image rejections on (`.image.source.base64.data`/`.url`). Those
/// arrive as `invalid_request_error` with no `error.code`, so [`INVALID_IMAGE_ERROR_CODE`] misses them. The fragment
/// appears only when the request carried an image, so stripping is safe recovery.
const IMAGE_CONTENT_PATH_MARKER: &str = ".image.source.";

/// Size-error decision map for callers choosing a remedy: 413 status or byte-size code: strip inline images and retry
/// once. Detected by [`SamplingError::is_payload_too_large`] and [`SamplingError::is_byte_size_overflow_coded`];
/// Token-tier code or token/size text: fail fast via [`SamplingError::is_retry_vetoed`].
pub fn is_size_overflow_error_code(code: &str) -> bool {
    is_byte_size_overflow_error_code(code)
        // Token-tier slugs: size overflows image stripping cannot remedy.
        || code.eq_ignore_ascii_case("exceed_context_size_error")
        || code.eq_ignore_ascii_case("context_length_exceeded")
}

/// 413-style subset of [`is_size_overflow_error_code`]: byte-or-count caps where stripping inline images may shrink the request under the limit.
/// Token-tier codes are excluded: images barely move token counts.
fn is_byte_size_overflow_error_code(code: &str) -> bool {
    code.parse::<u16>() == Ok(StatusCode::PAYLOAD_TOO_LARGE.as_u16())
        || code.eq_ignore_ascii_case("payload_too_large")
        || code.eq_ignore_ascii_case("request_too_large")
}

/// A wire `error.code`, parsed once at the boundary so classification compares variants instead of strings.
/// `#[non_exhaustive]`: the next semantic code is a new variant, not another const and `||` chain.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApiErrorCode {
    /// The server rejected an image ([`INVALID_IMAGE_ERROR_CODE`]).
    InvalidImage,
    /// A size-overflow code ([`is_size_overflow_error_code`]).
    /// Carries the verbatim wire code so serialization stays byte-identical.
    ContextOverflow(String),
    /// Any other wire code, preserved verbatim (Responses-stream error events pass arbitrary codes through).
    Other(String),
}

impl ApiErrorCode {
    pub fn parse(code: &str) -> Self {
        match code {
            INVALID_IMAGE_ERROR_CODE => Self::InvalidImage,
            c if is_size_overflow_error_code(c) => Self::ContextOverflow(c.to_string()),
            _ => Self::Other(code.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::InvalidImage => INVALID_IMAGE_ERROR_CODE,
            Self::ContextOverflow(code) | Self::Other(code) => code,
        }
    }

    /// `true` for size-overflow codes; see [`is_size_overflow_error_code`].
    pub fn is_size_overflow(&self) -> bool {
        matches!(self, Self::ContextOverflow(_))
    }

    /// `true` for the byte-size subset of size-overflow codes; see `is_byte_size_overflow_error_code`.
    pub fn is_byte_size_overflow(&self) -> bool {
        matches!(self, Self::ContextOverflow(code) if is_byte_size_overflow_error_code(code))
    }
}

/// Serializes as the plain wire string, so `Option<ApiErrorCode>` fields are byte-identical on the wire to the `Option<String>` they replaced.
impl Serialize for ApiErrorCode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ApiErrorCode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(Self::parse(&String::deserialize(d)?))
    }
}

impl SamplingError {
    /// Auth error of unknown wire provenance.
    /// Used by paths that never sent a request (config validation, cancellation, actor teardown) or that lost the provenance (legacy round trips).
    pub fn auth_unknown(message: impl Into<String>) -> Self {
        Self::Auth {
            message: message.into(),
            credential: SentCredential::Unknown,
        }
    }

    /// Display plus the hidden source() chain.
    ///
    /// request Error Display hides DNS/connect causes on source().
    pub fn detail_with_causes(&self) -> String {
        match self {
            Self::Http(err) => {
                let mut msg = self.to_string();
                // The net error's own source is the transport error it already displays.
                let mut source = err.as_http().and_then(std::error::Error::source);
                while let Some(cause) = source {
                    msg.push_str(": ");
                    msg.push_str(&cause.to_string());
                    source = cause.source();
                }
                msg
            }
            _ => self.to_string(),
        }
    }

    /// Rebuild a `Serialization` error from a rendered message for
    /// non-`Clone` contexts.
    pub fn serialization_message(msg: impl fmt::Display) -> Self {
        Self::Serialization(serde::de::Error::custom(msg))
    }

    /// Rebuild from this variant's full rendered Display (e.g. a round-tripped `SamplingErrorInfo` message).
    /// Strips the Display prefix so the rebuilt error does not render it twice.
    pub fn serialization_from_rendered(rendered: &str) -> Self {
        Self::serialization_message(
            rendered
                .strip_prefix(SERIALIZATION_DISPLAY_PREFIX)
                .unwrap_or(rendered),
        )
    }

    pub fn is_auth_error(&self) -> bool {
        // Only 401 Unauthorized means the credentials themselves were rejected and warrant a token refresh / re-auth 403
        // Forbidden means the request was authenticated but the action is not permitted. That covers content-safety blocks,
        // ZDR-blocked operations, and other policy denials unrelated to credentials.
        matches!(
            self,
            SamplingError::Auth { .. }
                | SamplingError::Api {
                    status: StatusCode::UNAUTHORIZED,
                    ..
                }
        )
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(
            self,
            SamplingError::Api {
                status: StatusCode::TOO_MANY_REQUESTS,
                ..
            }
        )
    }

    pub fn is_payload_too_large(&self) -> bool {
        matches!(
            self,
            SamplingError::Api {
                status: StatusCode::PAYLOAD_TOO_LARGE,
                ..
            }
        )
    }

    /// `true` when the error looks like a connection reset or broken pipe during request upload.
    /// That is the pattern nginx produces when it rejects an oversized payload by closing the connection instead of responding 413.
    /// Timeouts and connect failures are excluded: those are unrelated to payload size and stripping images on them would lose context for no reason.
    pub fn is_likely_body_rejected(&self) -> bool {
        match self {
            SamplingError::Http(err) => {
                // `is_request()` covers broken-pipe / connection-reset during body upload
                // `is_body()` covers stream-write failures
                // Timeouts and connect errors are excluded: those are unrelated
                (err.is_request() || err.is_body()) && !err.is_timeout() && !err.is_connect()
            }
            _ => false,
        }
    }

    /// The server rejected the request: the conversation history contains `encrypted_content` from a model family the current model cannot decrypt.
    /// Never retryable: the user must start a new session.
    pub fn is_encrypted_content_error(&self) -> bool {
        matches!(
            self,
            SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message,
                ..
            } if message.contains("encrypted_content")
        )
    }

    /// The server rejected a replayed `thinking` block's signature, e.g. "messages.1.content.0: Invalid `signature` in `thinking` block". The signature is verified against the model that minted it. A conversation carried onto another model fails this way on
    /// every turn until the blocks are dropped.
    pub fn is_thinking_signature_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if *status != StatusCode::BAD_REQUEST {
            return false;
        }
        let message = message.to_ascii_lowercase();
        message.contains("signature") && message.contains("thinking")
    }

    pub fn is_tool_schema_combinator_error(&self) -> bool {
        matches!(
            self,
            SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message,
                ..
            } if crate::names_top_level_schema_combinator(message)
        )
    }

    /// The provider rejected the request because the routed model/endpoint
    /// **mandates** reasoning and our body asked for it disabled or omitted,
    /// e.g. OpenRouter's "Reasoning is mandatory for this endpoint and cannot
    /// be disabled."
    pub fn is_reasoning_mandatory_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if *status != StatusCode::BAD_REQUEST {
            return false;
        }
        message
            .to_ascii_lowercase()
            .contains("reasoning is mandatory")
    }

    /// The provider rejected the effort level the request carried, e.g.
    /// "reasoning_effort must be one of [minimal, low, medium]".
    /// llama.cpp answers a refusal by the model's chat template with a.
    pub fn is_reasoning_effort_rejected_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if self.is_reasoning_mandatory_error() || self.is_unsupported_backend_error() {
            return false;
        }
        // The trace quotes template source, which can name the effort in any failure. Only the reason counts.
        let reason = chat_template_refusal(message)
            .unwrap_or(message)
            .to_ascii_lowercase();
        match *status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => reason.contains("effort"),
            StatusCode::INTERNAL_SERVER_ERROR => {
                reason.contains("reasoning effort") || reason.contains("reasoning_effort")
            }
            _ => false,
        }
    }

    /// The model's chat template refused the request. The same request fails every time.
    pub fn is_chat_template_error(&self) -> bool {
        match self {
            SamplingError::Api { message, .. } | SamplingError::StreamError { message, .. } => {
                chat_template_refusal(message).is_some()
            }
            _ => false,
        }
    }

    /// The server refused the service tier or the fast mode of the request.
    /// It reads the message alone, so ask it only about a request that named a priority.
    pub fn is_request_priority_rejected_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if !matches!(status.as_u16(), 400 | 403 | 422) {
            return false;
        }
        let message = message.to_ascii_lowercase();
        [
            "service_tier",
            "service tier",
            "speed",
            "fast mode",
            "fast-mode",
        ]
        .iter()
        .any(|name| message.contains(name))
    }

    /// The server rejected the request because an image could not be processed. [`INVALID_IMAGE_ERROR_CODE`] is the signal.
    /// Some provider passthroughs stamp neither, keying image rejections on the [`IMAGE_CONTENT_PATH_MARKER`] content path
    /// instead. Recovery destroys request images, so unexpected statuses (422, 415,...) fail closed.
    pub fn is_image_processing_error(&self) -> bool {
        match self {
            SamplingError::Api {
                status,
                message,
                error_code,
                ..
            } if matches!(status.as_u16(), 400 | 500) => {
                *error_code == Some(ApiErrorCode::InvalidImage)
                    || message.contains("Could not process image")
                    || message.contains(IMAGE_CONTENT_PATH_MARKER)
            }
            SamplingError::StreamError { code, .. } => *code == Some(ApiErrorCode::InvalidImage),
            // Explicit like `is_retryable`: a new variant must state its image classification instead of silently defaulting to false
            SamplingError::Api { .. }
            | SamplingError::Auth { .. }
            | SamplingError::InvalidConfiguration(_)
            | SamplingError::MtlsConfiguration(_)
            | SamplingError::Http(_)
            | SamplingError::Serialization(_)
            | SamplingError::EventStreamError(_)
            | SamplingError::IdleTimeout { .. }
            | SamplingError::EmptyResponse { .. }
            | SamplingError::MaxTokensTruncation
            | SamplingError::DoomLoopDetected { .. }
            | SamplingError::EndpointNotAllowed(_)
            | SamplingError::OutputRateCollapsed { .. }
            | SamplingError::FirstTokenTimeout { .. } => false,
        }
    }

    /// The API rejected the request because the routed model or endpoint
    /// accepts no image input at all. Distinct from
    /// [`Self::is_image_processing_error`], which is one unreadable image on
    /// a model that does support them. Here every image in the conversation
    /// is unroutable. The recovery is the same strip but the cause is the
    /// model choice. image_url is only supported by certain models" — so
    /// this matches a phrase set case-insensitively across the statuses
    /// providers use for it.
    pub fn is_image_input_unsupported_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if !matches!(status.as_u16(), 400 | 404 | 415 | 422 | 500) {
            return false;
        }
        let message = message.to_ascii_lowercase();
        [
            "support image input",
            "supports image input",
            "support image_url",
            "image_url is only supported",
            "does not support image",
            "doesn't support image",
            "do not support image",
            "don't support image",
            "image input is not supported",
            "image input not supported",
            "images are not supported",
            "does not support vision",
            "doesn't support vision",
            "vision is not supported",
        ]
        .iter()
        .any(|needle| message.contains(needle))
    }

    /// The provider's schema rejected a message-level property it does not
    /// define, e.g. Cerebras's `wrong_api_format:
    /// messages.6.assistant.model_id: property
    /// 'messages.6.assistant.model_id' is unsupported`.
    pub fn is_unsupported_message_property_error(&self) -> bool {
        let SamplingError::Api {
            status, message, ..
        } = self
        else {
            return false;
        };
        if *status != StatusCode::BAD_REQUEST {
            return false;
        }
        let message = message.to_ascii_lowercase();
        message.contains("wrong_api_format") && message.contains("is unsupported")
    }

    /// Whether this error names `model_id` as an unsupported property, so the
    /// recovery can strip exactly what the provider objected to.
    pub fn names_unsupported_model_id(&self) -> bool {
        self.unsupported_property_names()
            .is_some_and(|names| names.iter().any(|n| n == "model_id"))
    }

    /// Whether this error names `reasoning_content` as an unsupported property.
    pub fn names_unsupported_reasoning_content(&self) -> bool {
        self.unsupported_property_names()
            .is_some_and(|names| names.iter().any(|n| n == "reasoning_content"))
    }

    /// Whether this error names `reasoning` as an unsupported property.
    pub fn names_unsupported_reasoning(&self) -> bool {
        self.unsupported_property_names()
            .is_some_and(|names| names.iter().any(|n| n == "reasoning"))
    }

    /// The distinct property names an unsupported-property error names.
    /// `None` when this is not such an error. The provider packs several
    /// failures into one newline-separated string, e.g.
    /// `messages.6.assistant.model_id: property '...' is unsupported\n
    /// messages.6.assistant.reasoning_content: property '...' is
    /// unsupported`, so this reads every line, not the first.
    fn unsupported_property_names(&self) -> Option<Vec<String>> {
        if !self.is_unsupported_message_property_error() {
            return None;
        }
        let SamplingError::Api { message, .. } = self else {
            return None;
        };
        let mut names = Vec::new();
        for line in message.split('\n') {
            // Each line is `<path>: property '<path>' is unsupported`.
            let line = line.to_ascii_lowercase();
            if !line.contains("is unsupported") {
                continue;
            }
            let Some((path, _)) = line.split_once(": property '") else {
                continue;
            };
            // `<path>` may itself carry a `<prefix>: wrong_api_format: ` head.
            let path = path.rsplit(':').next().unwrap_or(path);
            // `messages.6.assistant.model_id` -> the final dot-segment.
            let Some(name) = path.trim().rsplit('.').next() else {
                continue;
            };
            let name = name.trim();
            if !name.is_empty() && !names.iter().any(|n: &String| n == name) {
                names.push(name.to_owned());
            }
        }
        // An unsupported-property error that names nothing is still this error class (caller strips what it knows how to strip); return an empty list rather than `None`.
        Some(names)
    }

    /// The response stream died part-way through: the SSE connection dropped,
    /// or request could not decode the body it was reading ("error decoding
    /// response body").
    pub fn is_stream_interrupted(&self) -> bool {
        match self {
            SamplingError::EventStreamError(_) => true,
            SamplingError::Http(err) => err.is_decode(),
            _ => false,
        }
    }

    pub fn is_retryable(&self) -> bool {
        match self {
            SamplingError::Auth { .. } => false,
            SamplingError::InvalidConfiguration(_) => false,
            SamplingError::EndpointNotAllowed(_) => false,
            SamplingError::MtlsConfiguration(_) => false,
            SamplingError::Http(err) => is_retryable_request(err),
            SamplingError::Serialization(_) => true,
            SamplingError::Api { status, .. } => is_retryable_api_status(*status),
            SamplingError::EventStreamError(_) => true,
            SamplingError::StreamError { .. } => true,
            SamplingError::IdleTimeout { .. } => false,
            SamplingError::EmptyResponse { .. } => true,
            SamplingError::MaxTokensTruncation => false,
            SamplingError::DoomLoopDetected { .. } => true,
            SamplingError::OutputRateCollapsed { .. } => true,
            SamplingError::FirstTokenTimeout { .. } => true,
        }
    }

    pub fn model_metadata(&self) -> Option<&ResponseModelMetadata> {
        match self {
            SamplingError::Api { model_metadata, .. } => model_metadata.as_ref(),
            _ => None,
        }
    }

    pub fn retry_after(&self) -> Option<u64> {
        match self {
            SamplingError::Api {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }

    /// Server hint on whether this error is worth retrying.
    pub fn should_retry_header(&self) -> Option<bool> {
        match self {
            SamplingError::Api { should_retry, .. } => *should_retry,
            _ => None,
        }
    }

    /// True when this error is a context-window/size overflow (deterministic; don't retry the same payload). Exception: a 429
    /// carrying `Retry-After` with no structured size code does not classify. Retry loops back off instead of fast-failing,
    /// and the compaction classifier stays transient instead of stepping the input ladder.
    pub fn is_context_length_error(&self) -> bool {
        match self {
            SamplingError::Api {
                status,
                message,
                retry_after_secs,
                error_code,
                ..
            } => {
                let size_coded = error_code
                    .as_ref()
                    .is_some_and(ApiErrorCode::is_size_overflow);
                if *status == StatusCode::TOO_MANY_REQUESTS
                    && retry_after_secs.is_some()
                    && !size_coded
                {
                    return false;
                }
                size_coded || is_context_length_error(message)
            }
            SamplingError::StreamError { message, code, .. } => {
                code.as_ref().is_some_and(ApiErrorCode::is_size_overflow)
                    || is_context_length_error(message)
            }
            // Explicit so a new variant must state its size classification.
            SamplingError::Auth { .. }
            | SamplingError::InvalidConfiguration(_)
            | SamplingError::MtlsConfiguration(_)
            | SamplingError::Http(_)
            | SamplingError::Serialization(_)
            | SamplingError::EventStreamError(_)
            | SamplingError::IdleTimeout { .. }
            | SamplingError::EmptyResponse { .. }
            | SamplingError::MaxTokensTruncation
            | SamplingError::DoomLoopDetected { .. }
            | SamplingError::EndpointNotAllowed(_)
            | SamplingError::OutputRateCollapsed { .. }
            | SamplingError::FirstTokenTimeout { .. } => false,
        }
    }

    /// Structured 413-style rejection on the envelope or stream event: a byte-tier cap, so image stripping may fix it (unlike token overflows).
    pub fn is_byte_size_overflow_coded(&self) -> bool {
        match self {
            SamplingError::Api { error_code, .. } => error_code
                .as_ref()
                .is_some_and(ApiErrorCode::is_byte_size_overflow),
            SamplingError::StreamError { code, .. } => code
                .as_ref()
                .is_some_and(ApiErrorCode::is_byte_size_overflow),
            // Explicit so a new variant must state its size classification.
            SamplingError::Auth { .. }
            | SamplingError::InvalidConfiguration(_)
            | SamplingError::MtlsConfiguration(_)
            | SamplingError::Http(_)
            | SamplingError::Serialization(_)
            | SamplingError::EventStreamError(_)
            | SamplingError::IdleTimeout { .. }
            | SamplingError::EmptyResponse { .. }
            | SamplingError::MaxTokensTruncation
            | SamplingError::DoomLoopDetected { .. }
            | SamplingError::EndpointNotAllowed(_)
            | SamplingError::OutputRateCollapsed { .. }
            | SamplingError::FirstTokenTimeout { .. } => false,
        }
    }

    /// Capacity / overload: HTTP 529, a 5xx whose message clearly says overloaded, or a stream error whose parsed
    /// `error_type` is a capacity type. Proxies wrap stream overloads in a 500; the capacity types are `overloaded_error` and
    /// `service_unavailable_error`. Never reachable from a 4xx or a request-shaped stream error, whatever the message text.
    pub fn is_overloaded(&self) -> bool {
        match self {
            SamplingError::Api {
                status, message, ..
            } => {
                status.as_u16() == 529
                    || (status.is_server_error() && message_looks_overloaded(message))
            }
            // `error_type` is already parsed from the stream payload, so trust it alone
            // Matching message text here would let a request-shaped error that merely mentions "overloaded" retry
            SamplingError::StreamError { error_type, .. } => {
                error_type.eq_ignore_ascii_case("overloaded_error")
                    || error_type.eq_ignore_ascii_case("service_unavailable_error")
            }
            _ => false,
        }
    }

    /// Retry vetoes shared by every retry loop: the sampler actor's `classify_error` and one-shot callers like `/btw`.
    /// `x-should-retry: false`: the server says the request content caused the failure, not something transient;
    /// Context-length overflow or a chat-template refusal: deterministic. Re-sending the same payload always fails.
    pub fn is_retry_vetoed(&self) -> bool {
        self.should_retry_header() == Some(false)
            || self.is_context_length_error()
            || self.is_chat_template_error()
    }
}

impl From<xai_grok_net::Error> for SamplingError {
    fn from(value: xai_grok_net::Error) -> Self {
        Self::Http(value)
    }
}

impl From<serde_json::Error> for SamplingError {
    fn from(value: serde_json::Error) -> Self {
        tracing::debug!("Serde deserialization error: {:?}", &value);
        Self::Serialization(value)
    }
}

/// OpenAI-standard provider error format: `{"error": {"message": "...", "type": "..."}}`.
#[derive(Debug, Deserialize)]
struct ErrorResponse {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    message: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Semantic code (e.g. [`INVALID_IMAGE_ERROR_CODE`]), distinct from the `type` slot.
    #[serde(default, deserialize_with = "lenient_code")]
    code: Option<String>,
}

/// Flat error from the Grok proxy/gateway: `{"code": "...", "error": "..."}`. Flat bodies with a non-string code (e.g.
/// `{"code":429,"error":"... [WKE=...]"}`) must keep failing this parse so they reach the provider fallback. The fallback
/// strips `[WKE=...]` markers and lifts slugs; routing them through the rigid path would leak raw markers to users.
#[derive(Debug, Deserialize)]
struct FlatErrorResponse {
    error: String,
    #[serde(default)]
    code: Option<String>,
}

/// Some provider dialects put non-strings in the nested `code` slot (e.g. `"code": 429`).
/// A strict `Option<String>` would fail the whole envelope parse and turn the stream error into a `Serialization` error.
/// Swallow non-string codes instead of rejecting the envelope.
fn lenient_code<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Some(s),
        _ => None,
    })
}

/// Fields extracted from an error payload by [`try_parse_error`].
struct ParsedError {
    error_type: String,
    message: String,
    /// The envelope's `code` slot: nested envelopes pass through verbatim.
    /// The flat envelope's slot is overloaded (gRPC kebab codes, type slots), so only semantic values surface from it.
    code: Option<ApiErrorCode>,
}

/// Extract the error fields from either error format.
fn try_parse_error(data: &str) -> Option<ParsedError> {
    if let Ok(resp) = serde_json::from_str::<ErrorResponse>(data) {
        return Some(ParsedError {
            error_type: resp.error.kind.unwrap_or_else(|| "unknown".to_string()),
            message: resp
                .error
                .message
                .unwrap_or_else(|| "unknown error".to_string()),
            code: resp.error.code.as_deref().map(ApiErrorCode::parse),
        });
    }
    if let Ok(flat) = serde_json::from_str::<FlatErrorResponse>(data) {
        let code = flat
            .code
            .as_deref()
            .map(ApiErrorCode::parse)
            .filter(|c| !matches!(c, ApiErrorCode::Other(_)));
        return Some(ParsedError {
            code,
            error_type: flat.code.unwrap_or_else(|| "server_error".to_string()),
            message: flat.error,
        });
    }
    None
}

/// Semantic `error.code` from a raw error body. Nested envelopes yield their code verbatim.
/// The flat envelope overloads its `code` slot with gRPC kebab codes and type slots, so only exact semantic values surface from it.
pub fn parse_error_code(bytes: &[u8]) -> Option<ApiErrorCode> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(try_parse_error)?
        .code
}

/// The reason in a llama.cpp chat-template trace, which reads
/// "While executing <node> at line N in source: <source> Error: <reason>".
fn chat_template_refusal(message: &str) -> Option<&str> {
    let (_, trace) = message.split_once("While executing ")?;
    let (_, reason) = trace
        .rsplit_once("\nError: ")
        .or_else(|| trace.rsplit_once("Error: "))?;
    let reason = reason.trim();
    let reason = reason
        .strip_prefix("Jinja Exception:")
        .unwrap_or(reason)
        .trim();
    (!reason.is_empty()).then_some(reason)
}

/// The whole error text a user gets. A chat-template trace ends with its
/// reason, so the reason is repeated in front of the trace.
pub(crate) fn user_error_text(message: &str) -> String {
    let message = message.trim();
    match chat_template_refusal(message) {
        Some(reason) => {
            format!("The model's chat template refused the request: {reason}\n{message}")
        }
        None => message.to_owned(),
    }
}

/// Short status-based copy when the body is not a structured JSON error.
///
/// Edge proxies (Cloudflare 52x, 502/503/504) return HTML pages; we never sniff body text, so only the HTTP status drives this fallback.
pub fn status_user_message(status: StatusCode) -> String {
    status_copy(status, "The server", "the server")
}

/// As [`status_user_message`], naming the service that answered. Every
/// provider shares this copy.
pub fn status_user_message_from(status: StatusCode, service: &str) -> String {
    status_copy(status, service, service)
}

/// The status phrase.
fn status_copy(status: StatusCode, subject: &str, service: &str) -> String {
    match status.as_u16() {
        code @ 502..=504 => format!(
            "{subject} is temporarily unavailable. Please try again in a moment. (HTTP {code})."
        ),
        // Upstream capacity, not an edge failure — see [`SamplingError::is_overloaded`].
        code @ 529 => format!(
            "{subject} is temporarily overloaded. Please try again in a moment. (HTTP {code})."
        ),
        code @ 520..=524 | code @ 530 => format!(
            "Connection to {service} timed out or was interrupted. Please try again. (HTTP {code})."
        ),
        // Cloudflare origin TLS (handshake / invalid certificate) — not transient.
        code @ 525 | code @ 526 => {
            format!("Secure connection to {service} failed. (HTTP {code}).")
        }
        code if status.is_server_error() => {
            format!("Something went wrong on the server (HTTP {code}).")
        }
        code => format!("Request failed (HTTP {code})."),
    }
}

/// Format a known JSON error envelope; `None` if the body is not structured.
fn structured_error_message(bytes: &[u8]) -> Option<String> {
    let rigid = std::str::from_utf8(bytes).ok().and_then(try_parse_error);
    if let Some(ParsedError {
        error_type,
        message,
        ..
    }) = &rigid
        && message != "unknown error"
    {
        if let Some(inner) = parse_provider_error_str(message)
            && inner.message != *message
            && !inner.message_is_markup()
        {
            return Some(inner.display_message());
        }
        let msg = if error_type == "unknown" || error_type == "server_error" {
            message.clone()
        } else {
            format!("{error_type}: {message}")
        };
        return Some(user_error_text(&msg));
    }
    if let Some(parsed) = parse_provider_error(bytes)
        && !parsed.message_is_markup()
    {
        return Some(parsed.display_message());
    }
    rigid.map(|parsed| user_error_text(&parsed.message))
}

/// Parse an API error body into a short string.
pub fn parse_error_bytes(bytes: &[u8]) -> String {
    structured_error_message(bytes).unwrap_or_else(|| "upstream error".into())
}

/// A plain-text error body, trimmed. `None` for an empty body or
/// markup. A gateway or an inference server often answers in plain text.
fn plain_text_error_message(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    Some(user_error_text(text))
}

/// User-facing message for a failed API call. A structured JSON error
/// envelope keeps its message. A plain-text body is shown after the status.
/// Markup and an empty body map to a status phrase.
pub fn user_facing_api_error_message(status: StatusCode, bytes: &[u8]) -> String {
    if let Some(message) = structured_error_message(bytes) {
        return message;
    }
    match plain_text_error_message(bytes) {
        Some(text) => format!("HTTP {}: {text}", status.as_u16()),
        None => status_user_message(status),
    }
}

/// Servers answer it with an empty or contentless body, which leaves the bare
/// message ("Request failed (HTTP 404).") describing nothing a user can act
/// on. Other statuses are about the request, not the address, and keep their
/// message.
pub fn api_error_message_for_endpoint(status: StatusCode, bytes: &[u8], endpoint: &str) -> String {
    let host = xai_grok_net::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    let message = match (structured_error_message(bytes), &host) {
        (Some(message), _) => message,
        (None, Some(host)) => match plain_text_error_message(bytes) {
            Some(text) => format!("{host} answered HTTP {}: {text}", status.as_u16()),
            None => status_user_message_from(status, host),
        },
        (None, None) => user_facing_api_error_message(status, bytes),
    };
    if status == StatusCode::NOT_FOUND {
        format!("{message} No such endpoint: {endpoint}")
    } else {
        message
    }
}

/// Adds the tool name after each `tools.N` or `tools[N]` path in a provider
/// message. A provider names a rejected tool by its position in the request,
/// and only the request knows which tool sits there.
pub fn name_tool_indices(message: &str, tool_names: &[&str]) -> String {
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(found) = message[search..].find("tools") {
        let start = search + found;
        search = start + "tools".len();
        let inside_a_word = start
            .checked_sub(1)
            .and_then(|i| bytes.get(i))
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        if inside_a_word {
            continue;
        }
        let Some(index_end) = indexed_segment_end(bytes, search) else {
            continue;
        };
        let digits = message[search + 1..index_end].trim_end_matches(']');
        let Some(name) = digits.parse::<usize>().ok().and_then(|i| tool_names.get(i)) else {
            continue;
        };
        let path_end = message[index_end..]
            .find(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '"' | '\'' | ')'))
            .map_or(message.len(), |i| index_end + i);
        out.push_str(&message[copied..path_end]);
        out.push_str(&format!(" (tool `{name}`)"));
        copied = path_end;
        search = path_end;
    }
    out.push_str(&message[copied..]);
    out
}

/// The end of a `.N` or `[N]` segment starting at `at`.
fn indexed_segment_end(bytes: &[u8], at: usize) -> Option<usize> {
    let open = *bytes.get(at)?;
    if open != b'.' && open != b'[' {
        return None;
    }
    let digits = bytes
        .get(at + 1..)?
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let end = at + 1 + digits;
    match open {
        b'[' if bytes.get(end) == Some(&b']') => Some(end + 1),
        b'[' => None,
        _ => Some(end),
    }
}

pub fn try_parse_stream_error(data: &str) -> Option<SamplingError> {
    let ParsedError {
        error_type,
        message,
        code,
    } = try_parse_error(data)?;
    tracing::warn!(error_type, message, "Server-side stream error");
    Some(SamplingError::StreamError {
        error_type,
        message,
        code,
    })
}

/// Shared size-overflow text detector: a single definition (in the compaction engine) so the turn path and compaction loops can't drift.
pub use xai_grok_compaction::is_context_length_error;

/// Whether an HTTP status is worth retrying: the rule CCP publishes in `x-should-retry` (429 and any 5xx), minus Cloudflare's origin-TLS 525/526.
/// Requests reach CCP through the Cloudflare edge, which answers with its own 52x pages when the origin is unreachable.
pub fn is_retryable_api_status(status: StatusCode) -> bool {
    RetryPolicy::edge_client().should_retry(status.as_u16())
}

/// Render an error with every cause in its `source()` chain. request prints
/// only a category, such as "error decoding response body". The real cause (a
/// reset stream, an early EOF, a timeout) is in the chain.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let part = cause.to_string();
        if !part.is_empty() && !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = cause.source();
    }
    text
}

/// Decide whether a transport error is worth retrying. A credential refusal is not.
pub fn is_retryable_request(err: &xai_grok_net::Error) -> bool {
    if err.is_timeout() || err.is_connect() {
        return true;
    }

    if err.is_status() {
        return err.status().is_some_and(is_retryable_api_status);
    }

    if err.is_request() || err.is_body() {
        return true;
    }

    // A decode failure is a body that stopped arriving mid-read, not a
    // deterministic fault: request renders it "error decoding response body".
    if err.is_decode() {
        return true;
    }

    false
}

/// Capacity-style provider text: "Overloaded" / `overloaded_error` (possibly proxy-wrapped) or `service_unavailable_error` (503-shaped capacity).
fn message_looks_overloaded(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("overloaded") || m.contains("service_unavailable_error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_timing_reads_every_metric_of_every_line() {
        let metrics = parse_server_timing([
            "upstream;dur=412.5;desc=\"openrouter, via relay\", cache;desc=miss",
            "edge; DUR=3",
        ]);
        let read: Vec<_> = metrics
            .iter()
            .map(|m| (m.name.as_str(), m.dur_ms, m.desc.as_deref()))
            .collect();
        assert_eq!(
            read,
            [
                ("upstream", Some(412.5), Some("openrouter, via relay")),
                ("cache", None, Some("miss")),
                ("edge", Some(3.0), None),
            ]
        );
    }

    #[test]
    fn server_timing_drops_what_it_cannot_read() {
        let metrics = parse_server_timing([";dur=4, , slow;dur=fast;desc=\"\", nan;dur=NaN"]);
        let read: Vec<_> = metrics
            .iter()
            .map(|m| (m.name.as_str(), m.dur_ms, m.desc.as_deref()))
            .collect();
        assert_eq!(read, [("slow", None, None), ("nan", None, None)]);
    }

    #[test]
    fn saved_percent_is_for_a_compressed_body_only() {
        let sent = |encoding, plain_bytes, wire_bytes| RequestTransport {
            encoding,
            plain_bytes,
            wire_bytes,
            ..Default::default()
        };
        assert_eq!(sent(BodyEncoding::Plain, 1000, 1000).saved_percent(), None);
        assert_eq!(sent(BodyEncoding::Zstd, 0, 0).saved_percent(), None);
        assert_eq!(
            sent(BodyEncoding::Zstd, 1000, 250).saved_percent(),
            Some(75)
        );
        assert_eq!(
            sent(BodyEncoding::ZstdDelta, 100_000, 400).saved_percent(),
            Some(99)
        );
        // A frame can be larger than a body that does not compress.
        assert_eq!(sent(BodyEncoding::Zstd, 100, 130).saved_percent(), Some(0));
    }

    #[test]
    fn overloaded_detects_stream_and_api_shapes() {
        assert!(
            SamplingError::StreamError {
                error_type: "overloaded_error".into(),
                message: "Overloaded".into(),
                code: None,
            }
            .is_overloaded()
        );
        assert!(
            SamplingError::Api {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: "stream error (overloaded_error): Overloaded".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }
            .is_overloaded()
        );
        assert!(
            SamplingError::Api {
                status: StatusCode::from_u16(529).unwrap(),
                message: "capacity".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }
            .is_overloaded()
        );
        assert!(
            SamplingError::Api {
                status: StatusCode::from_u16(529).unwrap(),
                message: "capacity".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }
            .is_retryable()
        );
        assert!(!SamplingError::auth_unknown("nope").is_overloaded());
        assert!(
            !SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message: "invalid json".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }
            .is_overloaded()
        );
        // Only server errors classify on message text; a 4xx that merely mentions "overloaded" is a request error, not capacity
        assert!(
            !SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message: "field `overloaded` is not a valid parameter".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }
            .is_overloaded()
        );
        // Stream errors classify on the parsed error_type only; a request-shaped stream error mentioning "overloaded" is not capacity
        assert!(
            !SamplingError::StreamError {
                error_type: "invalid_request_error".into(),
                message: "tool result mentions overloaded".into(),
                code: None,
            }
            .is_overloaded()
        );
        assert!(
            SamplingError::StreamError {
                error_type: "service_unavailable_error".into(),
                message: "upstream capacity".into(),
                code: None,
            }
            .is_overloaded()
        );
    }

    #[test]
    fn overloaded_message_matches_backend_variants() {
        // 5xx messages that classify as capacity.
        for msg in [
            "Overloaded",
            "stream error (overloaded_error): Overloaded",
            "overloaded_error",
            "service_unavailable_error: try again",
        ] {
            assert!(
                SamplingError::Api {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: msg.into(),
                    model_metadata: None,
                    retry_after_secs: None,
                    should_retry: None,
                    error_code: None,
                }
                .is_overloaded(),
                "expected overloaded for message: {msg}"
            );
        }
        // 5xx messages that do not.
        for msg in ["upstream connect timeout", "internal error"] {
            assert!(
                !SamplingError::Api {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: msg.into(),
                    model_metadata: None,
                    retry_after_secs: None,
                    should_retry: None,
                    error_code: None,
                }
                .is_overloaded(),
                "expected not overloaded for message: {msg}"
            );
        }
    }

    #[test]
    fn retry_veto_covers_header_and_context_length() {
        let vetoed_by_header = SamplingError::Api {
            status: StatusCode::from_u16(529).unwrap(),
            message: "capacity".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: Some(false),
            error_code: None,
        };
        assert!(vetoed_by_header.is_retry_vetoed());

        let vetoed_by_context = SamplingError::Api {
            status: StatusCode::from_u16(529).unwrap(),
            message: "prompt is too long: 300000 tokens > 200000 maximum".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(vetoed_by_context.is_retry_vetoed());

        let not_vetoed = SamplingError::Api {
            status: StatusCode::from_u16(529).unwrap(),
            message: "capacity".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!not_vetoed.is_retry_vetoed());
    }

    #[test]
    fn tpm_429_with_retry_after_escapes_the_size_text_veto() {
        let tpm =
            |retry_after_secs: Option<u64>, error_code: Option<ApiErrorCode>| SamplingError::Api {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: "Request too large for model: Limit 30000, Requested 50000 \
                          tokens per min"
                    .into(),
                model_metadata: None,
                retry_after_secs,
                should_retry: None,
                error_code,
            };
        // Retry-After promises capacity later; size wording alone must not fast-fail the backoff path
        let backs_off = tpm(Some(7), None);
        assert!(!backs_off.is_context_length_error());
        assert!(!backs_off.is_retry_vetoed());
        // No Retry-After: the request exceeds the cap outright, so fail fast
        let no_retry_after = tpm(None, None);
        assert!(no_retry_after.is_context_length_error());
        assert!(no_retry_after.is_retry_vetoed());
        // A structured size code cannot be an echo, so it is vetoed even with Retry-After
        let coded = tpm(Some(7), Some(ApiErrorCode::parse("request_too_large")));
        assert!(coded.is_context_length_error());
        assert!(coded.is_retry_vetoed());
    }

    // The canonical wording table lives beside the detector in xai-grok-compaction; tests here pin only crate-local couplings
    #[test]
    fn context_length_error_method_delegates_to_shared_detector() {
        let api = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "none: The prompt is too long for this model's context window.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(api.is_context_length_error());
        assert!(
            SamplingError::StreamError {
                error_type: "overloaded_error".into(),
                message: "prompt is too long".into(),
                code: None,
            }
            .is_context_length_error()
        );
        assert!(!SamplingError::auth_unknown("nope").is_context_length_error());
    }

    #[test]
    fn size_overflow_error_codes_parse_structurally() {
        for code in [
            "413",
            "payload_too_large",
            "exceed_context_size_error",
            "request_too_large",
            "context_length_exceeded",
        ] {
            assert!(is_size_overflow_error_code(code), "should match: {code}");
            let parsed = ApiErrorCode::parse(code);
            assert!(parsed.is_size_overflow(), "should be overflow: {code}");
            // Verbatim round-trip keeps wire serialization byte-identical.
            assert_eq!(parsed.as_str(), code);
        }
        for code in ["400", "429", "invalid_request_error", "overloaded_error"] {
            assert!(
                !is_size_overflow_error_code(code),
                "should not match: {code}"
            );
            assert!(!ApiErrorCode::parse(code).is_size_overflow());
        }
        // Byte-size subset: image stripping is a remedy for byte caps only.
        for code in ["413", "payload_too_large", "request_too_large"] {
            assert!(is_byte_size_overflow_error_code(code), "byte-size: {code}");
            assert!(ApiErrorCode::parse(code).is_byte_size_overflow());
        }
        for code in ["exceed_context_size_error", "context_length_exceeded"] {
            assert!(
                !is_byte_size_overflow_error_code(code),
                "token slug must not be byte-size: {code}"
            );
            assert!(!ApiErrorCode::parse(code).is_byte_size_overflow());
        }
    }

    #[test]
    fn text_and_structured_detectors_agree_on_named_size_slugs() {
        // Numeric "413" is a status, not a slug: the text detector matches
        // rendered "413 <reason phrase>", not a bare "413:" prefix.
        for slug in [
            "payload_too_large",
            "exceed_context_size_error",
            "context_length_exceeded",
            "request_too_large",
        ] {
            assert!(is_size_overflow_error_code(slug), "structured: {slug}");
            assert!(
                is_context_length_error(&format!("{slug}: request rejected")),
                "text detector must match structured slug {slug}"
            );
        }
    }

    #[test]
    fn flat_envelope_size_slug_survives_semantic_code_filter() {
        // Size slugs are semantic and must survive the flat envelope's semantic-value filter so downstream classification sees them
        assert_eq!(
            parse_error_code(
                br#"{"code":"payload_too_large","error":"Chat history exceeds the limit"}"#
            ),
            Some(ApiErrorCode::ContextOverflow("payload_too_large".into())),
        );
        // Non-semantic flat codes are still filtered out.
        assert_eq!(
            parse_error_code(br#"{"code":"invalid-argument","error":"boom"}"#),
            None,
        );
    }

    #[test]
    fn structured_size_code_with_opaque_message_is_context_length_error() {
        // The code slot alone must classify when the text matches nothing.
        let stream = SamplingError::StreamError {
            error_type: "BAD_REQUEST".into(),
            message: "request rejected".into(),
            code: Some(ApiErrorCode::parse("request_too_large")),
        };
        assert!(stream.is_context_length_error());

        let api = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "request rejected".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: Some(ApiErrorCode::parse("413")),
        };
        assert!(api.is_context_length_error());

        // An opaque error with a non-size code stays non-size.
        let opaque = SamplingError::StreamError {
            error_type: "server_error".into(),
            message: "internal error".into(),
            code: Some(ApiErrorCode::parse("overloaded_error")),
        };
        assert!(!opaque.is_context_length_error());
    }

    #[test]
    fn serialization_message_stays_serialization_and_retryable() {
        let err = SamplingError::serialization_message("bad payload at line 1 column 7");
        assert!(matches!(err, SamplingError::Serialization(_)));
        assert!(err.is_retryable(), "a parse failure re-sends the request");
        assert!(err.to_string().contains("bad payload at line 1 column 7"));
    }

    #[test]
    fn serialization_from_rendered_round_trips_display() {
        // Derived from a REAL error's Display so a template rewording cannot silently desynchronize the strip from the prefix it mirrors
        let original =
            SamplingError::Serialization(serde_json::from_str::<i32>("not a number").unwrap_err());
        let rendered = original.to_string();
        let rebuilt = SamplingError::serialization_from_rendered(&rendered);
        assert!(matches!(rebuilt, SamplingError::Serialization(_)));
        assert!(rebuilt.is_retryable());
        assert_eq!(
            rebuilt.to_string(),
            rendered,
            "rendered Display must round-trip without double-prefixing"
        );
        // Bare (non-rendered) input gains the prefix exactly once.
        assert_eq!(
            SamplingError::serialization_from_rendered("bare message").to_string(),
            format!("{SERIALIZATION_DISPLAY_PREFIX}bare message"),
        );
    }

    #[test]
    fn idle_timeout_is_not_retryable() {
        let err = SamplingError::IdleTimeout { elapsed_secs: 300 };
        assert!(
            !err.is_retryable(),
            "IdleTimeout must not be retried — would cause 3× amplification"
        );
    }

    #[test]
    fn event_stream_error_is_retryable() {
        let err = SamplingError::EventStreamError("connection reset".into());
        assert!(err.is_retryable());
        assert!(err.is_stream_interrupted());
    }

    /// The real thing request produces when a body it is reading does not
    /// decode. Its Display is "error decoding response body".
    async fn decode_error() -> xai_grok_net::Error {
        let response = xai_grok_net::Response::from(http::Response::new("this is not json"));
        response
            .json::<serde_json::Value>()
            .await
            .expect_err("invalid JSON must fail to decode")
            .into()
    }

    #[tokio::test]
    async fn a_body_decode_failure_is_a_retryable_stream_interruption() {
        let err = decode_error().await;
        assert!(err.is_decode(), "request classified this as {err:?}");
        assert!(
            is_retryable_request(&err),
            "a body that stopped arriving is transient, not fatal"
        );
        let err = SamplingError::Http(err);
        assert!(err.is_retryable());
        assert!(err.is_stream_interrupted());
    }

    #[tokio::test]
    async fn a_decode_failure_carries_its_cause_not_only_its_category() {
        let rendered = SamplingError::Http(decode_error().await).to_string();
        assert!(
            rendered.starts_with("request error: error decoding response body: "),
            "the category comes first, then the cause: {rendered}"
        );
        assert!(
            rendered.contains("expected ident"),
            "serde's own reason for the failure must reach the user: {rendered}"
        );
    }

    #[test]
    fn a_tool_index_in_a_provider_message_gains_the_tool_name() {
        let names = ["read_file", "mcp__github__search_code"];
        assert_eq!(
            name_tool_indices(
                "invalid_request_error: tools.1.custom.input_schema: input_schema does not support oneOf",
                &names,
            ),
            "invalid_request_error: tools.1.custom.input_schema (tool `mcp__github__search_code`): \
             input_schema does not support oneOf"
        );
        assert_eq!(
            name_tool_indices("Invalid schema at tools[0].function.parameters", &names),
            "Invalid schema at tools[0].function.parameters (tool `read_file`)"
        );
    }

    #[test]
    fn a_tool_index_past_the_request_or_inside_a_word_is_left_alone() {
        let names = ["read_file"];
        for message in [
            "tools.7.custom.input_schema: bad",
            "mytools.0: bad",
            "tools: must be an array",
            "tools[0 is not closed",
        ] {
            assert_eq!(name_tool_indices(message, &names), message);
        }
    }

    #[test]
    fn a_status_fallback_names_the_host_that_answered() {
        let msg = api_error_message_for_endpoint(
            StatusCode::BAD_GATEWAY,
            b"<html>bad gateway</html>",
            "https://api.anthropic.com/v1/messages",
        );
        assert_eq!(
            msg,
            "api.anthropic.com is temporarily unavailable. Please try again in a moment. (HTTP 502)."
        );
        assert!(!status_user_message(StatusCode::BAD_GATEWAY).contains("Grok"));
    }

    #[test]
    fn a_request_stream_error_names_the_request_not_the_http_crate() {
        let msg =
            SamplingError::EventStreamError("error decoding response body".into()).to_string();
        assert_eq!(msg, "request stream error: error decoding response body");
    }

    #[test]
    fn errors_that_are_not_stream_interruptions() {
        assert!(!SamplingError::IdleTimeout { elapsed_secs: 5 }.is_stream_interrupted());
        assert!(
            !SamplingError::StreamError {
                error_type: "overloaded_error".into(),
                message: "busy".into(),
                code: None,
            }
            .is_stream_interrupted(),
            "a server-sent stream error is the server's verdict, not a dropped connection"
        );
    }

    #[test]
    fn idle_timeout_display() {
        let err = SamplingError::IdleTimeout { elapsed_secs: 120 };
        let msg = err.to_string();
        assert!(
            msg.contains("120s"),
            "Display should include elapsed_secs: {msg}"
        );
    }

    #[test]
    fn try_parse_stream_error_flat_format() {
        let data = r#"{"code":"The service is currently unavailable","error":"Service temporarily unavailable. The model did not respond to this request."}"#;
        let err = try_parse_stream_error(data).expect("should parse flat error");
        match err {
            SamplingError::StreamError {
                error_type,
                message,
                code,
            } => {
                assert_eq!(error_type, "The service is currently unavailable");
                assert_eq!(
                    message,
                    "Service temporarily unavailable. The model did not respond to this request."
                );
                assert_eq!(
                    code, None,
                    "flat-format code is a type slot, not this contract"
                );
            }
            other => panic!("expected StreamError, got {other:?}"),
        }
    }

    #[test]
    fn try_parse_stream_error_valid_chunk_returns_none() {
        let data = r#"{"id":"abc","object":"chat.completion.chunk","created":0,"model":"test","choices":[]}"#;
        assert!(
            try_parse_stream_error(data).is_none(),
            "valid chunk should not be parsed as error"
        );
    }

    #[test]
    fn parse_error_bytes_flat_format() {
        let bytes =
            br#"{"code":"The service is currently unavailable","error":"Service temporarily unavailable."}"#;
        let msg = parse_error_bytes(bytes);
        assert_eq!(
            msg,
            "The service is currently unavailable: Service temporarily unavailable."
        );
    }

    #[test]
    fn parse_error_bytes_rejects_non_json_body() {
        let html = br#"<!DOCTYPE html>
<html lang="en-US">
<head><title>grok.invalid | 524: A timeout occurred</title></head>
<body><h1>A timeout occurred Error code 524</h1></body>
</html>"#;
        let msg = parse_error_bytes(html);
        assert_eq!(msg, "upstream error");
        // Plain non-JSON text is also rejected (no body sniffing).
        assert_eq!(
            parse_error_bytes(b"some random gateway text"),
            "upstream error"
        );
    }

    /// Without it the message is "Request failed (HTTP 404)." -- true, and
    /// no help at all in telling a wrong base URL from a wrong path from a
    /// model. That model is not served there.
    #[test]
    fn a_404_names_the_endpoint_and_other_statuses_do_not() {
        let url = "https://api.example.com/v1/responses";

        let not_found = api_error_message_for_endpoint(StatusCode::NOT_FOUND, b"", url);
        assert!(
            not_found.contains(url),
            "a 404 must name the endpoint that does not exist: {not_found}"
        );

        // An empty body is a later common shape, and the status text alone
        // carries no address.
        assert!(
            !user_facing_api_error_message(StatusCode::NOT_FOUND, b"").contains(url),
            "precondition: the plain message has no URL to begin with"
        );

        // Other statuses are about the request, not the address.
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            let message = api_error_message_for_endpoint(status, b"", url);
            assert_eq!(
                message,
                user_facing_api_error_message(status, b""),
                "{status} must keep its message unchanged"
            );
        }

        // A server that does explain itself keeps its explanation.
        let structured = br#"{"error":{"message":"model gpt-9 does not exist"}}"#;
        let message = api_error_message_for_endpoint(StatusCode::NOT_FOUND, structured, url);
        assert!(
            message.contains("model gpt-9 does not exist") && message.contains(url),
            "a structured 404 keeps its message AND gains the endpoint: {message}"
        );
    }

    #[test]
    fn user_facing_api_error_message_maps_html_by_status_and_shows_plain_text() {
        let html = br#"<!DOCTYPE html><html><body>timeout</body></html>"#;
        let msg = user_facing_api_error_message(StatusCode::from_u16(524).unwrap(), html);
        assert_eq!(msg, status_user_message(StatusCode::from_u16(524).unwrap()));

        let msg_503 = user_facing_api_error_message(
            StatusCode::SERVICE_UNAVAILABLE,
            b"  upstream model is loading  ",
        );
        assert_eq!(
            msg_503, "HTTP 503: upstream model is loading",
            "a plain-text body is the server's own reason, so it is shown"
        );
    }

    #[test]
    fn user_facing_keeps_json_error_message() {
        let bytes = br#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#;
        let msg = user_facing_api_error_message(StatusCode::TOO_MANY_REQUESTS, bytes);
        assert_eq!(msg, "rate_limit_error: rate limit exceeded");
    }

    /// Non-string `code` slots (numeric HTTP codes from provider dialects) must not fail the envelope parse.
    /// Mid-stream, a failed parse falls through to the chunk parse and surfaces a `Serialization` error where a `StreamError` is correct.
    #[test]
    fn numeric_code_dialects_still_parse_as_envelopes() {
        // Nested envelope: the code is swallowed, the message surfaces.
        let bytes = br#"{"error":{"message":"Provider returned error","code":429}}"#;
        let msg = user_facing_api_error_message(StatusCode::TOO_MANY_REQUESTS, bytes);
        assert_eq!(msg, "Provider returned error");
        assert_eq!(parse_error_code(bytes), None);

        // Mid-stream: still a retryable StreamError.
        let data =
            r#"{"error":{"message":"upstream overloaded","type":"overloaded_error","code":503}}"#;
        let err = try_parse_stream_error(data).expect("numeric-code envelope must still parse");
        assert!(err.is_retryable(), "stream errors must stay retryable");
        match err {
            SamplingError::StreamError {
                error_type, code, ..
            } => {
                assert_eq!(error_type, "overloaded_error");
                assert_eq!(code, None);
            }
            other => panic!("expected StreamError, got {other:?}"),
        }

        // Flat envelope with a non-string code: stays STRICT
        // It must keep failing the rigid parse so the provider fallback runs
        // That path strips `[WKE=...]` machine markers; the rigid path would leak them
        let bytes =
            br#"{"code":429,"error":"You ran out of credits. [WKE=personal-team-blocked:spending-limit]"}"#;
        assert_eq!(parse_error_code(bytes), None);
        let msg = user_facing_api_error_message(StatusCode::TOO_MANY_REQUESTS, bytes);
        assert!(
            !msg.contains("[WKE="),
            "flat numeric-code bodies must reach the WKE-stripping fallback, got: {msg}"
        );
    }

    #[test]
    fn user_facing_surfaces_dialects_the_rigid_parse_rejects() {
        let bytes = br#"{"message":"The model is not ready for inference"}"#;
        let msg = user_facing_api_error_message(StatusCode::TOO_MANY_REQUESTS, bytes);
        assert_eq!(msg, "The model is not ready for inference");

        let bytes =
            br#"[{"error":{"code":429,"message":"Quota exceeded","status":"RESOURCE_EXHAUSTED"}}]"#;
        let msg = user_facing_api_error_message(StatusCode::TOO_MANY_REQUESTS, bytes);
        assert_eq!(msg, "Quota exceeded");

        let bytes = br#""A request may either be streaming or deferred, but not both.""#;
        let msg = user_facing_api_error_message(StatusCode::BAD_REQUEST, bytes);
        assert_eq!(
            msg,
            "A request may either be streaming or deferred, but not both."
        );
    }

    #[test]
    fn user_facing_unwraps_double_encoded_relay_bodies() {
        let bytes = br#"{"error":"{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Values detected in request that violate rules: JWT Token\"}}"}"#;
        let msg = user_facing_api_error_message(StatusCode::BAD_REQUEST, bytes);
        assert_eq!(
            msg,
            "invalid_request_error: Values detected in request that violate rules: JWT Token"
        );
    }

    #[test]
    fn user_facing_never_surfaces_double_encoded_html() {
        let bytes = br#"{"error":"<html><body>502 Bad Gateway</body></html>"}"#;
        let msg = user_facing_api_error_message(StatusCode::BAD_GATEWAY, bytes);
        assert_eq!(msg, "<html><body>502 Bad Gateway</body></html>");
    }

    #[test]
    fn user_facing_rigid_shapes_are_unchanged_by_the_fallback() {
        for (body, expected) in [
            (
                r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#,
                "rate_limit_error: rate limit exceeded",
            ),
            (
                r#"{"code":"The service is currently unavailable","error":"Service temporarily unavailable."}"#,
                "The service is currently unavailable: Service temporarily unavailable.",
            ),
            (
                r#"{"error":{"message":"Overloaded","type":"overloaded_error"}}"#,
                "overloaded_error: Overloaded",
            ),
            (r#"{"error":{"message":"boom","type":"unknown"}}"#, "boom"),
        ] {
            assert_eq!(
                user_facing_api_error_message(StatusCode::INTERNAL_SERVER_ERROR, body.as_bytes()),
                expected,
                "body: {body}"
            );
        }
    }

    #[test]
    fn a_long_error_message_is_not_cut() {
        let long_msg = "x".repeat(20_000);
        let bytes = format!(r#"{{"error":{{"message":"{long_msg}","type":"server_error"}}}}"#);
        assert_eq!(parse_error_bytes(bytes.as_bytes()), long_msg);
    }

    /// The error a llama.cpp chat-template trace becomes. Its source names the effort, as a real template does.
    fn template_refusal(reason: &str) -> SamplingError {
        let source = "{%- if reasoning_effort not in levels %}\n".repeat(20);
        let trace = format!(
            "\n------------\nWhile executing CallExpression at line 9, column 20 in source:\n{source}\nError: Jinja Exception: {reason}"
        );
        let body = serde_json::json!({
            "type": "error",
            "error": { "type": "api_error", "message": trace },
        });
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        SamplingError::Api {
            status,
            message: api_error_message_for_endpoint(
                status,
                body.to_string().as_bytes(),
                "http://127.0.0.1:8080/v1/messages",
            ),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        }
    }

    #[test]
    fn a_template_refusal_of_the_effort_is_an_effort_rejection() {
        let err = template_refusal("Unexpected reasoning effort: xhigh");
        assert!(err.is_reasoning_effort_rejected_error(), "{err}");
        let text = err.to_string();
        assert!(
            text.contains("refused the request: Unexpected reasoning effort: xhigh\n"),
            "the reason comes first: {text}"
        );
        assert!(text.contains("While executing"), "the trace stays: {text}");
    }

    #[test]
    fn another_template_refusal_is_no_effort_rejection_and_is_not_retried() {
        let err = template_refusal("No user query found in messages.");
        assert!(!err.is_reasoning_effort_rejected_error(), "{err}");
        assert!(err.is_retry_vetoed(), "{err}");
    }

    /// Regression test: 403 Forbidden must NOT be classified as an auth error. Those cover content-safety blocks, ZDR-gated
    /// operations, and other usage-policy blocks. Misclassifying these as auth errors triggers a pointless OIDC refresh and
    /// surfaces as acp::Error::auth_required on the client.
    #[test]
    fn forbidden_is_not_auth_error() {
        let err = SamplingError::Api {
            status: StatusCode::FORBIDDEN,
            message: "Content violates usage guidelines.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_auth_error(),
            "403 Forbidden must not be treated as an auth error"
        );
    }

    #[test]
    fn unauthorized_is_auth_error() {
        let err = SamplingError::Api {
            status: StatusCode::UNAUTHORIZED,
            message: "Invalid or expired credentials".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            err.is_auth_error(),
            "401 Unauthorized must be an auth error"
        );
    }

    #[test]
    fn auth_variant_is_auth_error() {
        let err = SamplingError::auth_unknown("bad key");
        assert!(err.is_auth_error());
    }

    /// Known values round-trip; an unrecognized value from a newer peer degrades to `Unknown` instead of failing the containing payload.
    #[test]
    fn sent_credential_wire_compat() {
        for (json, expected) in [
            ("\"sent\"", SentCredential::Sent),
            ("\"missing\"", SentCredential::Missing),
            ("\"unknown\"", SentCredential::Unknown),
            ("\"some-future-variant\"", SentCredential::Unknown),
        ] {
            assert_eq!(
                serde_json::from_str::<SentCredential>(json).unwrap(),
                expected
            );
        }
        assert_eq!(
            serde_json::to_string(&SentCredential::Missing).unwrap(),
            "\"missing\""
        );
    }

    #[test]
    fn rate_limited_api_error_is_detected() {
        let err = SamplingError::Api {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "Rate limit exceeded".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_rate_limited());
        assert!(err.is_retryable(), "429 should be retryable");
        assert!(!err.is_auth_error());
        assert!(!err.is_payload_too_large());
    }

    #[test]
    fn non_rate_limit_errors_are_not_rate_limited() {
        let server_error = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!server_error.is_rate_limited());

        let auth_error = SamplingError::auth_unknown("bad key");
        assert!(!auth_error.is_rate_limited());

        let timeout = SamplingError::IdleTimeout { elapsed_secs: 30 };
        assert!(!timeout.is_rate_limited());
    }

    #[test]
    fn is_likely_body_rejected_is_http_only() {
        // Coded 413 / invalid_image are ServerRejected, not this heuristic.
        let payload_too_large = SamplingError::Api {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            message: "too large".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!payload_too_large.is_likely_body_rejected());
        assert!(payload_too_large.is_payload_too_large());
        // Pins the coupling between the Display template and the detector: the rendered status phrase makes any rendered 413 text-detectable
        assert!(is_context_length_error(&payload_too_large.to_string()));

        let invalid_image = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "nope".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: Some(ApiErrorCode::InvalidImage),
        };
        assert!(!invalid_image.is_likely_body_rejected());
        assert!(invalid_image.is_image_processing_error());

        assert!(
            !SamplingError::EventStreamError("connection reset".into()).is_likely_body_rejected()
        );
        assert!(!SamplingError::IdleTimeout { elapsed_secs: 5 }.is_likely_body_rejected());
    }

    #[test]
    fn retry_after_returns_header_value() {
        let err = SamplingError::Api {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "slow down".into(),
            model_metadata: None,
            retry_after_secs: Some(42),
            should_retry: None,
            error_code: None,
        };
        assert_eq!(err.retry_after(), Some(42));
    }

    #[test]
    fn retry_after_returns_none_when_absent() {
        let err = SamplingError::Api {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "slow down".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert_eq!(err.retry_after(), None);
    }

    #[test]
    fn retry_after_returns_none_for_non_api_errors() {
        assert_eq!(SamplingError::auth_unknown("x").retry_after(), None);
        assert_eq!(
            SamplingError::IdleTimeout { elapsed_secs: 10 }.retry_after(),
            None
        );
    }

    #[test]
    fn thinking_signature_400_is_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "messages.1.content.0: Invalid `signature` in `thinking` block".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_thinking_signature_error());
        assert!(
            !err.is_encrypted_content_error(),
            "a thinking signature is not the Responses API's encrypted_content"
        );
    }

    #[test]
    fn unrelated_signature_400_is_not_a_thinking_signature_error() {
        for message in [
            "Invalid `signature` in `redacted_thinking` block", // still ours
            "request signature verification failed",            // not ours
        ] {
            let err = SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message: message.into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            };
            assert_eq!(
                err.is_thinking_signature_error(),
                message.contains("thinking"),
                "{message}"
            );
        }
    }

    #[test]
    fn encrypted_content_400_is_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Could not decrypt the provided encrypted_content. Ensure the value is the unmodified encrypted_content from a previous response.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_encrypted_content_error());
        assert!(
            !err.is_retryable(),
            "encrypted_content errors must not be retried"
        );
    }

    #[test]
    fn encrypted_content_wrong_status_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "encrypted_content decryption failed".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_encrypted_content_error(),
            "only 400 should match, not 500"
        );
    }

    #[test]
    fn encrypted_content_unrelated_400_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Invalid model parameter".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_encrypted_content_error(),
            "unrelated 400 errors must not match"
        );
    }

    /// The reported trap: OpenRouter's "Reasoning is mandatory for this
    /// endpoint and cannot be disabled." The message fragment is matched
    /// case-insensitively.
    #[test]
    fn openrouter_reasoning_mandatory_400_is_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Reasoning is mandatory for this endpoint and cannot be disabled.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            err.is_reasoning_mandatory_error(),
            "the exact OpenRouter 400 must classify as reasoning-mandatory"
        );
    }

    #[test]
    fn reasoning_mandatory_matches_case_insensitively() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "reasoning is mandatory for this endpoint and cannot be disabled.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_reasoning_mandatory_error());
    }

    #[test]
    fn reasoning_mandatory_wrong_status_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "Reasoning is mandatory for this endpoint and cannot be disabled.".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_reasoning_mandatory_error(),
            "only a 400 should match, not a 5xx"
        );
    }

    #[test]
    fn reasoning_effort_rejection_is_detected_by_its_status_and_the_words_it_uses() {
        let api = |status, message: &str| SamplingError::Api {
            status,
            message: message.into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        let bad = "reasoning_effort must be one of [minimal, low, medium]";
        assert!(api(StatusCode::BAD_REQUEST, bad).is_reasoning_effort_rejected_error());
        assert!(api(StatusCode::UNPROCESSABLE_ENTITY, bad).is_reasoning_effort_rejected_error());
        assert!(api(StatusCode::INTERNAL_SERVER_ERROR, bad).is_reasoning_effort_rejected_error());
        assert!(!api(StatusCode::BAD_GATEWAY, bad).is_reasoning_effort_rejected_error());
        assert!(
            !api(StatusCode::INTERNAL_SERVER_ERROR, "best effort failed")
                .is_reasoning_effort_rejected_error()
        );
        assert!(
            !api(StatusCode::BAD_REQUEST, "context length exceeded")
                .is_reasoning_effort_rejected_error()
        );
        assert!(
            !api(
                StatusCode::BAD_REQUEST,
                "Reasoning is mandatory for this endpoint and cannot be disabled. (effort)"
            )
            .is_reasoning_effort_rejected_error()
        );
    }

    #[test]
    fn reasoning_mandatory_requires_the_phrase() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "reasoning_effort must be one of [minimal, low, medium]".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_reasoning_mandatory_error(),
            "a 400 without the mandatory phrase must not match"
        );
    }

    #[test]
    fn reasoning_mandatory_stream_errors_not_detected() {
        let err = SamplingError::StreamError {
            error_type: "invalid_request_error".into(),
            message: "Reasoning is mandatory for this endpoint and cannot be disabled.".into(),
            code: None,
        };
        assert!(
            !err.is_reasoning_mandatory_error(),
            "only Api errors classify; a stream error with the same text must not"
        );
    }

    #[test]
    fn image_input_unsupported_openrouter_404_detected() {
        let err = SamplingError::Api {
            status: StatusCode::NOT_FOUND,
            message: "No endpoints found that support image input".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_image_input_unsupported_error());
    }

    #[test]
    fn image_input_unsupported_matches_other_provider_wordings() {
        for (status, message) in [
            (
                StatusCode::BAD_REQUEST,
                "Invalid content type. image_url is only supported by certain models.",
            ),
            (
                StatusCode::BAD_REQUEST,
                "This model does not support image inputs",
            ),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "images are not supported for this model",
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "upstream error: 404: No endpoints found that support image input",
            ),
        ] {
            let err = SamplingError::Api {
                status,
                message: message.into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            };
            assert!(
                err.is_image_input_unsupported_error(),
                "expected a match for {status}: {message}"
            );
        }
    }

    #[test]
    fn image_input_unsupported_ignores_unrelated_errors() {
        for (status, message) in [
            (StatusCode::NOT_FOUND, "The model `gpt-9` does not exist"),
            (StatusCode::BAD_REQUEST, "Could not process image"),
            (StatusCode::TOO_MANY_REQUESTS, "support image input"),
        ] {
            let err = SamplingError::Api {
                status,
                message: message.into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            };
            assert!(
                !err.is_image_input_unsupported_error(),
                "unexpected match for {status}: {message}"
            );
        }
        assert!(
            !SamplingError::InvalidConfiguration("no endpoints support image input".into())
                .is_image_input_unsupported_error(),
            "only an API rejection carries this meaning"
        );
    }

    #[test]
    fn image_processing_error_direct_400_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Could not process image: unsupported format".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_image_processing_error());
        assert!(!err.is_encrypted_content_error());
    }

    #[test]
    fn image_processing_error_500_wrapped_detected() {
        let err = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "upstream error: 400 Bad Request: Could not process image".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_image_processing_error());
    }

    #[test]
    fn image_processing_error_unrelated_400_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Invalid model parameter".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!err.is_image_processing_error());
    }

    #[test]
    fn image_processing_error_unrelated_500_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal server error".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!err.is_image_processing_error());
    }

    #[test]
    fn image_processing_error_wrong_status_not_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_GATEWAY,
            message: "Could not process image".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_image_processing_error(),
            "only 400 and 500 should match"
        );
    }

    #[test]
    fn image_processing_error_400_is_not_retryable_standalone() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "Could not process image".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            !err.is_retryable(),
            "direct 400 must not be retryable by is_retryable()"
        );
    }

    fn api_400(message: &str) -> SamplingError {
        SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        }
    }

    fn api_400_with_code(message: &str, code: &str) -> SamplingError {
        SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: Some(ApiErrorCode::parse(code)),
        }
    }

    /// The semantic code classifies on its own, whatever the message says; a different code with the same wording never does.
    #[test]
    fn image_processing_error_code_is_the_signal() {
        let unknown_wording = "some future wording without the legacy phrase";
        assert!(
            api_400_with_code(unknown_wording, INVALID_IMAGE_ERROR_CODE)
                .is_image_processing_error()
        );
        // A 500 with a code: the shape every synthesized mid-stream failure takes (Responses-stream events and info round trips land on 500)
        // The status gate must admit it or mid-stream recovery silently dies
        assert!(
            SamplingError::Api {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: unknown_wording.into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: Some(ApiErrorCode::InvalidImage),
            }
            .is_image_processing_error()
        );
        assert!(
            !api_400_with_code(unknown_wording, "context_length_exceeded")
                .is_image_processing_error()
        );
        // Deliberate: server prose without the code does not strip
        // Any server new enough to emit these rejections stamps the code
        assert!(!api_400("Invalid base64-encoded image.").is_image_processing_error());
    }

    #[test]
    fn image_processing_error_image_content_path_detected() {
        let err = api_400(
            "invalid_request_error: messages.0.content.4.image.source.base64.data: \
             At least one of the image dimensions exceed max allowed size for \
             many-image requests: 2000 pixels",
        );
        assert!(err.is_image_processing_error());
    }

    #[test]
    fn image_processing_error_non_image_invalid_request_not_detected() {
        let err = api_400("invalid_request_error: messages.1.content.0.text: field required");
        assert!(!err.is_image_processing_error());
    }

    /// Mid-stream rejections strip only on the code: the server stamps stream errors too, and there is no legacy phrase to honor there.
    #[test]
    fn image_processing_error_stream_requires_code() {
        let stream = |code: Option<&str>, message: &str| SamplingError::StreamError {
            error_type: "invalid_request_error".into(),
            message: message.into(),
            code: code.map(ApiErrorCode::parse),
        };
        assert!(stream(Some(INVALID_IMAGE_ERROR_CODE), "anything").is_image_processing_error());
        assert!(!stream(Some("context_length_exceeded"), "anything").is_image_processing_error());
        // Deliberate: message text alone must not trigger a destructive strip
        assert!(
            !stream(None, "Base64 string of provided image cannot be decoded.")
                .is_image_processing_error()
        );
    }

    #[test]
    fn parse_error_code_extracts_semantic_codes() {
        // Nested envelope with a code.
        assert_eq!(
            parse_error_code(
                br#"{"error":{"message":"bad image","type":"invalid_request_error","code":"invalid_image"}}"#
            ),
            Some(ApiErrorCode::InvalidImage)
        );
        // Nested envelope without a code.
        assert_eq!(
            parse_error_code(br#"{"error":{"message":"boom","type":"server_error"}}"#),
            None
        );
        // Flat envelope: the server's non-stream image rejections arrive in this shape; only the exact semantic code is surfaced
        assert_eq!(
            parse_error_code(br#"{"code":"invalid_image","error":"Invalid PNG image."}"#),
            Some(ApiErrorCode::InvalidImage)
        );
        // Flat envelope's usual occupants (gRPC kebab codes, type slots) never surface
        assert_eq!(
            parse_error_code(br#"{"code":"invalid-argument","error":"bad request"}"#),
            None
        );
        assert_eq!(
            parse_error_code(br#"{"code":"server_error","error":"Service unavailable."}"#),
            None
        );
        // Unstructured bodies.
        assert_eq!(parse_error_code(b"<html>502</html>"), None);
    }

    #[test]
    fn try_parse_stream_error_captures_code() {
        let data = r#"{"error":{"message":"bad image","type":"invalid_request_error","code":"invalid_image"}}"#;
        match try_parse_stream_error(data) {
            Some(SamplingError::StreamError { code, .. }) => {
                assert_eq!(code, Some(ApiErrorCode::InvalidImage));
            }
            other => panic!("expected StreamError, got {other:?}"),
        }
    }

    fn api_status_err(code: u16) -> SamplingError {
        SamplingError::Api {
            status: StatusCode::from_u16(code).unwrap(),
            message: status_user_message(StatusCode::from_u16(code).unwrap()),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        }
    }

    #[test]
    fn transient_5xx_is_retryable_but_origin_tls_is_not() {
        // Cloudflare edge pages (520-524, 530), upstream overload (529), and non-CF 5xx like 501/507; the rule is any 5xx, not a code list
        for code in [501u16, 507, 520, 521, 522, 523, 524, 529, 530] {
            assert!(
                api_status_err(code).is_retryable(),
                "{code} must be retried"
            );
        }
        // Origin TLS: a broken certificate never clears on its own.
        for code in [525u16, 526] {
            assert!(
                !api_status_err(code).is_retryable(),
                "origin-TLS {code} must not be retried"
            );
        }
    }

    // ========================================================================
    // Strict-schema unsupported-message-property errors (Cerebras)
    // ========================================================================

    /// The exact error Cerebras returned for a replayed assistant message in
    /// this repo's own session log. It must classify as an
    /// unsupported-message-property error, name both offending properties, and
    /// produce a property-strip retry — otherwise it is Fatal. The session is
    /// bricked, since the properties live in stored history.
    #[test]
    fn cerebras_unsupported_message_property_400_is_detected() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "API error (status 400 Bad Request): wrong_api_format: \
                 messages.6.assistant.model_id: property 'messages.6.assistant.model_id' \
                 is unsupported\nmessages.6.assistant.reasoning_content: property \
                 'messages.6.assistant.reasoning_content' is unsupported"
                .into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(
            err.is_unsupported_message_property_error(),
            "the documented Cerebras 400 must classify"
        );
        assert!(
            err.names_unsupported_model_id(),
            "must name model_id specifically"
        );
        assert!(
            err.names_unsupported_reasoning_content(),
            "must name reasoning_content from the second line"
        );
    }

    /// Both properties named on separate lines must both be read: the
    /// provider packs multiple failures into one newline-separated string. A
    /// first-line-only parse would miss `reasoning_content` and leave the
    /// retry failing on the property it did not strip.
    #[test]
    fn unsupported_property_names_reads_every_line() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "wrong_api_format: messages.1.assistant.reasoning_content: property \
                 'messages.1.assistant.reasoning_content' is unsupported"
                .into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.names_unsupported_reasoning_content());
        assert!(
            !err.names_unsupported_model_id(),
            "model_id was not named and must not be claimed"
        );
        assert!(
            !err.names_unsupported_reasoning(),
            "`reasoning` is a different property from `reasoning_content`"
        );
    }

    #[test]
    fn unsupported_property_names_tells_reasoning_from_reasoning_content() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "wrong_api_format: messages.1.assistant.reasoning: property \
                 'messages.1.assistant.reasoning' is unsupported"
                .into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.names_unsupported_reasoning());
        assert!(!err.names_unsupported_reasoning_content());
    }

    /// Narrowness: the classifier requires the provider's own code AND the "is
    /// unsupported" phrase.
    #[test]
    fn unrelated_400_mentioning_a_property_is_not_matched() {
        for message in [
            // Right phrase, wrong error class.
            "messages.0.content: property is unsupported",
            // Right class, no unsupported-property phrase.
            "wrong_api_format: messages.0.content: missing required field",
            // Neither.
            "context_length_exceeded: Current length is 200052 while limit is 131072",
        ] {
            let err = SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message: message.into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            };
            assert!(
                !err.is_unsupported_message_property_error(),
                "must not classify: {message}"
            );
            assert!(err.unsupported_property_names().is_none());
        }
    }

    /// A non-400 must never classify, whatever it says: this recovery is for a
    /// schema-validation rejection specifically.
    #[test]
    fn unsupported_property_requires_a_400() {
        let err = SamplingError::Api {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "wrong_api_format: messages.0.assistant.model_id: property \
                 'messages.0.assistant.model_id' is unsupported"
                .into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(!err.is_unsupported_message_property_error());
    }

    /// The property name is matched as a whole dot-segment: a similarly
    /// prefixed name must not be mistaken for `model_id`.
    #[test]
    fn property_name_match_is_segment_exact() {
        let err = SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: "wrong_api_format: messages.0.assistant.model_identifier: property \
                 'messages.0.assistant.model_identifier' is unsupported"
                .into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        };
        assert!(err.is_unsupported_message_property_error());
        assert!(
            !err.names_unsupported_model_id(),
            "model_identifier is a different property from model_id"
        );
    }
}
