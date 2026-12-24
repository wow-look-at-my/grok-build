//! Builds the text that a `search_replace` call returns to the model.

use super::resolve::{Failure, LINE_HINT_TOLERANCE, MatchKind};

/// A result lists at most this many line numbers or ranges.
const MAX_LISTED: usize = 8;
/// An edit that resends this many unchanged lines gets a note.
const UNCHANGED_LINES_NOTE: usize = 4;
/// The unchanged lines must also hold this many characters.
const UNCHANGED_CHARS_NOTE: usize = 240;
/// An edit that sends this many lines of old text whole gets a note.
const LONG_OLD_TEXT_LINES: usize = 12;

/// The names the model knows the edit parameters by. A `None` is a parameter the toolset hides.
#[derive(Debug, Clone, Default)]
pub(crate) struct EditParamNames {
    pub old_string: String,
    pub replace_all: String,
    pub old_string_end: Option<String>,
    pub start_line: Option<String>,
    pub end_line: Option<String>,
    pub more_edits: Option<String>,
}

/// One replaced span of an applied edit. Lines are 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AppliedSpan {
    /// The first line of the text, in the file before the call.
    pub old_line: usize,
    pub old_lines: usize,
    /// The first line of the new text, in the file after the call.
    pub new_line: usize,
    pub new_lines: usize,
    pub block: bool,
}

/// The number of lines `text` holds. A line break at the end starts no line.
pub(crate) fn line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
}

fn line_range(first: usize, count: usize) -> String {
    if count <= 1 {
        first.to_string()
    } else {
        format!("{first}-{}", first + count - 1)
    }
}

fn listed(items: &[String]) -> String {
    let shown = items.get(..MAX_LISTED).unwrap_or(items).join(", ");
    match items.len().saturating_sub(MAX_LISTED) {
        0 => shown,
        more => format!("{shown} (and {more} more)"),
    }
}

/// The lines in file order, each time.
fn listed_lines(lines: &[usize]) -> String {
    let mut lines = lines.to_vec();
    lines.dedup();
    listed(&lines.iter().map(usize::to_string).collect::<Vec<_>>())
}

fn on_several_lines(lines: &[usize]) -> bool {
    lines.first() != lines.last()
}

/// Says where the file changed. `Updated` lines are in the file after the call.
/// `was` and `Deleted` lines are in the file before it.
pub(crate) fn applied_summary(spans: &[AppliedSpan]) -> String {
    let (mut updated, mut deleted) = (Vec::new(), Vec::new());
    let mut updated_lines = 0;
    for span in spans {
        if span.new_lines == 0 && span.old_lines >= 2 {
            deleted.push(line_range(span.old_line, span.old_lines));
            continue;
        }
        updated_lines += span.new_lines.max(1);
        let now = line_range(span.new_line, span.new_lines);
        updated.push(if span.block {
            format!("{now} (was {})", line_range(span.old_line, span.old_lines))
        } else {
            now
        });
    }
    let mut parts = Vec::new();
    if !updated.is_empty() {
        let noun = if updated_lines == 1 { "line" } else { "lines" };
        parts.push(format!("Updated {noun} {}.", listed(&updated)));
    }
    if !deleted.is_empty() {
        parts.push(format!("Deleted lines {}.", listed(&deleted)));
    }
    parts.join(" ")
}

/// Text that an applied edit sent without need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waste {
    /// `unchanged` of the `total` old lines are also in the new text.
    UnchangedLines { unchanged: usize, total: usize },
    /// The text held `lines` lines and the edit named no block end.
    LongOldText { lines: usize },
}

/// What one applied edit sent without need. `old` is the text the edit replaced.
pub(crate) fn waste_of(old: &str, new: &str, block: bool) -> Option<Waste> {
    let total = line_count(old);
    if !block {
        let (mut unchanged, mut unchanged_chars) = (0, 0);
        for change in similar::TextDiff::from_lines(old, new).iter_all_changes() {
            if change.tag() == similar::ChangeTag::Equal {
                unchanged += 1;
                unchanged_chars += change.value().len();
            }
        }
        if unchanged >= UNCHANGED_LINES_NOTE
            && unchanged_chars >= UNCHANGED_CHARS_NOTE
            && unchanged_chars * 2 >= old.len()
        {
            return Some(Waste::UnchangedLines { unchanged, total });
        }
        if total >= LONG_OLD_TEXT_LINES {
            return Some(Waste::LongOldText { lines: total });
        }
    }
    None
}

fn waste_size(waste: &Waste) -> usize {
    match waste {
        Waste::UnchangedLines { unchanged, .. } => *unchanged,
        Waste::LongOldText { lines } => *lines,
    }
}

/// One sentence on the largest waste of a call. `None` when the toolset hides the parameter that avoids it.
pub(crate) fn waste_note(wastes: &[Waste], names: &EditParamNames) -> Option<String> {
    let worst = wastes.iter().max_by_key(|waste| waste_size(waste))?;
    let old_string = &names.old_string;
    match worst {
        Waste::UnchangedLines { unchanged, total } => {
            let more_edits = names.more_edits.as_deref()?;
            Some(format!(
                "{unchanged} of the {total} lines in {old_string} did not change. Send only the lines that change: one small edit for each place, with the others in {more_edits}."
            ))
        }
        Waste::LongOldText { lines } => {
            let old_string_end = names.old_string_end.as_deref()?;
            Some(format!(
                "{old_string} held {lines} lines. For a block that long, send only its first line in {old_string} and its last line in {old_string_end}."
            ))
        }
    }
}

/// The model-facing text for a failure that is not `NotFound`. `NotFound` has its own hints.
pub(crate) fn failure_text(failure: &Failure, names: &EditParamNames) -> String {
    let old_string = &names.old_string;
    let replace_all = &names.replace_all;
    let name = |param: &Option<String>, canonical: &str| {
        param.clone().unwrap_or_else(|| canonical.to_owned())
    };
    let old_string_end = name(&names.old_string_end, "old_string_end");
    let start_line = name(&names.start_line, "start_line");
    let end_line = name(&names.end_line, "end_line");
    match failure {
        Failure::EmptyOldString => format!(
            "{old_string} is empty. An empty {old_string} only creates a new file, and it must be the only edit of the call."
        ),
        Failure::NoChange => "Old string and new string are the same".to_owned(),
        Failure::BlockWithReplaceAll => {
            format!("{replace_all} cannot be used together with {old_string_end}.")
        }
        Failure::EndBeforeStart => format!("{end_line} is before {start_line}."),
        Failure::NotFound => "The string to replace was not found in the file.".to_owned(),
        Failure::Ambiguous { lines, kind } => {
            let via = match kind {
                MatchKind::UnicodeNormalized => " (via Unicode normalization)",
                MatchKind::Exact | MatchKind::TrailingWhitespace => "",
            };
            // A line hint cannot choose between occurrences on one line.
            match names.start_line.as_deref() {
                Some(start_line) if on_several_lines(lines) => format!(
                    "The string to replace was found multiple times in the file{via}, at lines {}. Use {replace_all} to replace all occurrences, set {start_line} to the line of the one you want, or include more context to only edit one occurrence.",
                    listed_lines(lines)
                ),
                _ => format!(
                    "The string to replace was found multiple times in the file{via}. Use {replace_all} to replace all occurrences, or include more context to only edit one occurrence."
                ),
            }
        }
        Failure::NormalizedAmbiguous => format!(
            "The string to replace was found via Unicode normalization but the match is ambiguous (partial or overlapping). Use a more specific {old_string} that avoids lines with Unicode typography charact