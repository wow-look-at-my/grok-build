//! The `memory_search` and `memory_get` tools over the v2 store, and the check of the
//! paths that a note names.

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use xai_grok_tools::types::memory_backend::{MemoryBackend, MemorySearchResult};

use crate::v2::V2MemoryScope;
use crate::v2_recall::{V2Recall, V2RecallConfig, V2RecallQuery};

/// A search that the model asks for returns up to this many notes.
const ON_DEMAND_MAX_HITS: usize = 8;
/// A search result needs this share of the best result's score.
const ON_DEMAND_MIN_SHARE: f64 = 0.5;
/// A note names at most this many paths that are checked.
const MAX_CHECKED_PATHS: usize = 16;
const MAX_GET_BYTES: u64 = crate::MAX_MANUAL_OBSERVATION_BYTES as u64;

type BackendError = Box<dyn std::error::Error + Send + Sync>;

/// The relative paths that `text` names in backticks and that are not under
/// `project_root` now. A names a file that moved or went is out of date in
/// that part.
pub fn missing_paths(text: &str, project_root: &Path) -> Vec<String> {
    if !project_root.is_dir() {
        return Vec::new();
    }
    let mut missing = BTreeSet::new();
    for (index, span) in text.split('`').enumerate() {
        // Every second piece of a text split at backticks is inside a pair of them.
        if index % 2 == 0 || missing.len() >= MAX_CHECKED_PATHS {
            continue;
        }
        let candidate = span.trim().trim_end_matches(['.', ',', ';', ')']);
        // `src/lib.rs:42` names a line of the file.
        let candidate = match candidate.rsplit_once(':') {
            Some((path, line)) if line.chars().all(|c| c.is_ascii_digit()) => path,
            _ => candidate,
        };
        let is_path = candidate.contains('/')
            && !candidate.starts_with('-')
            && !candidate.contains("://")
            && !candidate
                .chars()
                .any(|c| c.is_whitespace() || "*?{}<>$~|\\\"'=".contains(c))
            && Path::new(candidate)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && names_a_file(candidate);
        let path = project_root.join(candidate);
        // A file whose directory is not here belongs to another checkout.
        let directory_is_here = path.parent().is_some_and(Path::is_dir);
        if is_path && directory_is_here && !path.exists() {
            missing.insert(candidate.to_owned());
        }
    }
    missing.into_iter().collect()
}

/// True when the last part of `candidate` ends in a file extension. A branch
/// name, a config key and a package name have none. A version such as `2.8`
/// is not one.
fn names_a_file(candidate: &str) -> bool {
    Path::new(candidate)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.len() <= 8
                && extension.chars().all(|c| c.is_ascii_alphanumeric())
                && extension.chars().any(|c| c.is_ascii_alphabetic())
        })
}

/// One line for the reader of a note, or `None` when every path the note names is there.
pub fn missing_paths_note(text: &str, project_root: &Path) -> Option<String> {
    let missing = missing_paths(text, project_root);
    if missing.is_empty() {
        return None;
    }
    let listed: Vec<String> = missing.iter().map(|path| format!("`{path}`")).collect();
    Some(format!(
        "Not found in this workspace: {}. Check that part of the note before you rely on it.",
        listed.join(", ")
    ))
}

/// Memory search for the model, over the topics and pending notes of both scopes.
pub struct V2RecallBackend {
    recall: V2Recall,
    scope_dirs: [PathBuf; 2],
    project_root: Option<PathBuf>,
    session_id: Option<String>,
    corpus_chunks: AtomicUsize,
}

