//! Copy as Markdown: map drawn cells back to the source bytes that drew them.

use std::ops::{Range, RangeInclusive};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A run of cells on one drawn line and the source bytes that drew it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSeg {
    /// Display columns on the drawn line.
    pub cols: Range<usize>,
    /// Source bytes.
    pub src: Range<usize>,
    /// The cells show the source bytes unchanged.
    pub exact: bool,
}

/// How a [`CopySpan`] gets its markers back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopySpanKind {
    /// Emphasis, strong, strikethrough, link, image.
    Inline,
    /// Inline code.
    Code,
    /// A code block. The opener is the fence line, the closer is the closing fence.
    CodeBlock,
    /// A table. The opener is the header row and the delimiter row. It has no closer.
    Table,
}

/// One source element with markers that a selection can cut off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySpan {
    pub kind: CopySpanKind,
    /// The whole element, markers included.
    pub range: Range<usize>,
    /// First content byte: the opener is `range.start..open_end`.
    pub open_end: usize,
    /// Byte after the content: the closer is `close_start..range.end`.
    pub close_start: usize,
}

/// Column alignment of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CopyAlign {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// A piece of a cell's plain text and the source bytes that it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellSeg {
    /// Bytes in the cell's plain text.
    pub plain: Range<usize>,
    /// Source bytes.
    pub src: Range<usize>,
    /// The plain text equals the source bytes.
    pub exact: bool,
}

/// One table cell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyCell {
    /// Source of the cell content, without the pipes and the padding.
    pub src: Range<usize>,
    /// Pieces of the cell's plain text, in order.
    pub segs: Vec<CellSeg>,
}

/// What the parser knows about a table. The renderer adds the drawn position.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyTableSource {
    pub aligns: Vec<CopyAlign>,
    /// Row-major, `n_cols` cells for each row. The first row is the header.
    pub cells: Vec<CopyCell>,
}

/// One drawn table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTable {
    /// Index of the top border in the drawn lines.
    pub line_index: usize,
    /// Number of drawn lines, borders included.
    pub line_count: usize,
    pub n_cols: usize,
    pub aligns: Vec<CopyAlign>,
    /// Row-major, `n_cols` cells for each row. The first row is the header.
    pub cells: Vec<CopyCell>,
}

/// A cell position on the drawn (pre-wrap) lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyPos {
    pub line: usize,
    pub col: usize,
}

/// The Markdown for a selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyText {
    /// Markdown source.
    Source(String),
    /// The selection is inside one code span or code block. The drawn text is the answer.
    Rendered,
}

/// The source index of one render.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopySource {
    lines: Vec<Vec<SourceSeg>>,
    spans: Vec<CopySpan>,
    tables: Vec<CopyTable>,
}

