//! Finds the bytes of the file that each edit of one `search_replace` call replaces.

use std::ops::Range;

use super::helpers::{NormalizedMatchResult, find_normalized_match_positions};

/// A line hint is good when it is this near to the real line.
pub(crate) const LINE_HINT_TOLERANCE: usize = 3;

/// One edit of a call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EditSpec<'a> {
    pub old_string: &'a str,
    pub new_string: &'a str,
    pub replace_all: bool,
    pub old_string_end: Option<&'a str>,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
}

impl EditSpec<'_> {
    /// The last line of the block, when the edit names a block by its ends.
    pub(crate) fn block_end(&self) -> Option<&str> {
        self.old_string_end.filter(|end| !end.is_empty())
    }
}

/// How `old_string` matched the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchKind {
    Exact,
    /// The file and `old_string` differ only by spaces at the end of a line.
    TrailingWhitespace,
    /// The file holds typography characters where `old_string` holds ASCII.
    UnicodeNormalized,
}

/// The looser matches an edit can use when no exact match exists.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fallbacks {
    pub line_end_spaces: bool,
    pub typography: bool,
}

impl Fallbacks {
    pub(crate) const LINE_END_SPACES: Self = Self {
        line_end_spaces: true,
        typography: false,
    };
}

/// The spans one edit replaces, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub spans: Vec<Range<usize>>,
    pub kind: MatchKind,
    /// The edit named a block by its ends.
    pub block: bool,
}

/// Why an edit has no span. Line numbers are 1-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    EmptyOldString,
    /// `old_string` and `new_string` are the same text.
    NoChange,
    BlockWithReplaceAll,
    EndBeforeStart,
    NotFound,
    /// `old_string` starts on each of `lines` and no hint chooses one.
    Ambiguous {
        lines: Vec<usize>,
        kind: MatchKind,
    },
    /// The typography match is partial or overlaps another.
    NormalizedAmbiguous,
    /// `old_string` starts on each of `lines`. Not exactly one of them is near `hint`.
    NotNearHint {
        hint: usize,
        lines: Vec<usize>,
    },
    /// No whole line after the block start at `start_line` equals `old_string_end`.
    EndNotFound {
        start_line: usize,
    },
    /// `old_string_end` ends on each of `lines`. Not exactly one of them is near `expected`.
    EndNotNearHint {
        expected: usize,
        lines: Vec<usize>,
    },
    /// The span overlaps the span of the edit with this 1-based position in the call.
    Overlaps {
        edit: usize,
    },
}

/// The byte offset where each line of a text starts.
pub(crate) struct LineIndex {
    starts: Vec<usize>,
    len: usize,
    ends_with_newline: bool,
}

impl LineIndex {
    pub(crate) fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        Self {
            starts,
            len: text.len(),
            ends_with_newline: text.ends_with('\n'),
        }
    }

    /// The 1-based line that holds byte `pos`.
    pub(crate) fn line_of(&self, pos: usize) -> usize {
        self.starts.partition_point(|&start| start <= pos)
    }

    /// The bytes of 0-based line `line0`, without its line break.
    fn bounds(&self, line0: usize) -> Option<Range<usize>> {
        let start = *self.starts.get(line0)?;
        let end = self.starts.get(line0 + 1).map_or(self.len, |next| next - 1);
        Some(start..end)
    }

    /// Counts the empty line after a last line break.
    fn slot_count(&self) -> usize {
        self.starts.len()
    }

    /// Does not count the empty line after a last line break.
    fn line_count(&self) -> usize {
        self.starts.len() - usize::from(self.ends_with_newline)
    }
}

fn trim_line_end(line: &str) -> &str {
    line.trim_end_matches([' ', '\t', '\r'])
}

