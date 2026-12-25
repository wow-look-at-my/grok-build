//! The shape of a function body, with its names taken out.

use serde::{Deserialize, Serialize};
use tree_sitter::Node;

/// A body with fewer tokens than this is too small to call a duplicate.
pub const MIN_PRINT_TOKENS: u32 = 30;

/// How many of the smallest window hashes a print keeps.
pub const SKETCH_SIZE: usize = 24;

/// Tokens in one window.
const WINDOW: usize = 5;

/// The shape of one function body. Bodies that differ only in names and literals share `hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyPrint {
    /// A hash of the whole token run.
    pub hash: u64,
    pub tokens: u32,
    /// The [`SKETCH_SIZE`] smallest window hashes, ascending. Sketches estimate the overlap of bodies.
    pub sketch: Vec<u32>,
}

impl BodyPrint {
    /// The share of windows bodies have in common, in percent. It is an estimate from both sketches.
    #[must_use]
    pub fn similarity(&self, other: &BodyPrint) -> u32 {
        let (a, b) = (&self.sketch, &other.sketch);
        if a.is_empty() || b.is_empty() {
            return 0;
        }
        // The smallest values of the union of both sketches, and how many of them both hold.
        let take = a.len().min(b.len()).min(SKETCH_SIZE);
        let (mut i, mut j, mut seen, mut shared) = (0usize, 0usize, 0usize, 0u32);
        while seen < take {
            match (a.get(i), b.get(j)) {
                (Some(x), Some(y)) if x == y => {
                    shared += 1;
                    i += 1;
                    j += 1;
                }
                (Some(x), Some(y)) if x < y => i += 1,
                (Some(_), Some(_)) => j += 1,
                _ => break,
            }
            seen += 1;
        }
        let seen = u32::try_from(seen).unwrap_or(u32::MAX).max(1);
        shared.saturating_mul(100) / seen
    }
}

/// The print of the body `body`. `None` when the body is too small.
pub(super) fn body_print(body: Node<'_>, src: &[u8]) -> Option<BodyPrint> {
    let mut tokens: Vec<u64> = Vec::new();
    let mut names: Vec<&[u8]> = Vec::new();
    let mut cursor = body.walk();
    // A pre-order walk that stops at every leaf.
    loop {
        let node = cursor.node();
        let kind = node.kind();
        let skip = kind.contains("comment");
        if !skip && node.child_count() == 0 {
            tokens.push(token_hash(node, kind, src, &mut names));
        }
        let leaf_like = skip || is_literal(kind);
        if !leaf_like && cursor.goto_first_child() {
            continue;
        }
        if leaf_like && node.child_count() > 0 {
            tokens.push(hash_bytes(kind_class(kind).as_bytes()));
        }
        loop {
            if cursor.node() == body {
                return finish(&tokens);
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return finish(&tokens);
            }
        }
    }
}

fn finish(tokens: &[u64]) -> Option<BodyPrint> {
    let count = u32::try_from(tokens.len()).unwrap_or(u32::MAX);
    if count < MIN_PRINT_TOKENS {
        return None;
    }
    let mut whole = Fnv::new();
    for t in tokens {
        whole.write(&t.to_le_bytes());
    }
    let mut windows: Vec<u32> = tokens
        .windows(WINDOW)
        .map(|w| {
            let mut h = Fnv::new();
            for t in w {
                h.write(&t.to_le_bytes());
            }
            fold(h.finish())
        })
        .collect();
    windows.sort_unstable();
    windows.dedup();
    windows.truncate(SKETCH_SIZE);
    Some(BodyPrint {
        hash: whole.finish(),
        tokens: count,
        sketch: windows,
    })
}

/// The hash of one leaf. A name hashes to the position of its first use, so a renamed copy matches.
fn token_hash<'s>(node: Node<'_>, kind: &str, src: &'s [u8], names: &mut Vec<&'s [u8]>) -> u64 {
    let text = src.get(node.byte_range()).unwrap_or(&[]);
    if is_literal(kind) {
        return hash_bytes(kind_class(kind).as_bytes());
    }
    if is_number(kind) {
        let digits: Vec<u8> = text
            .iter()
            .filter(|b| **b != b'_' && **b != b'\'')
            .map(u8::to_ascii_lowercase)
            .collect();
        return hash_bytes(&digits);
    }
    if node.is_named() && is_name(kind) {
        let slot = names.iter().position(|n| *n == text).unwrap_or_else(|| {
            names.push(text);
            names.len() - 1
        });
        let mut h = Fnv::new();
        h.write(b"name");
        h.write(&slot.to_le_bytes());
        return h.finish();
    }
    // A keyword, an operator, a bracket: the text itself.
    hash_bytes(if text.is_empty() {
        kind.as_bytes()
    } else {
        text
    })
}

fn is_name(kind: &str) -> bool {
    kind.ends_with("identifier")
        || matches!(
            kind,
            "word" | "variable_name" | "constant" | "simple_identifier"
        )
}

fn is_literal(kind: &str) -> bool {
    kind.contains("string")
        || kind.contains("char_literal")
        || kind == "character"
        || kind.contains("template")
            && !kind.contains("template_type")
            && !kind.contains("template_function")
            && !kind.contains("template_argument")
            && !kind.contains("template_parameter")
            && !kind.contains("template_declaration")
}

fn is_number(kind: &str) -> bool {
    kind.contains("number")
        || kind.contains("integer")
        || kind.contains("float")
        || kind == "int_literal"
}

fn kind_class(kind: &str) -> &'static str {
    if kind.contains("char") { "char" } else { "str" }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = Fnv::new();
    h.write(bytes);
    h.finish()
}

/// The high half of `hash` mixed into the low half.
fn fold(hash: u64) -> u32 {
    let mixed = hash ^ (hash >> 32);
    u32::try_from(mixed & u64::from(u32::MAX)).unwrap_or(u32::MAX)
}

/// FNV-1a. The stored prints need a hash that every build computes the same way.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
