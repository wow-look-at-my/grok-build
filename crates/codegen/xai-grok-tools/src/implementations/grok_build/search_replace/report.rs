//! Builds the text that a `search_replace` call returns to the model.

use super::resolve::{EditSpec, Failure, LINE_HINT_TOLERANCE, MatchKind};

/// A result lists at most this many line numbers or ranges.
const MAX_LISTED: usize = 8;
/// An edit that resends this many unchanged lines gets a note.
const UNCHANGED_LINES_NOTE: usize = 4;
/// The unchanged lines must also hold this many characters.
const UNCHANGED_CHARS_NOTE: usize = 240;
/// An edit that sends this many lines of old text whole is told about the block form.
const LONG_OLD_TEXT_LINES: usize = 8;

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

/// Points an edit whose long old text was not found at the block form, which needs only its ends to match.
/// `None` for a short text, for a block edit, and when the toolset hides the block form.
pub(crate) fn missed_long_text_hint(spec: &EditSpec<'_>, names: &EditParamNames) -> Option<String> {
    let old_string_end = names.old_string_end.as_deref()?;
    let old_string = &names.old_string;
    let lines = line_count(spec.old_string);
    let is_block = spec.old_string_end.is_some_and(|end| !end.is_empty());
    (!is_block && lines >= LONG_OLD_TEXT_LINES).then(|| {
        format!(
            "\n\n{old_string} held {lines} lines, and every one must match. Send only the first line in {old_string} and the last line in {old_string_end} instead."
        )
    })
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
            "The string to replace was found via Unicode normalization but the match is ambiguous (partial or overlapping). Use a more specific {old_string} that avoids lines with Unicode typography characters."
        ),
        Failure::NotNearHint { hint, lines } if on_several_lines(lines) => format!(
            "{old_string} starts at lines {}. Not exactly one of them is within {LINE_HINT_TOLERANCE} lines of {start_line} {hint}. Set {start_line} to the line of the one you want, or include more context.",
            listed_lines(lines)
        ),
        Failure::NotNearHint { .. } => format!(
            "{old_string} is on one line more than once. Include more context to only edit one occurrence, or use {replace_all} to replace all occurrences."
        ),
        Failure::EndNotFound { start_line } => format!(
            "{old_string_end} was not found after the block start at line {start_line}. It must be the whole last line of the block, with its exact indentation."
        ),
        Failure::EndNotNearHint { expected, lines } => format!(
            "{old_string_end} ends at lines {}. Not exactly one of them is within {LINE_HINT_TOLERANCE} lines of the expected line {expected}. Correct {end_line}, or put the line before the last line into {old_string_end} too.",
            listed_lines(lines)
        ),
        Failure::Overlaps { edit } => {
            format!("It overlaps edit {edit} of this call. Send it again alone.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> EditParamNames {
        EditParamNames {
            old_string: "old_string".to_owned(),
            replace_all: "replace_all".to_owned(),
            old_string_end: Some("old_string_end".to_owned()),
            start_line: Some("start_line".to_owned()),
            end_line: Some("end_line".to_owned()),
            more_edits: Some("more_edits".to_owned()),
        }
    }

    fn span(old: (usize, usize), new: (usize, usize), block: bool) -> AppliedSpan {
        AppliedSpan {
            old_line: old.0,
            old_lines: old.1,
            new_line: new.0,
            new_lines: new.1,
            block,
        }
    }

    #[test]
    fn line_count_ignores_one_line_break_at_the_end() {
        assert_eq!(
            ["", "a", "a\n", "a\nb", "a\nb\n", "\n"].map(line_count),
            [0, 1, 1, 2, 2, 1]
        );
    }

    #[test]
    fn the_summary_names_the_lines_of_each_span() {
        assert_eq!(
            applied_summary(&[span((12, 1), (12, 1), false)]),
            "Updated line 12."
        );
        assert_eq!(
            applied_summary(&[span((120, 16), (120, 9), true)]),
            "Updated lines 120-128 (was 120-135)."
        );
        assert_eq!(
            applied_summary(&[
                span((12, 1), (12, 1), false),
                span((40, 2), (40, 5), false),
                span((200, 11), (203, 0), true),
            ]),
            "Updated lines 12, 40-44. Deleted lines 200-210."
        );
        assert_eq!(
            applied_summary(&[span((7, 1), (7, 0), false)]),
            "Updated line 7."
        );
    }

    #[test]
    fn the_summary_caps_a_long_list() {
        let spans: Vec<AppliedSpan> = (1..=11)
            .map(|line| span((line, 1), (line, 1), false))
            .collect();
        assert_eq!(
            applied_summary(&spans),
            "Updated lines 1, 2, 3, 4, 5, 6, 7, 8 (and 3 more)."
        );
    }

    fn numbered(lines: std::ops::Range<usize>) -> String {
        lines
            .map(|line| format!("    let value_{line} = compute_something({line});\n"))
            .collect()
    }

    #[test]
    fn mostly_unchanged_text_is_waste() {
        let old = numbered(0..10);
        let new = old.replace("value_4", "renamed");
        assert_eq!(
            waste_of(&old, &new, false),
            Some(Waste::UnchangedLines {
                unchanged: 9,
                total: 10
            })
        );
    }

    #[test]
    fn a_long_old_text_without_a_block_end_is_waste() {
        let old = numbered(0..14);
        assert_eq!(
            waste_of(&old, "", false),
            Some(Waste::LongOldText { lines: 14 })
        );
    }

    #[test]
    fn a_small_edit_and_a_block_edit_are_no_waste() {
        let old = numbered(0..3);
        assert_eq!(waste_of(&old, &old.replace("value_1", "x"), false), None);
        assert_eq!(waste_of(&numbered(0..40), "", true), None);
    }

    #[test]
    fn the_note_names_the_parameter_that_avoids_the_waste() {
        let note = waste_note(
            &[
                Waste::LongOldText { lines: 14 },
                Waste::UnchangedLines {
                    unchanged: 30,
                    total: 32,
                },
            ],
            &names(),
        )
        .unwrap();
        assert!(note.starts_with("30 of the 32 lines"), "{note}");
        assert!(note.contains("more_edits"), "{note}");
        let block = waste_note(&[Waste::LongOldText { lines: 14 }], &names()).unwrap();
        assert!(block.contains("old_string_end"), "{block}");
    }

    #[test]
    fn no_note_names_a_hidden_parameter() {
        let hidden = EditParamNames {
            old_string_end: None,
            more_edits: None,
            ..names()
        };
        assert_eq!(
            waste_note(&[Waste::LongOldText { lines: 14 }], &hidden),
            None
        );
        assert_eq!(
            waste_note(
                &[Waste::UnchangedLines {
                    unchanged: 30,
                    total: 32
                }],
                &hidden
            ),
            None
        );
    }

    #[test]
    fn an_ambiguous_match_lists_its_lines_only_when_a_line_hint_exists() {
        let failure = Failure::Ambiguous {
            lines: vec![3, 90],
            kind: MatchKind::Exact,
        };
        let with_hint = failure_text(&failure, &names());
        assert!(with_hint.contains("at lines 3, 90"), "{with_hint}");
        assert!(with_hint.contains("start_line"), "{with_hint}");
        let hidden = EditParamNames {
            start_line: None,
            ..names()
        };
        assert_eq!(
            failure_text(&failure, &hidden),
            "The string to replace was found multiple times in the file. Use replace_all to replace all occurrences, or include more context to only edit one occurrence."
        );
    }
}
