//! Query results as text for a model: dense, with a byte budget, and every cut said out loud.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::outline::{Outline, Symbol};
use crate::query::{DupsOutput, FilesOutput, FindOutput, Found, RefsOutput, SearchResult};
use crate::search::Outcome;

/// A body longer than this many lines is shown in part.
const MAX_BODY_LINES: u32 = 160;

/// How many lines of a long body are shown.
const BODY_HEAD_LINES: u32 = 80;

/// Declarations listed with one line each, after the ones shown whole.
const MAX_LISTED: usize = 30;

/// Where paths are shown from, and how much text one answer may hold.
pub struct View {
    /// A path under this directory is shown relative to it.
    pub base: PathBuf,
    pub max_bytes: usize,
}

impl View {
    #[must_use]
    pub fn new(base: impl Into<PathBuf>, max_bytes: usize) -> Self {
        View {
            base: base.into(),
            max_bytes,
        }
    }

    /// `path` as the model sees it.
    #[must_use]
    pub fn show(&self, path: &Path) -> String {
        path.strip_prefix(&self.base)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

/// Text that stops growing at a byte limit and remembers that it did.
struct Out {
    text: String,
    max: usize,
    full: bool,
}

impl Out {
    fn new(max: usize) -> Self {
        Out {
            text: String::new(),
            max,
            full: false,
        }
    }

    /// Add one line. Returns false, and adds nothing, when the line does not fit.
    fn line(&mut self, line: &str) -> bool {
        if self.full || self.text.len() + line.len() + 1 > self.max {
            self.full = true;
            return false;
        }
        self.text.push_str(line);
        self.text.push('\n');
        true
    }

    /// Add a line past the limit. For the says what was cut.
    fn note(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
    }

    fn room(&self) -> usize {
        self.max.saturating_sub(self.text.len())
    }
}

/// The lines `first..=last` of `text`, in the `read_file` form: `LINE→text` on the first line,
/// on every tenth line and on each line of `marks`. This also covers the text alone on the
/// others.
fn numbered(out: &mut Out, text: &[u8], first: u32, last: u32, marks: &[u32]) -> u32 {
    let mut shown = 0u32;
    let skip = usize::try_from(first.saturating_sub(1)).unwrap_or(usize::MAX);
    for (offset, raw) in text.split(|b| *b == b'\n').skip(skip).enumerate() {
        let number = first.saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
        if number > last {
            break;
        }
        let line = String::from_utf8_lossy(raw.strip_suffix(b"\r").unwrap_or(raw));
        let anchored = shown == 0 || number % 10 == 0 || marks.contains(&number);
        let rendered = if anchored {
            format!("{number}→{line}")
        } else {
            line.into_owned()
        };
        if !out.line(&rendered) {
            break;
        }
        shown += 1;
    }
    shown
}

fn span(symbol: &Symbol) -> String {
    if symbol.start_line == symbol.end_line {
        symbol.start_line.to_string()
    } else {
        format!("{}-{}", symbol.start_line, symbol.end_line)
    }
}

/// `kind qualified`, and the signature when it says more than that.
fn headline(symbol: &Symbol) -> String {
    let mut text = format!("{} {}", symbol.kind.label(), symbol.qualified);
    if !symbol.signature.is_empty() && symbol.signature != symbol.name {
        let _ = write!(text, "  —  {}", symbol.signature);
    }
    text
}

fn elapsed_ms(elapsed: std::time::Duration) -> u128 {
    elapsed.as_millis()
}

// ── find ────────────────────────────────────────────────────────────────────

/// The declarations found for each name: the best ones whole, the rest one line each.
#[must_use]
pub fn find(view: &View, outputs: &[FindOutput], max_bodies: usize, with_bodies: bool) -> String {
    let mut out = Out::new(view.max_bytes);
    for (position, output) in outputs.iter().enumerate() {
        if position > 0 {
            out.line("");
        }
        let exact: Vec<&Found> = output.found.iter().filter(|f| f.tier.is_exact()).collect();
        let loose: Vec<&Found> = output.found.iter().filter(|f| !f.tier.is_exact()).collect();
        if exact.is_empty() {
            out.line(&format!(
                "No declaration named `{}` ({} files hold the word{}).",
                output.name,
                output.candidates,
                if output.capped {
                    ", more than were read; narrow `path`"
                } else {
                    ""
                }
            ));
        } else {
            out.line(&format!(
                "`{}`: {} declaration{} ({} ms)",
                output.name,
                exact.len(),
                if exact.len() == 1 { "" } else { "s" },
                elapsed_ms(output.elapsed)
            ));
        }
        let mut whole = 0usize;
        let mut listed = 0usize;
        for found in &exact {
            let want_body = with_bodies && whole < max_bodies && out.room() > 400;
            if want_body && body(&mut out, view, found) {
                whole += 1;
            } else if listed < MAX_LISTED {
                out.line(&format!(
                    "{}:{}  {}",
                    view.show(&found.path),
                    span(&found.symbol),
                    headline(&found.symbol)
                ));
                listed += 1;
            }
        }
        let unlisted = exact.len().saturating_sub(whole + listed);
        if unlisted > 0 {
            out.note(&format!(
                "… and {unlisted} more declarations. Narrow `path` or name the container (`Type::{}`).",
                output.name
            ));
        }
        if !loose.is_empty() {
            out.line(if exact.is_empty() {
                "Names that resemble it:"
            } else {
                "Similar names:"
            });
            for found in loose {
                out.line(&format!(
                    "{}:{}  {} {}",
                    view.show(&found.path),
                    span(&found.symbol),
                    found.symbol.kind.label(),
                    found.symbol.qualified
                ));
            }
        }
        if out.full {
            out.note(&format!(
                "[output cut at {} bytes; ask for fewer names, a narrower `path`, or `bodies: false`]",
                view.max_bytes
            ));
            break;
        }
    }
    out.text
}

/// One declaration with its source. Returns false when the file cannot be read.
fn body(out: &mut Out, view: &View, found: &Found) -> bool {
    let Ok(text) = std::fs::read(&found.path) else {
        return false;
    };
    let symbol = &found.symbol;
    out.line(&format!(
        "── {}:{}  {} {}",
        view.show(&found.path),
        span(symbol),
        symbol.kind.label(),
        symbol.qualified
    ));
    let first = symbol.doc_line.min(symbol.start_line);
    let lines = symbol.end_line.saturating_sub(first).saturating_add(1);
    let last = if lines > MAX_BODY_LINES {
        first.saturating_add(BODY_HEAD_LINES).saturating_sub(1)
    } else {
        symbol.end_line
    };
    let shown = numbered(out, &text, first, last, &[]);
    let next = first.saturating_add(shown);
    if next <= symbol.end_line {
        out.note(&format!(
            "… {} more lines of this {}. Read on with read_file(\"{}\", offset={next}, limit={}).",
            symbol.end_line.saturating_sub(next).saturating_add(1),
            symbol.kind.label(),
            view.show(&found.path),
            symbol.end_line.saturating_sub(next).saturating_add(1)
        ));
    }
    true
}

// ── outline ─────────────────────────────────────────────────────────────────

/// The symbols of each file. `detail` adds fields and enum variants.
#[must_use]
pub fn outlines(
    view: &View,
    files: &[(PathBuf, Result<std::sync::Arc<Outline>, String>)],
    detail: bool,
    max_depth: Option<u8>,
) -> String {
    let mut out = Out::new(view.max_bytes);
    let mut shown_files = 0usize;
    for (path, outline) in files {
        if out.full {
            break;
        }
        if shown_files > 0 {
            out.line("");
        }
        let outline = match outline {
            Ok(outline) => outline,
            Err(error) => {
                out.line(&format!("{}: {error}", view.show(path)));
                shown_files += 1;
                continue;
            }
        };
        let symbols: Vec<&Symbol> = outline
            .symbols
            .iter()
            .filter(|s| detail || !s.kind.is_minor())
            .filter(|s| max_depth.is_none_or(|max| s.depth <= max))
            .collect();
        let hidden = outline.symbols.len() - symbols.len();
        let mut header = format!(
            "{} — {} lines, {}, {} symbols",
            view.show(path),
            outline.lines,
            outline.lang.name(),
            symbols.len()
        );
        if hidden > 0 {
            let _ = write!(header, " (+{hidden} not shown)");
        }
        if outline.has_errors {
            header.push_str(", parsed with errors");
        }
        if !out.line(&header) {
            break;
        }
        for symbol in symbols {
            let label = if symbol.signature.is_empty() {
                format!("{} {}", symbol.kind.label(), symbol.name)
            } else {
                symbol.signature.clone()
            };
            let line = format!(
                "{}{}  {}",
                "  ".repeat(usize::from(symbol.depth) + 1),
                span(symbol),
                label
            );
            if !out.line(&line) {
                break;
            }
        }
        shown_files += 1;
    }
    if out.full || shown_files < files.len() {
        out.note(&format!(
            "[output cut at {} bytes: {shown_files} of {} files shown. Ask for fewer paths or a smaller `depth`]",
            view.max_bytes,
            files.len()
        ));
    }
    out.text
}

// ── refs ────────────────────────────────────────────────────────────────────

#[must_use]
pub fn refs(view: &View, output: &RefsOutput) -> String {
    let mut out = Out::new(view.max_bytes);
    if output.uses == 0 {
        let mut line = format!("No use of `{}` in code.", output.word);
        if output.non_code > 0 {
            let _ = write!(line, " {} in comments or strings.", output.non_code);
        }
        out.line(&line);
        return out.text;
    }
    let mut summary = format!(
        "`{}`: {} lines in {} files, {} of them declarations ({} ms)",
        output.word,
        output.uses,
        output.files.len(),
        output.definitions,
        elapsed_ms(output.elapsed)
    );
    if output.non_code > 0 {
        let _ = write!(summary, "; {} more in comments or strings", output.non_code);
    }
    out.line(&summary);
    let mut shown_files = 0usize;
    'files: for file in &output.files {
        if !out.line(&view.show(&file.path)) {
            break;
        }
        for group in &file.groups {
            let holder = match &group.symbol {
                Some(symbol) => format!(
                    "  {} {} [{}]",
                    symbol.kind.label(),
                    symbol.qualified,
                    span(symbol)
                ),
                None => "  (top level)".to_owned(),
            };
            if !out.line(&holder) {
                break 'files;
            }
            for line in &group.lines {
                let mark = if line.is_definition {
                    "  ← declared here"
                } else {
                    ""
                };
                if !out.line(&format!("    {}→{}{mark}", line.line_no, line.text)) {
                    break 'files;
                }
            }
        }
        shown_files += 1;
    }
    if out.full {
        out.note(&format!(
            "[output cut at {} bytes: {shown_files} of {} files shown. Narrow `path`]",
            view.max_bytes,
            output.files.len()
        ));
    } else if output.outcome != Outcome::Complete {
        out.note("[the search stopped at its line limit; more uses exist. Narrow `path` or raise `limit`]");
    }
    out.text
}

// ── search ──────────────────────────────────────────────────────────────────

/// Hits grouped by file and by the declaration that holds them.
#[must_use]
pub fn search(view: &View, result: &SearchResult, pattern: &str) -> String {
    let mut out = Out::new(view.max_bytes);
    let output = &result.output;
    let match_lines: usize = output
        .files
        .iter()
        .map(|f| f.lines.iter().filter(|l| l.is_match).count())
        .sum();
    if output.files.is_empty() {
        out.line(&format!(
            "No match for `{pattern}` in {} files ({} ms).",
            result.files_in_scope,
            elapsed_ms(output.elapsed)
        ));
        return out.text;
    }
    out.line(&format!(
        "`{pattern}`: {match_lines} lines in {} files ({} of {} files read, {} ms)",
        output.files.len(),
        output.searched,
        result.files_in_scope,
        elapsed_ms(output.elapsed)
    ));
    let mut shown_files = 0usize;
    'files: for (position, file) in output.files.iter().enumerate() {
        if !out.line(&view.show(&file.path)) {
            break;
        }
        let outline = result.outlines.get(position).and_then(Option::as_ref);
        let mut holder: Option<Option<usize>> = None;
        for line in &file.lines {
            let line_no = u32::try_from(line.line_no).unwrap_or(u32::MAX);
            let now = outline.and_then(|o| o.enclosing_index(line_no));
            if outline.is_some() && holder != Some(now) {
                let label = match now.and_then(|i| outline.and_then(|o| o.symbols.get(i))) {
                    Some(symbol) => format!(
                        "  {} {} [{}]",
                        symbol.kind.label(),
                        symbol.qualified,
                        span(symbol)
                    ),
                    None => "  (top level)".to_owned(),
                };
                if !out.line(&label) {
                    break 'files;
                }
                holder = Some(now);
            }
            let text = String::from_utf8_lossy(&line.text);
            let text = text.trim_end();
            let separator = if line.is_match { '→' } else { '·' };
            let cut = if line.is_cut { " …" } else { "" };
            if !out.line(&format!("    {}{separator}{text}{cut}", line.line_no)) {
                break 'files;
            }
        }
        if file.binary_after_match {
            out.line("    (binary data follows; the rest of this file was not read)");
        }
        shown_files += 1;
    }
    if out.full {
        out.note(&format!(
            "[output cut at {} bytes: {shown_files} of {} files shown. Narrow `path`, add `glob`, or use `output: \"files\"`]",
            view.max_bytes,
            output.files.len()
        ));
    } else {
        match output.outcome {
            Outcome::Complete => {}
            Outcome::Truncated => out.note(
                "[stopped at the result limit; more matches exist. Narrow `path`, add `glob`, or raise `limit`]",
            ),
            Outcome::TimedOut => out.note("[stopped at the time limit; the results are partial]"),
        }
    }
    for error in output.errors.iter().take(5) {
        out.note(&format!("[not read: {error}]"));
    }
    out.text
}

