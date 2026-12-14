//! The notice a client gets when the actor of one of its sessions ends on a panic.

/// Params are `{ "sessionId": ..., "message": ... }`. The client answers with `session/load`.
pub const SESSION_CRASHED_METHOD: &str = "example.invalid/session/crashed";

pub const SESSION_CRASHED_MESSAGE: &str =
    "This session's agent crashed. Other sessions are not affected.";
