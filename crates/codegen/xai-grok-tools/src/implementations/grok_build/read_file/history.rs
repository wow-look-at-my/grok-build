//! The file lines a model can still see, so a repeat read gets a notice in place of the same text.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

/// Lines returned by `read_file` that are still whole in the conversation, by
/// path and line number.
#[derive(Debug, Default)]
pub struct ReadHistory {
    shown: HashMap<PathBuf, HashMap<usize, u64>>,
}

/// The lines one read returns: `count` lines of `text` from the 1-based line `start`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadWindow<'a> {
    pub text: &'a str,
    pub start: usize,
    pub count: usize,
}

impl ReadWindow<'_> {
    fn hashed_lines(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        self.text
            .split('\n')
            .enumerate()
            .skip(self.start.saturating_sub(1))
            .take(self.count)
            .map(|(index, line)| {
                let mut hasher = DefaultHasher::new();
                line.hash(&mut hasher);
                (index + 1, hasher.finish())
            })
    }
}

impl ReadHistory {
    /// `Some` when every line of the window was already shown with the same text. Otherwise records the window.
    pub(crate) fn repeat_notice(
        &mut self,
        path: &Path,
        name: &str,
        window: ReadWindow<'_>,
    ) -> Option<String> {
        let lines: Vec<(usize, u64)> = window.hashed_lines().collect();
        let (first, last) = (lines.first()?.0, lines.last()?.0);
        let seen = self.shown.entry(path.to_path_buf()).or_default();
        if lines
            .iter()
            .all(|(line, hash)| seen.get(line) == Some(hash))
        {
            return Some(format!(
                "You already read lines {first}-{last} of {name}; they have not changed."
            ));
        }
        seen.extend(lines);
        None
    }
}
