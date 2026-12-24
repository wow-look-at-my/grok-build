# Copy-as-Markdown notes

A mouse selection in the transcript copies the Markdown source of what it covers. `[ui].copy_format` selects that (`markdown`, the default) or the text as drawn (`text`). Settings › "Copy format" writes it, and the next copy uses it.

```text
drawn:   Some bold and code text        (bold is bold, code is styled)
copied:  Some **bold** and `code` text
```

## How a selection becomes Markdown

- The copy is a slice of the source, not a new serialization. The renderer records which source bytes each drawn cell shows (`xai-grok-markdown/src/copy_source.rs`, `SourceRecorder`). A hidden marker has no cell. A cell that shows other text than its source (a bullet, a rule, rendered math, a table row) stands for the whole source range.
- The index is not kept. `StreamingMarkdownRenderer::copy_source` makes it at copy time with a fresh render of the whole source, and `MarkdownContent::with_copy_index` keeps it until the content or the width changes. A normal render records nothing.
- A stream can hold lines that it drew before later text changed their meaning. Then the fresh render does not match the drawn lines, `copy_source` gives `None`, and the copy is the drawn text. `with_copy_index` writes a warning to the log.
- Each drawn `BlockLine` of a Markdown block has an `md_row`: the wrapped row it draws. `word_wrap_row_origins` gives the pre-wrap line and column of each row. `scrollback/copy_markdown.rs` turns a selection into a position range on the pre-wrap lines with both.
- `CopySource::markdown_for` slices the source and puts back each marker that the slice cut off. The parser records the marker ranges (`CopySpan`).

## What the rules give

| Selection | Copy |
| --- | --- |
| A part of bold, italic, strikethrough or link text | The text with both markers |
| Inside one code span or one code block | The code as drawn, with no backtick and no fence |
| From prose into a code block, or out of one | The fence that the selection cut off is put back |
| A line from its first cell to its end | The markers before the first cell too: `## `, `> ` |
| A part of a heading line | The text only |
| Rows of a table, in a linear selection | The source rows. A selection that starts below the header gets the header and the delimiter row |
| A rectangle of cells | A table of those cells, with the header row |
| Text in one cell | The Markdown of that text |
| Whole blocks (a drag that starts beside the text) | The source of each message |

- A selection inside code copies no marker so that a command pastes into a shell as it is.
- A block that is not Markdown (a tool call, a prompt) copies its drawn text in both modes. Raw mode draws the source, so it copies the source.
- A row that draws right-to-left text copies its drawn text: its columns are visual and the index is in source order.
- The block viewer shows the pre-wrap lines of a message, one line for each item. Its text selection is a position range on those lines (`BlockViewerPane::markdown_selection`), and `MarkdownContent::with_copy_source` gives the index without a wrap. The viewer has no cell selection: a drag over table rows is a linear selection.
- A pane with its own selection code (the plan viewer, a modal) copies the drawn text.