/// Display cells of `s`: the sum of the width of each grapheme.
pub fn cells(s: &str) -> usize {
    s.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Byte offset of the grapheme that holds display column `col`. A column past the text gives the text length.
fn byte_at_col(text: &str, col: usize) -> usize {
    let mut c = 0usize;
    for (at, g) in text.grapheme_indices(true) {
        let w = UnicodeWidthStr::width(g);
        if w == 0 {
            continue;
        }
        if c + w > col {
            return at;
        }
        c += w;
    }
    text.len()
}

/// Byte offset after the grapheme that holds display column `col - 1`.
fn byte_past_col(text: &str, col: usize) -> usize {
    let mut c = 0usize;
    for (at, g) in text.grapheme_indices(true) {
        let w = UnicodeWidthStr::width(g);
        if w > 0 && c >= col {
            return at;
        }
        c += w;
    }
    text.len()
}

/// Start of the source line that holds byte `at`.
fn line_start(source: &str, at: usize) -> usize {
    source
        .as_bytes()
        .get(..at)
        .and_then(|head| head.iter().rposition(|&b| b == b'\n'))
        .map_or(0, |nl| nl + 1)
}

impl CopySource {
    pub(crate) fn new(
        lines: Vec<Vec<SourceSeg>>,
        mut spans: Vec<CopySpan>,
        tables: Vec<CopyTable>,
    ) -> Self {
        // Outer before inner.
        spans.sort_by(|x, y| {
            x.range
                .start
                .cmp(&y.range.start)
                .then(y.range.end.cmp(&x.range.end))
        });
        Self {
            lines,
            spans,
            tables,
        }
    }

    /// Segments of each drawn line.
    pub fn lines(&self) -> &[Vec<SourceSeg>] {
        &self.lines
    }

    pub fn spans(&self) -> &[CopySpan] {
        &self.spans
    }

    pub fn tables(&self) -> &[CopyTable] {
        &self.tables
    }

    /// Index of the table that draws line `line`.
    pub fn table_at_line(&self, line: usize) -> Option<usize> {
        self.tables
            .iter()
            .position(|t| (t.line_index..t.line_index + t.line_count).contains(&line))
    }

    /// Source byte of the first mapped cell in `start..end`.
    fn first_byte(&self, source: &str, start: CopyPos, end: CopyPos) -> Option<usize> {
        for line in start.line..=end.line {
            let Some(segs) = self.lines.get(line) else {
                break;
            };
            let c0 = if line == start.line { start.col } else { 0 };
            let c1 = if line == end.line {
                end.col
            } else {
                usize::MAX
            };
            for seg in segs {
                if seg.cols.end <= c0 {
                    continue;
                }
                if seg.cols.start >= c1 {
                    break;
                }
                if !seg.exact {
                    return Some(seg.src.start);
                }
                let text = source.get(seg.src.clone())?;
                let col = c0.saturating_sub(seg.cols.start);
                return Some(seg.src.start + byte_at_col(text, col));
            }
        }
        None
    }

    /// Source byte after the last mapped cell in `start..end`.
    fn last_byte(&self, source: &str, start: CopyPos, end: CopyPos) -> Option<usize> {
        for line in (start.line..=end.line).rev() {
            let Some(segs) = self.lines.get(line) else {
                continue;
            };
            let c0 = if line == start.line { start.col } else { 0 };
            let c1 = if line == end.line {
                end.col
            } else {
                usize::MAX
            };
            for seg in segs.iter().rev() {
                if seg.cols.start >= c1 {
                    continue;
                }
                if seg.cols.end <= c0 {
                    break;
                }
                if !seg.exact {
                    return Some(seg.src.end);
                }
                let text = source.get(seg.src.clone())?;
                let col = c1.min(seg.cols.end) - seg.cols.start;
                return Some(seg.src.start + byte_past_col(text, col));
            }
        }
        None
    }

    /// End of the source that the lines before `line` show.
    fn mapped_end_before(&self, line: usize) -> usize {
        self.lines
            .get(..line)
            .into_iter()
            .flatten()
            .rev()
            .find_map(|segs| segs.last())
            .map_or(0, |seg| seg.src.end)
    }

    /// Markdown for the cells from `start` to `end` (`end.col` is exclusive).
    /// `from_line_start` says that `start` is the first cell of its line that a selection can reach.
    /// `None` when the range has no mapped cell.
    pub fn markdown_for(
        &self,
        source: &str,
        start: CopyPos,
        end: CopyPos,
        from_line_start: bool,
    ) -> Option<CopyText> {
        let mut a = self.first_byte(source, start, end)?;
        let b = self.last_byte(source, start, end)?;
        if a >= b {
            return None;
        }
        if self.is_literal_code(a, b) {
            return Some(CopyText::Rendered);
        }
        // A selection that takes a line from its first cell to its end also takes the markers before that cell (`## `, `> `).
        let line_end = self
            .lines
            .get(start.line)
            .and_then(|segs| segs.last())
            .map_or(0, |seg| seg.cols.end);
        let whole_line = end.line > start.line || end.col >= line_end;
        if from_line_start && whole_line {
            let ls = line_start(source, a);
            if self.mapped_end_before(start.line) <= ls {
                a = ls;
            }
        }
        self.balance(source, a, b, false)
    }

    /// The selection is inside the content of one code span or code block.
    fn is_literal_code(&self, a: usize, b: usize) -> bool {
        self.spans.iter().any(|s| {
            matches!(s.kind, CopySpanKind::Code | CopySpanKind::CodeBlock)
                && s.open_end <= a
                && b <= s.close_start
        })
    }

    /// Slice `a..b` of the source, with each marker that the slice cut off put back. A cell copy never takes the table header.
    fn balance(&self, source: &str, mut a: usize, mut b: usize, in_cell: bool) -> Option<CopyText> {
        if a >= b {
            return None;
        }
        if self.is_literal_code(a, b) {
            return Some(CopyText::Rendered);
        }
        // Move an end that is inside a marker to the edge of the marker.
        for s in &self.spans {
            if s.range.end <= a || s.range.start >= b || (in_cell && s.kind == CopySpanKind::Table)
            {
                continue;
            }
            if s.range.start < a && a < s.open_end {
                a = s.range.start;
            }
            // A link draws its closer. A selection that starts on it and goes on takes the whole link.
            if a == s.close_start && a > s.range.start && s.close_start < s.range.end && b > a {
                a = s.range.start;
            }
            if s.close_start < b && b < s.range.end && a < s.close_start {
                b = s.range.end;
            }
            if s.kind == CopySpanKind::Table && s.range.start < b && b < s.open_end {
                b = s.open_end;
            }
        }
        let mut out = String::new();
        let mut closers: Vec<&CopySpan> = Vec::new();
        for s in &self.spans {
            if s.range.end <= a || s.range.start >= b || (in_cell && s.kind == CopySpanKind::Table)
            {
                continue;
            }
            if s.range.start < a && a < s.close_start {
                out.push_str(source.get(s.range.start..s.open_end)?);
            }
            if b < s.range.end && b > s.open_end && b <= s.close_start {
                closers.push(s);
            }
        }
        out.push_str(source.get(a..b)?.trim_end_matches('\n'));
        for s in closers.iter().rev() {
            let closer = source.get(s.close_start..s.range.end)?;
            if s.kind != CopySpanKind::CodeBlock {
                out.push_str(closer);
                continue;
            }
            if !out.ends_with('\n') {
                out.push('\n');
            }
            // Keep the indent of the fence: a fence in a list item closes at the indent of the item.
            let closer = closer.trim_matches(['\n', '\r']).trim_end();
            if closer.trim_start().is_empty() {
                // An open fence has no closer yet: close it with its own fence.
                let opener = source.get(s.range.start..s.open_end)?;
                let indent = opener.len() - opener.trim_start().len();
                let fence = opener
                    .char_indices()
                    .skip_while(|(at, _)| *at < indent)
                    .take_while(|(_, c)| matches!(c, '`' | '~'))
                    .last()
                    .map_or(indent, |(at, c)| at + c.len_utf8());
                out.push_str(opener.get(..fence)?);
            } else {
                out.push_str(closer);
            }
        }
        Some(CopyText::Source(out))
    }

    /// A GitHub table of the cells in `rows` x `cols`. The first row is the header. The header is always in the output.
    pub fn table_markdown(
        &self,
        source: &str,
        table: usize,
        rows: RangeInclusive<usize>,
        cols: RangeInclusive<usize>,
    ) -> Option<String> {
        let t = self.tables.get(table)?;
        if t.n_cols == 0 {
            return None;
        }
        let n_rows = t.cells.len() / t.n_cols;
        let (c0, c1) = (*cols.start(), (*cols.end()).min(t.n_cols - 1));
        let (r0, r1) = (*rows.start(), (*rows.end()).min(n_rows.checked_sub(1)?));
        if c0 > c1 || r0 > r1 {
            return None;
        }
        let row_text = |row: usize| -> String {
            let mut line = String::from("|");
            for col in c0..=c1 {
                let cell = t
                    .cells
                    .get(row * t.n_cols + col)
                    .and_then(|cell| source.get(cell.src.clone()))
                    .unwrap_or("");
                line.push(' ');
                line.push_str(cell.trim());
                line.push_str(" |");
            }
            line
        };
        let mut out = row_text(0);
        out.push_str("\n|");
        for col in c0..=c1 {
            out.push_str(match t.aligns.get(col).copied().unwrap_or_default() {
                CopyAlign::None => " --- |",
                CopyAlign::Left => " :--- |",
                CopyAlign::Center => " :---: |",
                CopyAlign::Right => " ---: |",
            });
        }
        for row in r0.max(1)..=r1 {
            out.push('\n');
            out.push_str(&row_text(row));
        }
        Some(out)
    }

    /// Markdown for one table cell. `plain` is a byte range of the cell's plain text, or `None` for the whole cell.
    pub fn cell_markdown(
        &self,
        source: &str,
        table: usize,
        row: usize,
        col: usize,
        plain: Option<Range<usize>>,
    ) -> Option<CopyText> {
        let t = self.tables.get(table)?;
        if col >= t.n_cols {
            return None;
        }
        let cell = t.cells.get(row * t.n_cols + col)?;
        let Some(plain) = plain else {
            return self.balance(source, cell.src.start, cell.src.end, true);
        };
        let mut a = None;
        let mut b = None;
        for seg in &cell.segs {
            if seg.plain.end <= plain.start || seg.plain.start >= plain.end {
                continue;
            }
            let (from, to) = if seg.exact {
                (
                    seg.src.start + plain.start.saturating_sub(seg.plain.start),
                    seg.src.start + plain.end.min(seg.plain.end) - seg.plain.start,
                )
            } else {
                (seg.src.start, seg.src.end)
            };
            a.get_or_insert(from);
            b = Some(to);
        }
        self.balance(source, a?, b?, true)
    }
}

/// One piece of a transformed chunk: output bytes and the source bytes that they show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Piece {
    /// Bytes in the transformed text.
    pub(crate) out: Range<usize>,
    /// Source bytes.
    pub(crate) src: Range<usize>,
    /// The output bytes equal the source bytes.
    pub(crate) exact: bool,
}

