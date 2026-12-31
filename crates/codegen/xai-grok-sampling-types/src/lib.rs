#![allow(clippy::cast_precision_loss)] // Hits predate the gate
// lib.rs holds the lib code.
#![allow(clippy::expect_used)] // Hits predate the gate
#![allow(clippy::string_slice)] // Hits predate the gate

//! Pure data types for the xAI sampling / chat-completion API layer.
//!
//! API-agnostic conversation, chat-completion request/response, streaming, and error types used across the xAI agent stack.
//! It contains no I/O: no HTTP clients, no file system access.
//! Downstream crates like `xai-chat-state` can depend on it without pulling in the full `xai-grok-shell`.

#![deny(clippy::indexing_slicing)]
#![allow(clippy::unwrap_used)]

pub mod backend_mismatch;
pub mod conversation;
pub mod doom_loop;
pub mod error;
pub mod gemini_thinking;
pub mod messages;
pub mod model_endpoint;
pub mod ollama;
pub mod output_rate;
pub mod provider_error;
pub mod reasoning_details;
pub mod request_priority;
pub mod serde_helpers;
pub mod tool_overrides;
pub mod types;

pub use self::conversation::*;
pub use self::doom_loop::{
    DEFAULT_EXACT_REPETITION_MIN_TOKENS, DOOM_LOOP_CHECK_EVENT_TYPE, DOOM_LOOP_CHECK_HEADER,
    DoomLoopPeek, DoomLoopRecoveryPolicy, DoomLoopSignal, DoomLoopSignalKind,
    EXACT_REPETITION_CHECK_HEADER, is_check_event, peek_doom_loop,
};
pub use self::error::{
    ApiErrorCode, BodyEncoding, EmptyReason, EmptyResponseContext, INVALID_IMAGE_ERROR_CODE,
    RequestTransport, ResponseModelMetadata, Result, SamplingError, SentCredential, ServerTiming,
    error_chain, is_context_length_error, is_retryable_api_status, is_size_overflow_error_code,
    parse_error_code, parse_server_timing, status_user_message, status_user_message_from,
    user_facing_api_error_message,
};
pub use self::output_rate::{
    OutputRateFloorPolicy, OutputRateGate, OutputRateHealth, OutputRateMeter, RateTick,
    ToolCallFragment, classify_rate,
};
pub use self::request_priority::{
    PriorityFields, RequestLane, RequestPriority, SentPriority, served_tier,
};
pub use self::tool_overrides::{
    ClearableField, MAX_WEB_SEARCH_DOMAINS, SearchDateBound, SearchDateBoundError, ToolOverrides,
    ToolOverridesUpdate, WebSearchOptions, WebSearchOptionsError, XSearchOptions,
};
pub use self::types::*;

pub use async_openai::types::responses as rs;
