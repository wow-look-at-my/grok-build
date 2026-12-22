#![allow(clippy::cast_lossless)] // Hits predate the gate
// lib.rs holds the lib code.
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_possible_wrap)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_sign_loss)] // Hits predate the gate
//! Actor-based sampling layer for xAI grok.
//!
//! This crate holds the HTTP streaming and retry logic extracted from `xai-grok-shell`'s session actor.
//! It is built on the same actor pattern as `xai-hunk-tracker`.
//!
//! ## Layered API
//!
//! - **Layer 1**: [`client::SamplingClient`] returns raw chunk streams.
//! - **Layer 2**: [`stream`] transforms raw streams into [`SamplingEvent`]s.
//! - **Layer 3**: [`SamplerHandle`] manages concurrent requests with retry, cancellation, and event-based coordination via the actor.

#![deny(clippy::indexing_slicing)]

pub mod actor;
pub mod attribution;
pub mod backend_detect;
pub mod client;
pub mod commands;
pub mod config;
pub mod doom_loop;
mod doom_loop_recovery;
mod effort_fallback;
pub mod env_source;
pub mod events;
pub mod handle;
pub mod metrics;
mod prewarm;
pub mod provider_route;
mod request_compression;
mod request_priority;
pub mod request_slots;
pub mod retry;
pub mod sampling_log;
mod shared_http;
mod span_timing;
pub mod stream;
mod stream_classify;
mod stream_cut;
mod token_estimate;
mod tool_schema_fallback;
pub mod types;
pub mod usage_sink;

// Public re-exports: the API consumers see
pub use actor::SamplerActor;
pub use actor::request_task::CompletionResult;
pub use attribution::{
    Auth401AttributionCallback, BEARER_SUFFIX_LEN, SamplingConsumer, SharedAttributionCallback,
};
pub use backend_detect::{
    detected_backend, effective_api_backend, is_backend_mismatch, resolve_api_backend,
};
pub use client::{ApiBackend, DEFAULT_COLLECT_IDLE_TIMEOUT, SamplingClient, user_agent_string_for};
pub use config::{
    AuthScheme, BearerResolver, HeaderInjector, OriginClientInfo, RequestCompression, RetryPolicy,
    SamplerConfig, SharedBearerResolver, SharedHeaderInjector,
};
pub use doom_loop::DoomLoopSignalCollector;
pub use events::{
    SamplingChannel, SamplingErrorInfo, SamplingErrorKind, SamplingEvent, StripReason,
};
pub use handle::{CollectedSamplingResult, DoomLoopRecoveryAttempt, SamplerHandle};
pub use metrics::{InferenceLatencyStats, compute_percentiles};
pub use prewarm::{PrewarmOutcome, PrewarmReport, prewarm_transport};
pub use request_priority::{request_priority, set_request_priority};
pub use request_slots::{
    DEFAULT_MAX_PARALLEL_REQUESTS, QueueAwareElapsed, set_max_parallel_requests,
    timeout_excluding_queue,
};
pub use retry::{
    DEFAULT_MAX_RETRIES, MAX_RETRY_BACKOFF, RATE_LIMIT_RETRY_DISABLED, RATE_LIMIT_RETRY_THRESHOLD,
    RetryDecision, STREAM_INTERRUPT_MAX_RETRIES, classify_error, format_sampling_error,
    jitter_backoff, resolve_max_retries, retry_after_or_backoff, retry_backoff_with_jitter,
    stream_interrupt_budget,
};
pub use sampling_log::AuthInfo;
pub use stream::{
    collect_response, stream_chat_completions, stream_messages, stream_ollama, stream_responses,
};
pub use stream_cut::CutToolCall;
pub use types::RequestId;
pub use usage_sink::{BilledCall, SharedUsageSink, UsageSink, no_session_sink};
pub use xai_grok_sampling_types::ConversationGroupId;
