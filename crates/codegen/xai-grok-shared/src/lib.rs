#![allow(clippy::cast_possible_truncation)]
// lib.rs holds the lib code.
#![allow(clippy::cast_sign_loss)] // Hits predate the gate
#![allow(clippy::expect_used)] // Hits predate the gate
//! Shared utilities used by both `xai-grok-shell` and its downstream clients (e.g. `xai-grok-pager-render`).
//! This crate sits upstream of the tools and shell; keep client utilities independent of their runtimes.

#![deny(clippy::indexing_slicing)]

pub mod clipboard;
#[cfg(target_os = "linux")]
mod clipboard_watch;
pub mod placeholder_images;
pub mod session;
pub mod stderr;
pub mod ui_config;

#[cfg(test)]
mod placeholder_image_format_tests;