/// The span of `wanted` when its first line sits on 0-based line `line0`.
/// Each line may differ from the file by the spaces at its end.
fn loose_match_at(
    text: &str,
    index: &LineIndex,
    wanted: &[&str],
    line0: usize,
) -> Option<Range<usize>> {
    let last = wanted.len().checked_sub(1)?;
    let (mut start, mut end) = (0, 0);
    for (offset, want) in wanted.iter().enumerate() {
        let bounds = index.bounds(line0 + offset)?;
        let have = text.get(bounds.clone())?;
        let (have_trim, want_trim) = (trim_line_end(have), trim_line_end(want));
        let (is_first, is_last) = (offset == 0, offset == last);
        if is_first {
            let from = if want.is_empty() && !is_last {
                have.len()
            } else {
                // A pattern of one line can only miss an exact match by its own end spaces.
                if is_last && (want_trim.len() == want.len() || want_trim.is_empty()) {
                    return None;
                }
                if !have_trim.ends_with(want_trim) {
                    return None;
                }
                have_trim.len() - want_trim.len()
            };
            start = bounds.start + from;
        } else if !is_last && have_trim != want_trim {
            return None;
        }
        if is_last {
            let to = if is_first || (!want.is_empty() && have_trim == want_trim) {
                have.len()
            } else if have.starts_with(want) {
                want.len()
            } else {
                return None;
            };
            end = bounds.start + to;
        }
    }
    Some(start..end)
}

fn loose_matches(text: &str, index: &LineIndex, pattern: &str) -> Vec<Range<usize>> {
    let wanted: Vec<&str> = pattern.split('\n').collect();
    let mut found: Vec<Range<usize>> = Vec::new();
    for line0 in 0..index.slot_count() {
        if line0 + wanted.len() > index.slot_count() {
            break;
        }
        let Some(span) = loose_match_at(text, index, &wanted, line0) else {
            continue;
        };
        if found.last().is_none_or(|prev| prev.end <= span.start) {
            found.push(span);
        }
    }
    found
}

/// Every place `pattern` matches: exactly, else by line-end spaces, else by typography.
fn occurrences(
    text: &str,
    index: &LineIndex,
    pattern: &str,
    fallbacks: Fallbacks,
) -> Result<(Vec<Range<usize>>, MatchKind), Failure> {
    let exact: Vec<Range<usize>> = text
        .match_indices(pattern)
        .map(|(at, hit)| at..at + hit.len())
        .collect();
    if !exact.is_empty() {
        return Ok((exact, MatchKind::Exact));
    }
    if fallbacks.line_end_spaces {
        let loose = loose_matches(text, index, pattern);
        if !loose.is_empty() {
            return Ok((loose, MatchKind::TrailingWhitespace));
        }
    }
    if !fallbacks.typography {
        return Err(Failure::NotFound);
    }
    match find_normalized_match_positions(text, pattern) {
        NormalizedMatchResult::Matches(matches) => Ok((
            matches
                .iter()
                .map(|hit| hit.original_start..hit.original_start + hit.original_len)
                .collect(),
            MatchKind::UnicodeNormalized,
        )),
        NormalizedMatchResult::Ambiguous => Err(Failure::NormalizedAmbiguous),
        NormalizedMatchResult::NoMatch => Err(Failure::NotFound),
    }
}

/// The position in `lines` of the line that `hint` names. That is the only line near `hint`.
/// When more lines are near, it is the only line equal to `hint`.
fn only_near(lines: &[usize], hint: usize) -> Option<usize> {
    let only = |distance: usize| {
        let mut within = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.abs_diff(hint) <= distance);
        let (first, _) = within.next()?;
        within.next().is_none().then_some(first)
    };
    only(LINE_HINT_TOLERANCE).or_else(|| only(0))
}

fn pick_start(
    index: &LineIndex,
    found: &[Range<usize>],
    hint: Option<usize>,
    kind: MatchKind,
) -> Result<Range<usize>, Failure> {
    if let [only] = found {
        return Ok(only.clone());
    }
    let lines: Vec<usize> = found.iter().map(|span| index.line_of(span.start)).collect();
    let Some(hint) = hint else {
        return Err(Failure::Ambiguous { lines, kind });
    };
    match only_near(&lines, hint).and_then(|at| found.get(at)) {
        Some(span) => Ok(span.clone()),
        None => Err(Failure::NotNearHint { hint, lines }),
    }
}

