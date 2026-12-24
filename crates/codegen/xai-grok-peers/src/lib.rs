//! Messages between grok-build sessions on one machine.

#![deny(clippy::indexing_slicing)]

mod board;
mod fsio;
mod membership;
mod read_state;
mod roster;
mod store;

pub use board::{Post, Reply};
pub use membership::{BoardNotice, Membership, Poll};
pub use read_state::{ReadState, Unread};
pub use roster::{Peer, ResolveError, STALE_AFTER, handle_for};
pub use store::{Author, BoardStamp, DirectMessage, RETENTION, Store};
