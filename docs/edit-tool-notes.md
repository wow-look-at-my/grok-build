# Edit-tool notes

`search_replace` lives in `xai-grok-tools/src/implementations/grok_build/search_replace/`. `resolve.rs` finds the bytes each edit replaces. `report.rs` builds the text the model gets back. `mod.rs` reads and writes the file.

## The forms of one edit

- A plain edit replaces `old_string`. The string must be in the file one time, unless `replace_all` is set.
- A block edit sets `old_string_end`. `old_string` is then the first line of the block, and `old_string_end` is its whole last line. The edit replaces everything from the first line through the last line. The model sends the ends and not the block.
- The end of a block is the first later line that equals `old_string_end`. The indentation must be equal. The match cannot end on the line where the start match ends.
- `start_line` and `end_line` are hints. A read shows a number on every tenth line only. The model counts the others. A hint is good when it is within `LINE_HINT_TOLERANCE` lines of the real line.
- `start_line` chooses one occurrence of a string that is in the file more than once. When more than one occurrence is near the hint, the occurrence on the hinted line is chosen. When the hint still chooses none, the edit fails and lists the lines.
- With both hints, the tool takes their difference as the length of the block. That length stays true when lines above the block moved it. A block end that does not fit the length fails the edit. Nothing is written.

## Several edits in one call

- `more_edits` holds more edits to the same file. Each one has the fields of the call without the path.
- Every edit is matched against the file as it was before the call. So each line hint counts in that file.
- An edit that fails does not stop the others. The result names each edit that did not apply, with its position in the call and the reason. A call where no edit applies writes nothing.
- An edit whose span overlaps the span of an earlier edit of the call fails alone.

## Matching

- A match is exact first. When there is none, a line of the file can differ from `old_string` by the spaces and tabs at its end. A read does not show those characters.
- Indentation is never ignored.
- By default, the typography fallback (`unicode_normalized_fallback`) comes last and is off.

## The result text

- A result gives the lines that changed, in the file after the call. A block edit adds the lines it replaced, in the file before the call. The result does not repeat the path.
- `replace_all` gives the count of the replaced occurrences.
- A note follows when an edit sent text it did not need. One note is for unchanged lines that are in both strings. The other is for a long old text with no block end. Each names the parameter that avoids the waste. No note names a parameter that the toolset hides.
- The tool never refuses an edit for its size. A refusal makes the model send the same text again.

## The card before the call runs

- The tool-call card of a plain edit shows `old_string` and `new_string`.
- A block edit and a several-edit call change more than those strings show. `SearchReplaceInput::preview` resolves the edits against the file, and the card shows every line the call replaces. The permission prompt draws that card.

## Description

- The description opens with the block form and a JSON example of it. A test parses the example as a call.
- The schema text of `old_string` points at `old_string_end`, and the block parameters come right after it. Every field of a `more_edits` item has its own text.
- An edit that sends a long old text whole is told about the block form. That edit is in the note on success and in the error when the text is not found (`LONG_OLD_TEXT_LINES`).
- The description, the schema text and the errors leave out what the toolset hides.

## File writes through the shell

- The edit description and the shell description both forbid a file write through the shell. That covers a heredoc, a redirect, and a script that writes a file.
- The system prompt and the subagent prompt carry the same rule.
- The shell tool refuses a heredoc that `cat` or `tee` sends into a file (`bash/heredoc_write.rs`). It refuses only when the toolset has a file tool, and only for a file inside a git repository that git does not ignore. A heredoc that feeds a program is not a file write.
- No hint of the edit tool sends the model to the shell. The typography hint points at a block edit between a couple of ASCII-only lines.