/// Each place from 0-based line `from_line0` on where `anchor` is one or more whole lines.
/// The indentation must be equal. The spaces at the end of a line can differ.
fn whole_line_matches(
    text: &str,
    index: &LineIndex,
    anchor: &str,
    from_line0: usize,
) -> Vec<Range<usize>> {
    let (body, with_newline) = match anchor.strip_suffix('\n') {
        Some(body) => (body, true),
        None => (anchor, false),
    };
    let wanted: Vec<&str> = body.split('\n').map(trim_line_end).collect();
    let mut found = Vec::new();
    for line0 in from_line0..index.line_count() {
        if line0 + wanted.len() > index.line_count() {
            break;
        }
        let line = |offset: usize| {
            let bounds = index.bounds(line0 + offset)?;
            Some((text.get(bounds.clone())?, bounds))
        };
        let all_equal = wanted.iter().enumerate().all(|(offset, want)| {
            line(offset).is_some_and(|(have, _)| trim_line_end(have) == *want)
        });
        if !all_equal {
            continue;
        }
        let (Some((_, first)), Some((_, last))) = (line(0), line(wanted.len() - 1)) else {
            continue;
        };
        let end = if with_newline && last.end < text.len() {
            last.end + 1
        } else {
            last.end
        };
        found.push(first.start..end);
    }
    found
}

fn resolve_block(
    text: &str,
    index: &LineIndex,
    spec: &EditSpec<'_>,
    end_anchor: &str,
    fallbacks: Fallbacks,
) -> Result<Resolved, Failure> {
    if spec.replace_all {
        return Err(Failure::BlockWithReplaceAll);
    }
    let (starts, kind) = occurrences(text, index, spec.old_string, fallbacks)?;
    let start = pick_start(index, &starts, spec.start_line, kind)?;
    let start_line = index.line_of(start.start);
    // The end anchor starts on the first line that begins at or after the end of the start match.
    let at_line_start = start.end == 0 || text.as_bytes().get(start.end - 1) == Some(&b'\n');
    let from_line0 = index.line_of(start.end) - usize::from(at_line_start);
    let ends = whole_line_matches(text, index, end_anchor, from_line0);
    let last_line = |span: &Range<usize>| index.line_of(span.end.saturating_sub(1).max(span.start));
    let end = match spec.end_line {
        None => ends.first(),
        Some(end_line) => {
            // Both hints give the length of the block, which stays true when the block moved.
            let expected = match spec.start_line {
                Some(hint) => (start_line + end_line)
                    .checked_sub(hint)
                    .filter(|_| end_line >= hint)
                    .ok_or(Failure::EndBeforeStart)?,
                None => end_line,
            };
            let lines: Vec<usize> = ends.iter().map(last_line).collect();
            if lines.is_empty() {
                None
            } else {
                match only_near(&lines, expected).and_then(|at| ends.get(at)) {
                    Some(span) => Some(span),
                    None => return Err(Failure::EndNotNearHint { expected, lines }),
                }
            }
        }
    };
    let Some(end) = end else {
        return Err(Failure::EndNotFound { start_line });
    };
    Ok(Resolved {
        spans: vec![start.start..end.end],
        kind,
        block: true,
    })
}

