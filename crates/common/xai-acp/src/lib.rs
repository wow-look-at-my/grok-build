//! The name this workspace uses for the ACP crate.

pub use agent_client_protocol::*;

// The crate root and its `v1` schema module both export `Error` and `ErrorCode`, so glob re-exports leave both names ambiguous.
pub use agent_client_protocol::{Error, ErrorCode};

pub use agent_client_protocol::v1::schema::*;