impl V2RecallBackend {
    pub fn new(
        global_dir: impl Into<PathBuf>,
        workspace_dir: impl Into<PathBuf>,
        project_root: Option<PathBuf>,
    ) -> Self {
        let global_dir = global_dir.into();
        let workspace_dir = workspace_dir.into();
        let config = V2RecallConfig {
            max_hits: ON_DEMAND_MAX_HITS,
            min_matched_terms: 1,
            min_term_weight: 0.0,
            on_demand: true,
            ..V2RecallConfig::default()
        };
        Self {
            recall: V2Recall::new(global_dir.clone(), workspace_dir.clone(), config),
            scope_dirs: [global_dir, workspace_dir],
            project_root,
            session_id: None,
            corpus_chunks: AtomicUsize::new(0),
        }
    }

    /// Name the session that searches. Its own pending notes repeat its conversation, so a
    /// search leaves them out.
    pub fn for_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }
}

#[async_trait::async_trait]
impl MemoryBackend for V2RecallBackend {
    async fn search(
        &self,
        query: &str,
        max_results: usize,
        min_score: f64,
    ) -> Result<Vec<MemorySearchResult>, BackendError> {
        let query = V2RecallQuery {
            session_id: self.session_id.as_deref(),
            ..V2RecallQuery::from(query)
        };
        let outcome = self.recall.recall(query, None, &HashSet::new()).await?;
        self.corpus_chunks
            .store(outcome.corpus_chunks, Ordering::Relaxed);
        // A hit far under the best one only shares a word with the query.
        let floor = outcome
            .hits
            .first()
            .map_or(0.0, |best| best.score * ON_DEMAND_MIN_SHARE);
        Ok(outcome
            .hits
            .into_iter()
            .filter(|hit| hit.score >= min_score && hit.score >= floor)
            .take(max_results)
            .map(|hit| {
                let mut snippet = hit.snippet;
                let note = self
                    .project_root
                    .as_deref()
                    .and_then(|root| missing_paths_note(&snippet, root));
                if let Some(note) = note {
                    snippet.push_str("\n\n");
                    snippet.push_str(&note);
                }
                MemorySearchResult {
                    chunk_id: hit.key,
                    path: hit.path.to_string_lossy().into_owned(),
                    start_line: hit.start_line,
                    end_line: hit.end_line,
                    score: hit.score,
                    snippet,
                    source: match hit.scope {
                        V2MemoryScope::Global => "global",
                        V2MemoryScope::Workspace => "workspace",
                    }
                    .to_owned(),
                    created_at: None,
                }
            })
            .collect())
    }

    fn get(
        &self,
        path: &str,
        from: Option<usize>,
        lines: Option<usize>,
    ) -> Result<String, BackendError> {
        let path = Path::new(path);
        let relative = self.scope_dirs.iter().find_map(|scope| {
            path.strip_prefix(scope)
                .ok()
                .map(|relative| (scope, relative))
        });
        let Some((scope, relative)) = relative else {
            return Err("the path is not a memory file of this session".into());
        };
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        // Only a file that is the text of a row is memory.
        let ledgers = crate::v2::state_ledgers_for_read(scope)?;
        let is_memory = (relative_text.starts_with("topics/")
            || relative_text.starts_with("observations/_inbox/"))
            && relative_text.ends_with(".md")
            && !ledgers.excluded.contains(&relative_text)
            && ledgers.is_memory_file(&relative_text, path);
        if !is_memory {
            return Err("the path is not a memory file of this session".into());
        }
        if std::fs::metadata(path)?.len() > MAX_GET_BYTES {
            return Err("the memory file is too large to return".into());
        }
        let text = std::fs::read_to_string(path)?;
        let from = from.unwrap_or(0);
        let lines = lines.unwrap_or(usize::MAX);
        Ok(text
            .lines()
            .skip(from)
            .take(lines)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn total_chunks(&self) -> Result<usize, BackendError> {
        Ok(self.corpus_chunks.load(Ordering::Relaxed))
    }

    fn default_search_max_results(&self) -> usize {
        ON_DEMAND_MAX_HITS
    }
}

#[cfg(test)]
#[path = "v2_recall_backend_tests.rs"]
mod tests;