/// Byte range of each line of `source[range]`, without the line ends. A last line that is empty is left out.
pub(crate) fn source_lines(source: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let Some(text) = source.get(range.clone()) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let mut at = range.start;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        lines.push(at..at + body.len());
        at += line.len();
    }
    lines
}

/// `range` without the line end that closes it.
pub(crate) fn trim_line_end(source: &str, range: Range<usize>) -> Range<usize> {
    let text = source.get(range.clone()).unwrap_or("");
    range.start..range.start + text.trim_end_matches(['\n', '\r']).len()
}

/// Collects the segments of each drawn line. An `off` recorder does no work.
#[derive(Debug, Default)]
pub(crate) struct SourceRecorder {
    on: bool,
    col: usize,
    cur: Vec<SourceSeg>,
    lines: Vec<Vec<SourceSeg>>,
    /// Source lines of the replacement that draws now, and the index of the next one.
    replace_lines: Vec<Range<usize>>,
    replace_next: usize,
    /// Text that the replacement put on the current line.
    replace_text: String,
}

impl SourceRecorder {
    pub(crate) fn off() -> Self {
        Self::default()
    }

    pub(crate) fn on() -> Self {
        Self {
            on: true,
            ..Self::default()
        }
    }

    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// `drawn` goes on the current line and shows `src`.
    pub(crate) fn cells(&mut self, drawn: &str, src: Range<usize>, exact: bool) {
        if !self.on || drawn.is_empty() {
            return;
        }
        let start = self.col;
        self.col += cells(drawn);
        if exact
            && let Some(last) = self.cur.last_mut()
            && last.exact
            && last.cols.end == start
            && last.src.end == src.start
        {
            last.cols.end = self.col;
            last.src.end = src.end;
            return;
        }
        self.cur.push(SourceSeg {
            cols: start..self.col,
            src,
            exact,
        });
    }