/// One line for each file that matched: its path, and its count in the count mode.
#[must_use]
pub fn search_files_only(
    view: &View,
    result: &SearchResult,
    pattern: &str,
    counts: bool,
) -> String {
    let mut out = Out::new(view.max_bytes);
    let output = &result.output;
    if output.files.is_empty() {
        out.line(&format!(
            "No match for `{pattern}` in {} files ({} ms).",
            result.files_in_scope,
            elapsed_ms(output.elapsed)
        ));
        return out.text;
    }
    let total: u64 = output.files.iter().map(|f| f.matches).sum();
    out.line(&if counts {
        format!(
            "`{pattern}`: {total} matching lines in {} files ({} ms)",
            output.files.len(),
            elapsed_ms(output.elapsed)
        )
    } else {
        format!(
            "`{pattern}`: {} files ({} ms)",
            output.files.len(),
            elapsed_ms(output.elapsed)
        )
    });
    let mut shown = 0usize;
    for file in &output.files {
        let line = if counts {
            format!("{}:{}", view.show(&file.path), file.matches)
        } else {
            view.show(&file.path)
        };
        if !out.line(&line) {
            break;
        }
        shown += 1;
    }
    if out.full {
        out.note(&format!(
            "[output cut at {} bytes: {shown} of {} files shown. Narrow `path` or add `glob`]",
            view.max_bytes,
            output.files.len()
        ));
    } else if output.outcome == Outcome::Truncated {
        out.note("[stopped at the result limit; more files match. Narrow `path` or raise `limit`]");
    }
    out.text
}

