//! Answers a grep content search in process, with no `rg` child.

use std::path::PathBuf;

use xai_code_index::catalog::WalkSpec;
use xai_code_index::index::Index;
use xai_code_index::search::{Outcome, SearchMode, SearchSpec, search_files};

use crate::computer::content_search::{
    CaseSensitivity, ContentSearch, ContentSearchFailed, ContentSearchJob, ContentSearchMode,
    ContentSearchOutcome, ContentSearchRequest, FileHits, HitKind, HitLine, MAX_HIT_LINE_BYTES,
    MultilineMode, RootKind,
};

fn failed(label: &'static str) -> ContentSearchFailed {
    ContentSearchFailed { label }
}

/// Offer to answer `request`. Declines, with no I/O, a root that is neither a file nor a directory.
pub(crate) fn offer(request: &ContentSearchRequest) -> Option<ContentSearchJob> {
    if request.root_kind == RootKind::Unknown {
        return None;
    }
    let request = request.clone();
    Some(Box::pin(async move {
        tokio::task::spawn_blocking(move || serve(&request))
            .await
            .map_err(|_| failed("native_search_stopped"))?
    }))
}

fn serve(request: &ContentSearchRequest) -> Result<ContentSearch, ContentSearchFailed> {
    let is_file = request.root_kind == RootKind::File;
    let index_dir = if is_file {
        request.root.parent().unwrap_or(&request.root)
    } else {
        request.root.as_path()
    };
    let index = Index::open(index_dir);

    let files: Vec<PathBuf> = if is_file {
        // `rg` reads a file it is given by name in another binary mode, and prints a notice the hits cannot carry.
        let text = std::fs::read(&request.root).map_err(|_| failed("native_root_unreadable"))?;
        if text.contains(&0) {
            return Err(failed("native_binary_root_file"));
        }
        vec![request.root.clone()]
    } else {
        let spec = WalkSpec {
            root: request.root.clone(),
            globs: request.globs.clone(),
            glob_base: request.process_cwd.clone(),
            file_type: request.file_type.clone(),
            max_file_bytes: Some(request.max_file_bytes),
        };
        let (list, _) = index
            .catalog
            .list(&spec)
            .map_err(|_| failed("native_walk_refused"))?;
        // `rg` prints an error for a directory it cannot read, and exits with a failure.
        if !list.errors.is_empty() {
            return Err(failed("native_walk_error"));
        }
        list.files.clone()
    };

    let mut spec = SearchSpec::new(request.pattern.clone());
    spec.case_insensitive = request.case == CaseSensitivity::Insensitive;
    spec.multiline = request.multiline == MultilineMode::DotAll;
    spec.before = usize::try_from(request.context_before).unwrap_or(usize::MAX);
    spec.after = usize::try_from(request.context_after).unwrap_or(usize::MAX);
    spec.mode = match request.mode {
        ContentSearchMode::Content => SearchMode::Lines,
        ContentSearchMode::FilesWithMatches => SearchMode::Files,
        ContentSearchMode::Count => SearchMode::Count,
    };
    spec.max_file_bytes = Some(request.max_file_bytes);
    spec.max_results = usize::try_from(request.result_budget).unwrap_or(usize::MAX);
    spec.max_line_bytes = MAX_HIT_LINE_BYTES;
    spec.deadline = Some(request.deadline.into_std());

    // A pattern `rg` rejects gets `rg`'s own error text.
    let output = search_files(&files, !is_file, &spec).map_err(|_| failed("native_pattern"))?;
    // `rg` prints one error for each file it cannot read.
    if !output.errors.is_empty() {
        return Err(failed("native_read_error"));
    }
    // `rg` prints a warning after the matches of a file that turns out to be binary.
    if output.files.iter().any(|file| file.binary_after_match) {
        return Err(failed("native_binary_after_match"));
    }

    let files = output
        .files
        .into_iter()
        .map(|file| {
            let lines = match request.mode {
                // The count mode counts the match lines, and no text is shown.
                ContentSearchMode::Count => (0..file.matches)
                    .map(|_| HitLine {
                        line_no: 0,
                        kind: HitKind::Match,
                        text: Vec::new(),
                        is_cut: false,
                    })
                    .collect(),
                ContentSearchMode::FilesWithMatches => Vec::new(),
                ContentSearchMode::Content => file
                    .lines
                    .into_iter()
                    .map(|line| HitLine {
                        line_no: line.line_no,
                        kind: if line.is_match {
                            HitKind::Match
                        } else {
                            HitKind::Context
                        },
                        text: line.text,
                        is_cut: line.is_cut,
                    })
                    .collect(),
            };
            FileHits {
                path: file.path,
                lines,
            }
        })
        .collect();
    // The warm-up reads every file. The excludes keep it away from files the call may not read.
    let excludes: Vec<String> = request
        .globs
        .iter()
        .filter(|glob| glob.starts_with('!'))
        .cloned()
        .collect();
    index.warm_in_background(&excludes, &request.process_cwd);
    Ok(ContentSearch {
        files,
        outcome: match output.outcome {
            Outcome::Complete => ContentSearchOutcome::Complete,
            Outcome::Truncated => ContentSearchOutcome::Truncated,
            Outcome::TimedOut => ContentSearchOutcome::TimedOut,
        },
    })
}

#[cfg(test)]
#[path = "native_search_tests.rs"]
mod tests;