    /// A replacement (highlighted code) starts. It draws `source[range]` line for line.
    pub(crate) fn begin_replace(&mut self, source: &str, range: Range<usize>) {
        if !self.on {
            return;
        }
        self.replace_lines = source_lines(source, range);
        self.replace_next = 0;
        self.replace_text.clear();
    }

    /// The replacement put `drawn` on the current line.
    pub(crate) fn replace_cells(&mut self, drawn: &str) {
        if self.on {
            self.replace_text.push_str(drawn);
        }
    }

    /// The renderer pushed a line of the replacement.
    /// The drawn text is the tail of its source line when the line has a container prefix (a list indent, a quote marker).
    pub(crate) fn end_replace_line(&mut self, source: &str) {
        if !self.on {
            return;
        }
        let drawn = std::mem::take(&mut self.replace_text);
        let line = self.replace_lines.get(self.replace_next).cloned();
        self.replace_next += 1;
        match line {
            Some(line)
                if source
                    .get(line.clone())
                    .is_some_and(|s| s.ends_with(&drawn)) =>
            {
                self.cells(&drawn, line.end - drawn.len()..line.end, true);
            }
            Some(line) if !line.is_empty() => self.cells(&drawn, line, false),
            _ => {}
        }
        self.replace_text = drawn;
        self.replace_text.clear();
        self.end_line();
    }