// ── files ───────────────────────────────────────────────────────────────────

#[must_use]
pub fn files(view: &View, output: &FilesOutput, pattern: &str) -> String {
    let mut out = Out::new(view.max_bytes);
    if output.paths.is_empty() {
        out.line(&format!(
            "No file fits `{pattern}` among {} files.",
            output.scanned
        ));
        return out.text;
    }
    out.line(&format!(
        "{} of {} files fit `{pattern}` ({} ms)",
        output.total,
        output.scanned,
        elapsed_ms(output.elapsed)
    ));
    let mut shown = 0usize;
    for path in &output.paths {
        if !out.line(&view.show(path)) {
            break;
        }
        shown += 1;
    }
    if shown < output.total {
        out.note(&format!(
            "[{shown} of {} shown. Narrow the pattern or raise `limit`]",
            output.total
        ));
    }
    out.text
}

// ── duplicates ──────────────────────────────────────────────────────────────

#[must_use]
pub fn dups(view: &View, output: &DupsOutput, max_groups: usize) -> String {
    let mut out = Out::new(view.max_bytes);
    if let Some(first) = output.left_out.first() {
        out.line(&format!(
            "{} other checkouts below the scope were not compared, such as {}. Give one as `scope` to compare it.",
            output.left_out.len(),
            view.show(first)
        ));
    }
    if output.groups.is_empty() {
        out.line(&format!(
            "No repeated function among {} functions in {} files ({} ms).",
            output.functions,
            output.files,
            elapsed_ms(output.elapsed)
        ));
        return out.text;
    }
    out.line(&format!(
        "{} groups of repeated functions among {} functions in {} files ({} ms)",
        output.total,
        output.functions,
        output.files,
        elapsed_ms(output.elapsed)
    ));
    let mut shown = 0usize;
    for group in output.groups.iter().take(max_groups) {
        let kind = if group.similarity >= 100 {
            "same shape".to_owned()
        } else {
            format!("about {}% alike", group.similarity)
        };
        if !out.line(&format!("{kind}, {} tokens:", group.tokens)) {
            break;
        }
        for member in &group.members {
            out.line(&format!(
                "  {}:{}  {} {}",
                view.show(&member.path),
                span(&member.symbol),
                member.symbol.kind.label(),
                member.symbol.qualified
            ));
        }
        if group.more > 0 {
            out.line(&format!("  … and {} more", group.more));
        }
        shown += 1;
    }
    if shown < output.total {
        out.note(&format!(
            "[{shown} of {} groups shown. Narrow `path` or raise `limit`]",
            output.total
        ));
    }
    out.text
}

/// A short warning for a file that was written: its functions that repeat
/// code elsewhere.
#[must_use]
pub fn dup_warning(view: &View, groups: &[crate::query::DupGroup], max: usize) -> Option<String> {
    if groups.is_empty() {
        return None;
    }
    let mut text = String::from("Repeated code:\n");
    for group in groups.iter().take(max) {
        let (Some(own), Some(other)) = (group.members.first(), group.members.get(1)) else {
            continue;
        };
        let how = if group.similarity >= 100 {
            "has the same shape as".to_owned()
        } else {
            format!("is about {}% like", group.similarity)
        };
        let more = group.members.len().saturating_sub(2);
        let _ = writeln!(
            text,
            "  {} {} ({}:{}) {how} {} at {}:{}{}",
            own.symbol.kind.label(),
            own.symbol.qualified,
            view.show(&own.path),
            span(&own.symbol),
            other.symbol.qualified,
            view.show(&other.path),
            span(&other.symbol),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        );
    }
    if groups.len() > max {
        let _ = writeln!(text, "  … and {} more", groups.len() - max);
    }
    Some(text)
}