/// Finds what `spec` replaces in `text`, which holds no `\r\n`.
pub(crate) fn resolve_edit(
    text: &str,
    index: &LineIndex,
    spec: &EditSpec<'_>,
    fallbacks: Fallbacks,
) -> Result<Resolved, Failure> {
    if spec.old_string.is_empty() {
        return Err(Failure::EmptyOldString);
    }
    if let Some(end_anchor) = spec.block_end() {
        let resolved = resolve_block(text, index, spec, end_anchor, fallbacks)?;
        let unchanged = resolved
            .spans
            .first()
            .and_then(|span| text.get(span.clone()))
            .is_some_and(|old| old == spec.new_string);
        return if unchanged {
            Err(Failure::NoChange)
        } else {
            Ok(resolved)
        };
    }
    if spec.old_string == spec.new_string {
        return Err(Failure::NoChange);
    }
    let (found, kind) = occurrences(text, index, spec.old_string, fallbacks)?;
    let spans = if spec.replace_all {
        found
    } else {
        vec![pick_start(index, &found, spec.start_line, kind)?]
    };
    Ok(Resolved {
        spans,
        kind,
        block: false,
    })
}

/// Fails each edit that has a span in common with an edit before it in the call.
pub(crate) fn reject_overlaps(outcomes: &mut [Result<Resolved, Failure>]) {
    let mut taken: Vec<(Range<usize>, usize)> = Vec::new();
    for (position, outcome) in outcomes.iter_mut().enumerate() {
        let Ok(resolved) = outcome else {
            continue;
        };
        let clash = resolved.spans.iter().find_map(|span| {
            taken
                .iter()
                .find(|(other, _)| span.start < other.end && other.start < span.end)
                .map(|(_, edit)| *edit)
        });
        match clash {
            Some(edit) => *outcome = Err(Failure::Overlaps { edit }),
            None => taken.extend(
                resolved
                    .spans
                    .iter()
                    .map(|span| (span.clone(), position + 1)),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(old_string: &'a str, new_string: &'a str) -> EditSpec<'a> {
        EditSpec {
            old_string,
            new_string,
            replace_all: false,
            old_string_end: None,
            start_line: None,
            end_line: None,
        }
    }

    fn resolve(text: &str, spec: &EditSpec<'_>) -> Result<Resolved, Failure> {
        resolve_edit(
            text,
            &LineIndex::new(text),
            spec,
            Fallbacks::LINE_END_SPACES,
        )
    }

    fn replaced<'a>(text: &'a str, spec: &EditSpec<'_>) -> Vec<&'a str> {
        resolve(text, spec)
            .unwrap()
            .spans
            .iter()
            .map(|span| &text[span.clone()])
            .collect()
    }

    const NESTED: &str = "fn a() {\n    if x {\n        one();\n    }\n    if y {\n        two();\n    }\n}\n\nfn b() {\n    three();\n}\n";

    #[test]
    fn a_unique_string_resolves_to_its_bytes() {
        assert_eq!(replaced("one two three\n", &spec("two", "2")), ["two"]);
    }

    #[test]
    fn a_repeated_string_without_a_hint_lists_its_lines() {
        let text = "x = 1\ny = 2\nx = 1\n";
        assert_eq!(
            resolve(text, &spec("x = 1", "x = 3")),
            Err(Failure::Ambiguous {
                lines: vec![1, 3],
                kind: MatchKind::Exact
            })
        );
    }

    #[test]
    fn a_line_hint_chooses_the_occurrence_near_it() {
        let text = "x = 1\na\nb\nc\nd\ne\nf\ng\nh\nx = 1\n";
        let near_last = EditSpec {
            start_line: Some(9),
            ..spec("x = 1", "x = 3")
        };
        let resolved = resolve(text, &near_last).unwrap();
        assert_eq!(
            resolved.spans,
            vec![text.rfind("x = 1").unwrap()..text.len() - 1]
        );
    }

    #[test]
    fn a_line_hint_near_two_occurrences_chooses_neither() {
        let text = "x = 1\ny\nx = 1\n";
        let between = EditSpec {
            start_line: Some(2),
            ..spec("x = 1", "x = 3")
        };
        assert_eq!(
            resolve(text, &between),
            Err(Failure::NotNearHint {
                hint: 2,
                lines: vec![1, 3]
            })
        );
    }

    #[test]
    fn a_line_hint_equal_to_one_of_two_near_occurrences_chooses_it() {
        let text = "x = 1\ny\nx = 1\n";
        let on_second = EditSpec {
            start_line: Some(3),
            ..spec("x = 1", "x = 3")
        };
        let resolved = resolve(text, &on_second).unwrap();
        assert_eq!(resolved.spans, vec![8..13]);
    }

    #[test]
    fn a_line_hint_far_from_every_occurrence_chooses_none() {
        let text = "x = 1\na\nb\nc\nd\ne\nf\ng\nh\nx = 1\n";
        let far = EditSpec {
            start_line: Some(40),
            ..spec("x = 1", "x = 3")
        };
        assert_eq!(
            resolve(text, &far),
            Err(Failure::NotNearHint {
                hint: 40,
                lines: vec![1, 10]
            })
        );
    }

    #[test]
    fn replace_all_takes_every_occurrence() {
        let all = EditSpec {
            replace_all: true,
            ..spec("x", "y")
        };
        assert_eq!(replaced("x.x.x\n", &all), ["x", "x", "x"]);
    }

    #[test]
    fn a_block_runs_from_its_first_line_through_its_last_line() {
        let block = EditSpec {
            old_string_end: Some("}"),
            ..spec("fn a() {", "fn a() {}")
        };
        assert_eq!(
            replaced(NESTED, &block),
            ["fn a() {\n    if x {\n        one();\n    }\n    if y {\n        two();\n    }\n}"]
        );
    }

    #[test]
    fn a_block_end_with_a_line_break_takes_the_line_break() {
        let block = EditSpec {
            old_string_end: Some("    }\n"),
            ..spec("    if x {", "")
        };
        assert_eq!(
            replaced(NESTED, &block),
            ["    if x {\n        one();\n    }\n"]
        );
    }

    #[test]
    fn a_block_end_is_the_first_equal_line_when_no_hint_names_another() {
        let block = EditSpec {
            old_string_end: Some("    }"),
            ..spec("    if x {", "")
        };
        assert_eq!(
            replaced(NESTED, &block),
            ["    if x {\n        one();\n    }"]
        );
    }

    #[test]
    fn the_line_hints_choose_a_later_block_end() {
        let block = EditSpec {
            old_string_end: Some("    }"),
            start_line: Some(2),
            end_line: Some(7),
            ..spec("    if x {", "")
        };
        assert_eq!(
            replaced(NESTED, &block),
            ["    if x {\n        one();\n    }\n    if y {\n        two();\n    }"]
        );
    }

    #[test]
    fn the_line_hints_give_the_block_length_when_the_block_moved() {
        let moved = format!("// one\n// two\n// three\n// four\n// five\n// six\n{NESTED}");
        let block = EditSpec {
            old_string_end: Some("    }"),
            start_line: Some(2),
            end_line: Some(7),
            ..spec("    if x {", "")
        };
        assert_eq!(
            replaced(&moved, &block),
            ["    if x {\n        one();\n    }\n    if y {\n        two();\n    }"]
        );
    }

    #[test]
    fn a_block_end_far_from_the_hinted_length_is_refused() {
        let block = EditSpec {
            old_string_end: Some("}"),
            start_line: Some(1),
            end_line: Some(3),
            ..spec("fn a() {", "")
        };
        assert_eq!(
            resolve(NESTED, &block),
            Err(Failure::EndNotNearHint {
                expected: 3,
                lines: vec![8, 12]
            })
        );
    }

    #[test]
    fn a_block_end_must_be_a_whole_line_with_equal_indentation() {
        let block = EditSpec {
            old_string_end: Some("two();"),
            ..spec("    if y {", "")
        };
        assert_eq!(
            resolve(NESTED, &block),
            Err(Failure::EndNotFound { start_line: 5 })
        );
    }

    #[test]
    fn a_block_end_does_not_match_on_the_start_line() {
        let text = "}\nfn a() {\n}\n";
        let block = EditSpec {
            old_string_end: Some("}"),
            ..spec("fn a() {", "")
        };
        assert_eq!(replaced(text, &block), ["fn a() {\n}"]);
    }

    #[test]
    fn a_block_refuses_replace_all_and_an_end_before_the_start() {
        let all = EditSpec {
            old_string_end: Some("}"),
            replace_all: true,
            ..spec("fn a() {", "")
        };
        assert_eq!(resolve(NESTED, &all), Err(Failure::BlockWithReplaceAll));
        let backwards = EditSpec {
            old_string_end: Some("}"),
            start_line: Some(8),
            end_line: Some(1),
            ..spec("fn a() {", "")
        };
        assert_eq!(resolve(NESTED, &backwards), Err(Failure::EndBeforeStart));
    }

    #[test]
    fn a_block_equal_to_its_replacement_is_no_change() {
        let block = EditSpec {
            old_string_end: Some("}"),
            ..spec("fn b() {", "fn b() {\n    three();\n}")
        };
        assert_eq!(resolve(NESTED, &block), Err(Failure::NoChange));
    }

    #[test]
    fn spaces_at_a_line_end_do_not_stop_a_match() {
        let text = "alpha  \nbeta\t\ngamma\n";
        let resolved = resolve(text, &spec("alpha\nbeta\ngamma", "x")).unwrap();
        assert_eq!(resolved.kind, MatchKind::TrailingWhitespace);
        assert_eq!(resolved.spans, vec![0..text.len() - 1]);
    }

    #[test]
    fn a_loose_match_keeps_the_text_before_and_after_it() {
        let text = "let a = one  \n    two;  // note\n";
        let resolved = resolve(text, &spec("one\n    two;", "x")).unwrap();
        assert_eq!(resolved.kind, MatchKind::TrailingWhitespace);
        assert_eq!(&text[resolved.spans[0].clone()], "one  \n    two;");
    }

    #[test]
    fn a_pattern_with_spaces_at_its_end_matches_a_line_without_them() {
        let text = "keep\nvalue\n";
        let resolved = resolve(text, &spec("value  ", "x")).unwrap();
        assert_eq!(resolved.kind, MatchKind::TrailingWhitespace);
        assert_eq!(&text[resolved.spans[0].clone()], "value");
    }

    #[test]
    fn a_loose_match_does_not_ignore_indentation_or_other_text() {
        assert_eq!(
            resolve("  alpha\n  beta\n", &spec("alpha\nbeta", "x")),
            Err(Failure::NotFound)
        );
        assert_eq!(
            resolve("alpha\nbeta\n", &spec("alpha\nbetax", "x")),
            Err(Failure::NotFound)
        );
    }

    #[test]
    fn an_empty_or_unchanged_edit_is_refused() {
        assert_eq!(resolve("a\n", &spec("", "x")), Err(Failure::EmptyOldString));
        assert_eq!(resolve("a\n", &spec("a", "a")), Err(Failure::NoChange));
    }

    #[test]
    fn an_edit_that_overlaps_an_earlier_edit_fails_alone() {
        let text = "one two three\n";
        let index = LineIndex::new(text);
        let loose = Fallbacks::LINE_END_SPACES;
        let mut outcomes = vec![
            resolve_edit(text, &index, &spec("one two", "1 2"), loose),
            resolve_edit(text, &index, &spec("two three", "2 3"), loose),
            resolve_edit(text, &index, &spec("three", "3"), loose),
        ];
        reject_overlaps(&mut outcomes);
        assert!(outcomes[0].is_ok());
        assert_eq!(outcomes[1], Err(Failure::Overlaps { edit: 1 }));
        assert!(outcomes[2].is_ok());
    }

    #[test]
    fn a_line_index_gives_the_line_of_each_byte() {
        let index = LineIndex::new("ab\ncd\n");
        assert_eq!(
            [0, 2, 3, 5, 6].map(|pos| index.line_of(pos)),
            [1, 1, 2, 2, 3]
        );
        assert_eq!(index.line_count(), 2);
        assert_eq!(index.slot_count(), 3);
    }
}