    /// Record the part `out` of a transformed chunk. `pieces` map the chunk to the source.
    pub(crate) fn chunk(&mut self, transformed: &str, pieces: &[Piece], out: Range<usize>) {
        if !self.on {
            return;
        }
        for piece in pieces {
            let from = piece.out.start.max(out.start);
            let to = piece.out.end.min(out.end);
            if from >= to {
                continue;
            }
            let Some(drawn) = transformed.get(from..to) else {
                continue;
            };
            if piece.exact {
                let src = piece.src.start + (from - piece.out.start)
                    ..piece.src.start + (to - piece.out.start);
                self.cells(drawn, src, true);
            } else {
                self.cells(drawn, piece.src.clone(), false);
            }
        }
    }

    /// The renderer pushed the current line.
    pub(crate) fn end_line(&mut self) {
        if !self.on {
            return;
        }
        self.lines.push(std::mem::take(&mut self.cur));
        self.col = 0;
    }

    /// The renderer pushed a whole line that it did not build from spans (a table row, diagram art). It shows all of `src`.
    pub(crate) fn block_line(&mut self, drawn: &ratatui::text::Line<'_>, src: Range<usize>) {
        if !self.on {
            return;
        }
        let width: usize = drawn.spans.iter().map(|span| cells(&span.content)).sum();
        let seg = (width > 0 && !src.is_empty()).then_some(SourceSeg {
            cols: 0..width,
            src,
            exact: false,
        });
        self.lines.push(seg.into_iter().collect());
        self.cur.clear();
        self.col = 0;
    }

