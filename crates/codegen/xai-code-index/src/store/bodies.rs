//! A lookup table over the function bodies of every outline, so that one body finds its copies
//! without a comparison against each other body.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::outline::{BodyPrint, Outline, SKETCH_SIZE, Symbol};

/// The table answers for this similarity, in percent, and above.
pub const MIN_TABLE_SIMILARITY: u32 = 85;

/// Sketches this similar differ in few values, so a shared value is among the first few of each.
const KEYS: usize = SKETCH_SIZE * (100 - MIN_TABLE_SIMILARITY as usize) / 100 + 1;

/// A body that repeats another. It names a symbol of `outline`.
#[derive(Clone)]
pub struct Copy {
    pub similarity: u32,
    pub path: Arc<PathBuf>,
    pub outline: Arc<Outline>,
    pub symbol: usize,
}

struct Body {
    file: u32,
    symbol: u32,
    tokens: u32,
}

#[derive(Default)]
pub(super) struct BodyTable {
    files: Vec<(Arc<PathBuf>, Arc<Outline>)>,
    bodies: Vec<Body>,
    /// The first sketch values of each body, with the body. Sorted.
    keys: Vec<(u32, u32)>,
}

/// True when token counts are close enough for the bodies to be copies.
pub(crate) fn comparable(a: u32, b: u32) -> bool {
    let (small, large) = if a <= b { (a, b) } else { (b, a) };
    // The smaller body holds at least a couple of thirds of the larger one.
    u64::from(small) * 3 >= u64::from(large) * 2
}

/// How much `other` repeats `print`, when that is at least `min_similarity`.
pub(crate) fn copy_similarity(
    print: &BodyPrint,
    other: &Symbol,
    min_similarity: u32,
) -> Option<u32> {
    let other = other.print.as_ref()?;
    if other.hash == print.hash {
        return Some(100);
    }
    if !comparable(print.tokens, other.tokens) {
        return None;
    }
    Some(print.similarity(other)).filter(|s| *s >= min_similarity)
}

/// Add the bodies of one outline that repeat `print`.
pub(super) fn scan(
    path: &Arc<PathBuf>,
    outline: &Arc<Outline>,
    print: &BodyPrint,
    min_similarity: u32,
    out: &mut Vec<Copy>,
) {
    for (symbol, other) in outline.symbols.iter().enumerate() {
        if let Some(similarity) = copy_similarity(print, other, min_similarity) {
            out.push(Copy {
                similarity,
                path: Arc::clone(path),
                outline: Arc::clone(outline),
                symbol,
            });
        }
    }
}

impl BodyTable {
    pub(super) fn build(files: Vec<(PathBuf, Arc<Outline>)>) -> BodyTable {
        let mut table = BodyTable::default();
        for (path, outline) in files {
            let Ok(file) = u32::try_from(table.files.len()) else {
                break;
            };
            let mut any = false;
            for (symbol, found) in outline.symbols.iter().enumerate() {
                let Some(print) = found.print.as_ref() else {
                    continue;
                };
                let (Ok(symbol), Ok(body)) =
                    (u32::try_from(symbol), u32::try_from(table.bodies.len()))
                else {
                    continue;
                };
                any = true;
                table.bodies.push(Body {
                    file,
                    symbol,
                    tokens: print.tokens,
                });
                table
                    .keys
                    .extend(print.sketch.iter().take(KEYS).map(|key| (*key, body)));
            }
            if any {
                table.files.push((Arc::new(path), outline));
            }
        }
        table.bodies.shrink_to_fit();
        table.keys.sort_unstable();
        table.keys.shrink_to_fit();
        table
    }

    /// Add every body that repeats `print`, outside the files that `skip` names.
    pub(super) fn find(
        &self,
        print: &BodyPrint,
        min_similarity: u32,
        skip: &dyn Fn(&Path) -> bool,
        out: &mut Vec<Copy>,
    ) {
        let mut candidates: Vec<u32> = Vec::new();
        for key in print.sketch.iter().take(KEYS) {
            let from = self.keys.partition_point(|(k, _)| k < key);
            let same = self.keys.iter().skip(from).take_while(|(k, _)| k == key);
            candidates.extend(same.map(|(_, body)| *body));
        }
        candidates.sort_unstable();
        candidates.dedup();
        for id in candidates {
            let Some(body) = self.bodies.get(id as usize) else {
                continue;
            };
            if !comparable(print.tokens, body.tokens) {
                continue;
            }
            let Some((path, outline)) = self.files.get(body.file as usize) else {
                continue;
            };
            let symbol = body.symbol as usize;
            let Some(similarity) = outline
                .symbols
                .get(symbol)
                .and_then(|other| copy_similarity(print, other, min_similarity))
            else {
                continue;
            };
            if skip(path) {
                continue;
            }
            out.push(Copy {
                similarity,
                path: Arc::clone(path),
                outline: Arc::clone(outline),
                symbol,
            });
        }
    }
}
