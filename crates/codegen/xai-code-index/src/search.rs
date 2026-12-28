//! Content search over a list of files, on every core.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use grep_matcher::LineTerminator;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkFinish,
    SinkMatch,
};
use rayon::prelude::*;

/// Files searched between checks of the limits.
const BATCH: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    /// Matching lines with their context.
    Lines,
    /// Only which files match.
    Files,
    /// How many lines match in each file.
    Count,
}

#[derive(Debug, Clone)]
pub struct SearchSpec {
    pub pattern: String,
    /// The pattern is plain text, not a regular expression.
    pub fixed: bool,
    /// A match must start and end at a word boundary.
    pub word: bool,
    pub case_insensitive: bool,
    /// A match may span lines, and `.` matches a newline.
    pub multiline: bool,
    pub before: usize,
    pub after: usize,
    pub mode: SearchMode,
    /// A walked file larger than this is skipped.
    pub max_file_bytes: Option<u64>,
    /// Stop once this many match lines are found (files, in the other modes).
    pub max_results: usize,
    /// A longer line is cut to this many bytes.
    pub max_line_bytes: usize,
    pub deadline: Option<Instant>,
}

impl SearchSpec {
    /// A case-sensitive line search for the regular expression `pattern`.
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        SearchSpec {
            pattern: pattern.into(),
            fixed: false,
            word: false,
            case_insensitive: false,
            multiline: false,
            before: 0,
            after: 0,
            mode: SearchMode::Lines,
            max_file_bytes: None,
            max_results: usize::MAX,
            max_line_bytes: 4000,
            deadline: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitLine {
    /// 1-based.
    pub line_no: u64,
    /// False for a context line.
    pub is_match: bool,
    /// The line without its newline. A `\r` stays.
    pub text: Vec<u8>,
    /// The line was longer than `text`.
    pub is_cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHits {
    pub path: PathBuf,
    /// Empty in the files and count modes.
    pub lines: Vec<HitLine>,
    /// How many lines matched.
    pub matches: u64,
    /// The file holds a NUL byte after a match. ripgrep prints a warning for such a file.
    pub binary_after_match: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    /// A limit stopped the search. More results can exist.
    Truncated,
    TimedOut,
}

#[derive(Debug)]
pub struct SearchOutput {
    /// Files with hits, in the order of the file list.
    pub files: Vec<FileHits>,
    pub outcome: Outcome,
    /// One line for each file that could not be read.
    pub errors: Vec<String>,
    /// How many files were opened.
    pub searched: usize,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchError {
    /// The pattern does not compile. The text is the regex error.
    Pattern(String),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SearchError::Pattern(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SearchError {}

/// The matcher ripgrep builds for the same flags.
pub fn build_matcher(spec: &SearchSpec) -> Result<RegexMatcher, SearchError> {
    let mut builder = RegexMatcherBuilder::new();
    builder
        .multi_line(true)
        .unicode(true)
        .octal(false)
        .fixed_strings(spec.fixed)
        .word(spec.word)
        .case_insensitive(spec.case_insensitive);
    if spec.multiline {
        builder.dot_matches_new_line(true);
    } else {
        builder.line_terminator(Some(b'\n'));
    }
    builder
        .build(&spec.pattern)
        .map_err(|e| SearchError::Pattern(e.to_string()))
}

fn build_searcher(spec: &SearchSpec) -> Searcher {
    let mut builder = SearcherBuilder::new();
    builder
        .line_terminator(LineTerminator::byte(b'\n'))
        .line_number(true)
        .multi_line(spec.multiline)
        .binary_detection(BinaryDetection::quit(b'\x00'));
    if spec.mode == SearchMode::Lines {
        builder
            .before_context(spec.before)
            .after_context(spec.after);
    }
    builder.build()
}

/// Search `files` for `spec`. `walked` is false when the caller named the files itself:
/// the size limit applies to walked files only, as it does in ripgrep.
pub fn search_files(
    files: &[PathBuf],
    walked: bool,
    spec: &SearchSpec,
) -> Result<SearchOutput, SearchError> {
    let started = Instant::now();
    let matcher = build_matcher(spec)?;
    let max_bytes = if walked { spec.max_file_bytes } else { None };
    let mut output = SearchOutput {
        files: Vec::new(),
        outcome: Outcome::Complete,
        errors: Vec::new(),
        searched: 0,
        elapsed: Duration::ZERO,
    };
    let mut results = 0usize;
    let mut cut_a_file = false;
    let mut batches = files.chunks(BATCH).peekable();
    while let Some(batch) = batches.next() {
        if spec.deadline.is_some_and(|d| Instant::now() >= d) {
            output.outcome = Outcome::TimedOut;
            break;
        }
        let found: Vec<Result<Option<(FileHits, bool)>, String>> = batch
            .par_iter()
            .map_init(
                || build_searcher(spec),
                |searcher, path| search_one(searcher, &matcher, path, spec, max_bytes),
            )
            .collect();
        output.searched += batch.len();
        for item in found {
            match item {
                Ok(Some((hits, is_cut))) => {
                    cut_a_file |= is_cut;
                    results += match spec.mode {
                        SearchMode::Lines => hits.lines.iter().filter(|l| l.is_match).count(),
                        SearchMode::Files | SearchMode::Count => 1,
                    };
                    output.files.push(hits);
                }
                Ok(None) => {}
                Err(error) => output.errors.push(error),
            }
        }
        if results >= spec.max_results && batches.peek().is_some() {
            output.outcome = Outcome::Truncated;
            break;
        }
    }
    if cut_a_file && output.outcome == Outcome::Complete {
        output.outcome = Outcome::Truncated;
    }
    output.elapsed = started.elapsed();
    Ok(output)
}

/// The hits of one file. The flag says that `max_results` cut them short.
fn search_one(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    path: &Path,
    spec: &SearchSpec,
    max_bytes: Option<u64>,
) -> Result<Option<(FileHits, bool)>, String> {
    if let Some(max) = max_bytes {
        match std::fs::metadata(path) {
            Ok(meta) if meta.len() > max => return Ok(None),
            Ok(_) => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    let mut sink = Collect {
        spec,
        lines: Vec::new(),
        matches: 0,
        binary: false,
        is_cut: false,
    };
    searcher
        .search_path(matcher, path, &mut sink)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if sink.matches == 0 {
        return Ok(None);
    }
    let hits = FileHits {
        path: path.to_path_buf(),
        lines: sink.lines,
        matches: sink.matches,
        binary_after_match: sink.binary,
    };
    Ok(Some((hits, sink.is_cut)))
}

struct Collect<'a> {
    spec: &'a SearchSpec,
    lines: Vec<HitLine>,
    matches: u64,
    binary: bool,
    is_cut: bool,
}

impl Collect<'_> {
    fn push(&mut self, line_no: u64, is_match: bool, raw: &[u8]) {
        let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
        let cap = self.spec.max_line_bytes;
        let is_cut = raw.len() > cap;
        let text = raw.get(..cap).unwrap_or(raw).to_vec();
        self.lines.push(HitLine {
            line_no,
            is_match,
            text,
            is_cut,
        });
    }
}

impl Sink for Collect<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        match self.spec.mode {
            SearchMode::Files => {
                self.matches = 1;
                // One match answers the question for this file.
                Ok(false)
            }
            SearchMode::Count => {
                self.matches += 1;
                Ok(true)
            }
            SearchMode::Lines => {
                let first = mat.line_number().unwrap_or(0);
                for (offset, line) in (0u64..).zip(mat.lines()) {
                    // No answer shows more lines than this, and a common pattern matches every line of a file.
                    if usize::try_from(self.matches).unwrap_or(usize::MAX) >= self.spec.max_results
                    {
                        self.is_cut = true;
                        return Ok(false);
                    }
                    self.matches += 1;
                    self.push(first + offset, true, line);
                }
                Ok(true)
            }
        }
    }

    fn context(&mut self, _: &Searcher, context: &SinkContext<'_>) -> Result<bool, Self::Error> {
        if self.spec.mode == SearchMode::Lines
            && matches!(
                context.kind(),
                SinkContextKind::Before | SinkContextKind::After
            )
        {
            self.push(context.line_number().unwrap_or(0), false, context.bytes());
        }
        Ok(true)
    }

    fn finish(&mut self, _: &Searcher, finish: &SinkFinish) -> Result<(), Self::Error> {
        self.binary = finish.binary_byte_offset().is_some() && self.matches > 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