    pub(crate) fn into_lines(self) -> Vec<Vec<SourceSeg>> {
        self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_markdown_copy_source;
    use crate::style::test_style::STYLE;

    fn render(md: &str) -> (Vec<String>, CopySource) {
        let (out, copy) = render_markdown_copy_source(md, STYLE, true, None, None, true);
        let lines = out
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        (lines, copy)
    }

    /// Position of the first `needle` at or after `from`. `past` gives the cell after the needle.
    fn find(lines: &[String], needle: &str, from: CopyPos, past: bool) -> CopyPos {
        for (line, text) in lines.iter().enumerate().skip(from.line) {
            let skip = if line == from.line { from.col } else { 0 };
            let skip_bytes = byte_at_col(text, skip);
            let Some(rest) = text.get(skip_bytes..) else {
                continue;
            };
            if let Some(at) = rest.find(needle) {
                let end = skip_bytes + at + if past { needle.len() } else { 0 };
                return CopyPos {
                    line,
                    col: cells(text.get(..end).unwrap_or("")),
                };
            }
        }
        panic!("{needle:?} is not in {lines:?}");
    }

    /// Markdown for the selection from the start of `first` to the end of `last`.
    fn copy(md: &str, first: &str, last: &str) -> CopyText {
        let (lines, index) = render(md);
        let start = find(&lines, first, CopyPos { line: 0, col: 0 }, false);
        let end = find(&lines, last, start, true);
        let head: &str = lines
            .get(start.line)
            .and_then(|l| l.get(..byte_at_col(l, start.col)))
            .unwrap_or("");
        let from_line_start = head.chars().all(|c| c == '│' || c == ' ');
        index
            .markdown_for(md, start, end, from_line_start)
            .unwrap_or_else(|| panic!("no markdown for {first:?}..{last:?} in {lines:?}"))
    }

    fn src(s: &str) -> CopyText {
        CopyText::Source(s.to_string())
    }

    #[test]
    fn column_helpers_keep_wide_and_zero_width_graphemes_whole() {
        assert_eq!(byte_at_col("a界b", 1), 1);
        assert_eq!(byte_at_col("a界b", 2), 1);
        assert_eq!(byte_at_col("a界b", 3), 4);
        assert_eq!(byte_past_col("a界b", 2), 4);
        assert_eq!(byte_past_col("e\u{301}x", 1), 3);
        assert_eq!(byte_past_col("abc", 0), 0);
        assert_eq!(byte_at_col("abc", 9), 3);
    }

    #[test]
    fn each_drawn_line_has_segments_that_match_the_source() {
        let docs = [
            "# Title\n\nSome **bold**, *it*, ~~gone~~ and `code` text.\nSecond source line.\n",
            "- one\n- two **b**\n  1. nested\n\n> quote *q*\n> more\n",
            "Intro\n\n```rust\nfn a() {}\n\nfn b() {}\n```\n\nOutro\n",
            "| A | B |\n|---|:-:|\n| 1 | **2** |\n| `x` | [l](https://e.com) |\n\nAfter\n",
            "See [the docs](https://example.com/x) and <https://auto.example> now.\n",
            "A &amp; B, $E=mc^2$ inline.\n\n---\n\nfoo<br>bar\n",
            "- item\n  ```sh\n  ls -la\n  ```\n- next\n",
            "> ```rust\n> let x = 1;\n> ```\n",
            "```mermaid\nflowchart TD\n  A --> B\n```\n\ntail\n",
            include_str!("../fuzz/seeds/render_all/bench.md"),
        ];
        let highlighters = [None, Some(crate::syntax::test_syntect())];
        for (md, syntect) in docs
            .into_iter()
            .flat_map(|md| highlighters.map(|syntect| (md, syntect)))
        {
            let (out, index) =
                render_markdown_copy_source(md, STYLE, true, syntect, Some(60), true);
            assert_eq!(
                index.lines().len(),
                out.lines.len(),
                "line count for {md:?}"
            );
            for (line, segs) in out.lines.iter().zip(index.lines()) {
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                let mut prev_end = 0;
                for seg in segs {
                    assert!(seg.cols.start >= prev_end, "segments overlap in {text:?}");
                    assert!(seg.cols.end <= cells(&text), "segment past {text:?}");
                    assert!(seg.src.end <= md.len() && seg.src.start <= seg.src.end);
                    prev_end = seg.cols.end;
                    if seg.exact {
                        let from = byte_at_col(&text, seg.cols.start);
                        let to = byte_past_col(&text, seg.cols.end);
                        assert_eq!(
                            text.get(from..to),
                            md.get(seg.src.clone()),
                            "exact segment of {text:?}"
                        );
                    }
                }
            }
            for s in index.spans() {
                assert!(s.range.start <= s.open_end, "{s:?}");
                assert!(s.open_end <= s.close_start, "{s:?}");
                assert!(s.close_start <= s.range.end, "{s:?}");
                assert!(md.get(s.range.clone()).is_some(), "{s:?}");
            }
        }
    }

    #[test]
    fn inline_markers_come_back() {
        let md = "Some **bold** and `code` and *it* and ~~gone~~ text.";
        assert_eq!(copy(md, "bold", "it"), src("**bold** and `code` and *it*"));
        assert_eq!(copy(md, "Some", "text."), src(md));
        assert_eq!(copy(md, "gone", "gone"), src("~~gone~~"));
    }

    #[test]
    fn a_cut_inside_an_element_gets_both_markers() {
        let md = "Some **bold** text";
        assert_eq!(copy(md, "ol", "ol"), src("**ol**"));
        assert_eq!(copy(md, "me", "bo"), src("me **bo**"));
        assert_eq!(copy(md, "ld", "te"), src("**ld** te"));
    }

    #[test]
    fn nested_markers_close_inner_first() {
        let md = "**bold `code` more**";
        assert_eq!(copy(md, "ld", "co"), src("**ld `co`**"));
        assert_eq!(copy(md, "de", "mo"), src("**`de` mo**"));
    }

    #[test]
    fn a_selection_inside_code_is_the_drawn_text() {
        assert_eq!(
            copy("Run `cargo build` now", "cargo", "build"),
            CopyText::Rendered
        );
        assert_eq!(
            copy("Run `cargo build` now", "argo", "bui"),
            CopyText::Rendered
        );
        let md = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n```\n\nOutro";
        assert_eq!(copy(md, "fn a", "fn b() {}"), CopyText::Rendered);
    }

    #[test]
    fn a_code_block_gets_its_fences_when_the_selection_leaves_it() {
        let md = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n```\n\nOutro";
        assert_eq!(copy(md, "Intro", "Outro"), src(md));
        assert_eq!(
            copy(md, "Intro", "fn a() {}"),
            src("Intro\n\n```rust\nfn a() {}\n```")
        );
        assert_eq!(
            copy(md, "fn b", "Outro"),
            src("```rust\nfn b() {}\n```\n\nOutro")
        );
    }

    /// Highlighted code is drawn without the indent of its list item. The source keeps it, and the copy is the source.
    #[test]
    fn highlighted_code_in_a_list_item_copies_as_its_source_lines() {
        let md = "- item\n  ```rust\n  let x = 1;\n  let y = 2;\n  ```\n- next\n";
        let syntect = crate::syntax::test_syntect();
        let (out, index) = render_markdown_copy_source(md, STYLE, true, Some(syntect), None, true);
        let lines: Vec<String> = out
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let start = find(&lines, "•", CopyPos { line: 0, col: 0 }, false);
        let end = find(&lines, "next", start, true);
        assert_eq!(
            index.markdown_for(md, start, end, true),
            Some(src(md.trim_end()))
        );
        // Inside the block, the drawn code is the answer.
        let start = find(&lines, "let x", CopyPos { line: 0, col: 0 }, false);
        let end = find(&lines, "y = 2;", start, true);
        assert_eq!(
            index.markdown_for(md, start, end, true),
            Some(CopyText::Rendered)
        );
        // From the item text into the block: the closing fence keeps the indent of the item.
        let start = find(&lines, "item", CopyPos { line: 0, col: 0 }, false);
        let end = find(&lines, "x = 1;", start, true);
        assert_eq!(
            index.markdown_for(md, start, end, false),
            Some(src("item\n  ```rust\n  let x = 1;\n  ```"))
        );
    }

    #[test]
    fn an_open_code_block_is_closed_with_its_own_fence() {
        let md = "Intro\n\n~~~sh\nls\npwd";
        assert_eq!(copy(md, "Intro", "ls"), src("Intro\n\n~~~sh\nls\n~~~"));
    }

    #[test]
    fn a_heading_keeps_its_marker_when_the_whole_line_is_taken() {
        let md = "## Title here\n\npara";
        assert_eq!(copy(md, "Title", "here"), src("## Title here"));
        assert_eq!(copy(md, "Title", "para"), src(md));
        assert_eq!(copy(md, "Title", "Title"), src("Title"));
        assert_eq!(copy(md, "here", "para"), src("here\n\npara"));
    }

    #[test]
    fn list_markers_are_source_markers() {
        let md = "- one\n- **two**\n1. three\n";
        assert_eq!(copy(md, "•", "two"), src("- one\n- **two**"));
        assert_eq!(copy(md, "one", "three"), src("one\n- **two**\n1. three"));
    }

    #[test]
    fn a_quote_keeps_its_marker_when_the_whole_line_is_taken() {
        let md = "> quoted **text** here\n";
        assert_eq!(copy(md, "quoted", "here"), src("> quoted **text** here"));
        assert_eq!(copy(md, "quoted", "text"), src("quoted **text**"));
    }

    #[test]
    fn a_link_comes_back_whole() {
        let md = "See [the docs](https://example.com/x) now";
        assert_eq!(
            copy(md, "the docs", "the docs"),
            src("[the docs](https://example.com/x)")
        );
        assert_eq!(
            copy(md, "docs", "now"),
            src("[docs](https://example.com/x) now")
        );
        assert_eq!(
            copy(md, "See", "example"),
            src("See [the docs](https://example.com/x)")
        );
        assert_eq!(copy(md, "example", "com"), src("example.com"));
    }

    #[test]
    fn a_soft_break_copies_as_the_source_newline() {
        let md = "line one\nline two";
        assert_eq!(copy(md, "one", "two"), src("one\nline two"));
    }

    #[test]
    fn rendered_text_that_differs_copies_its_whole_source() {
        assert_eq!(copy("A &amp; B", "A", "B"), src("A &amp; B"));
        assert_eq!(
            copy("so $E=mc^2$ holds", "so", "holds"),
            src("so $E=mc^2$ holds")
        );
    }

    #[test]
    fn a_table_copies_as_its_source_rows() {
        let md = "Before\n\n| A | B |\n|---|---|\n| 1 | **2** |\n| 3 | 4 |\n\nAfter";
        assert_eq!(copy(md, "Before", "After"), src(md));
        // A selection that starts below the header still gives a table.
        assert_eq!(
            copy(md, "3", "After"),
            src("| A | B |\n|---|---|\n| 3 | 4 |\n\nAfter")
        );
        assert_eq!(
            copy(md, "Before", "A"),
            src("Before\n\n| A | B |\n|---|---|")
        );
    }

    #[test]
    fn a_cell_rectangle_copies_as_a_table() {
        let md = "| A | B | C |\n|---|:-:|--:|\n| 1 | **2** | `x` |\n| 3 | 4 | 5 |\n";
        let (_, index) = render(md);
        let table = index.table_at_line(0).expect("the table starts on line 0");
        assert_eq!(
            index.table_markdown(md, table, 1..=1, 1..=2).as_deref(),
            Some("| B | C |\n| :---: | ---: |\n| **2** | `x` |")
        );
        assert_eq!(
            index.table_markdown(md, table, 0..=2, 0..=0).as_deref(),
            Some("| A |\n| --- |\n| 1 |\n| 3 |")
        );
    }

    #[test]
    fn a_cell_copies_as_its_source() {
        let md = "| A | B |\n|---|---|\n| see **bold** and `code` | 4 |\n";
        let (_, index) = render(md);
        let table = index.table_at_line(0).expect("the table starts on line 0");
        assert_eq!(
            index.cell_markdown(md, table, 1, 0, None),
            Some(src("see **bold** and `code`"))
        );
        // Plain text of the cell: "see bold and code".
        assert_eq!(
            index.cell_markdown(md, table, 1, 0, Some(4..12)),
            Some(src("**bold** and"))
        );
        assert_eq!(
            index.cell_markdown(md, table, 1, 0, Some(5..7)),
            Some(src("**ol**"))
        );
        assert_eq!(
            index.cell_markdown(md, table, 1, 0, Some(13..17)),
            Some(CopyText::Rendered)
        );
    }

    #[test]
    fn the_streaming_renderer_gives_the_same_index() {
        let md =
            "# T\n\nSome **bold** text.\n\n| A |\n|---|\n| 1 |\n\n```rust\nfn a() {}\n```\n\nEnd\n";
        let mut renderer = crate::StreamingMarkdownRenderer::new(STYLE, true);
        for chunk in md.split_inclusive('\n') {
            renderer.push_and_render(chunk, None);
        }
        let streamed = renderer
            .copy_source(None)
            .expect("the stream is consistent");
        renderer.finish(None);
        let finished = renderer
            .copy_source(None)
            .expect("the finished render is consistent");
        let (_, batch) = render_markdown_copy_source(md, STYLE, true, None, None, true);
        assert_eq!(streamed, batch);
        assert_eq!(finished, batch);
    }
}
