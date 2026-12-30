#![allow(clippy::cast_possible_truncation)] // Hits predate the gate
#![allow(clippy::cast_sign_loss)] // Hits predate the gate
#![deny(clippy::indexing_slicing)]

mod common;
mod disputed_width;
mod resize;
mod scrollback;
mod segment;
mod terminal;

#[cfg(test)]
mod tests;

pub use self::{
    common::{TerminalLike, with_synchronized_output},
    resize::{resize_purge_rerender, resize_viewport_height},
    scrollback::emit_to_scrollback,
    segment::split_into_line_segments,
    terminal::{LinkSpan, Terminal, WidthShrink},
};
