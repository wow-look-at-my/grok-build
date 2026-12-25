//! Copy as Markdown: turn a selection over the drawn lines of one block into Markdown source.

use std::cmp::{max, min};

use std::ops::Range;

use xai_grok_markdown::{CopyPos, CopyText};

use crate::scrollback::blocks::markdown_content::CopyIndex;
use crate::scrollback::table_geometry::{CellRef, TableGeometry};
use crate::scrollback::text_selection::{ActiveTextDrag, SelectionKind};
use crate::scrollback::types::{BlockLine, line_plain_text, selectable_cols};

/// Width of the selectable cells of `line`.
fn selectable_width(line: &BlockLine) -> u16 {
    selectable_cols(&line.content, &line.selectable).map_or(0, |cols| cols.end - cols.start)
}

/// The position on the pre-wrap lines of selectable column `col` of `line`.
fn pre_wrap_pos(line: &BlockLine, col: u16, copy: &CopyIndex<'_>) -> Option<CopyPos> {
    let md = line.md_row?;
    let origin = copy.origins.get(md.row as usize)?;
    let row_col = usize::from(md.sel_col) + usize::from(col);
    Some(CopyPos {
        line: origin.line,
        col: origin.col + row_col.saturating_sub(origin.indent),
    })
}

/// Markdown for a linear selection over `lines`.
/// `None` when the selection covers no Markdown row, or when a row at its ends draws right-to-left text.
pub(crate) fn linear_markdown(
    lines: &[BlockLine],
    drag: &ActiveTextDrag,
    copy: &CopyIndex<'_>,
) -> Option<CopyText> {
    let (anchor, head) = (&drag.anchor, &drag.head);
    let start_bl = min(anchor.block_line_idx, head.block_line_idx);
    let end_bl = max(anchor.block_line_idx, head.block_line_idx);
    // `head` is the last cell of the selection, so the end column is one past it.
    let (start_col, end_col) = if start_bl == end_bl {
        (
            min(anchor.col_within_range, head.col_within_range),
            max(anchor.col_within_range, head.col_within_range).saturating_add(1),
        )
    } else if anchor.block_line_idx <= head.block_line_idx {
        (
            anchor.col_within_range,
            head.col_within_range.saturating_add(1),
        )
    } else {
        (
            head.col_within_range,
            anchor.col_within_range.saturating_add(1),
        )
    };

    // A block can draw rows that are not Markdown (a header, a diagram caption). The selection starts and ends on the nearest Markdown rows.
    let markdown_row = |idx: &usize| {
        lines
            .get(*idx)
            .is_some_and(|l| l.selection_range == Some(anchor.range_id) && l.md_row.is_some())
    };
    let first = (start_bl..=end_bl).find(markdown_row)?;
    let last = (start_bl..=end_bl).rev().find(markdown_row)?;
    let first_line = lines.get(first)?;
    let last_line = lines.get(last)?;

    // Columns of a reordered row are visual. The source map is in logical order.
    if crate::render::bidi::is_enabled()
        && [first_line, last_line]
            .iter()
            .any(|l| crate::render::bidi::needs_bidi(&line_plain_text(&l.content)))
    {
        return None;
    }

    let from = if first == start_bl { start_col } else { 0 };
    let last_width = selectable_width(last_line);
    let to = if last == end_bl {
        end_col.min(last_width)
    } else {
        last_width
    };
    let start = pre_wrap_pos(first_line, from, copy)?;
    let end = pre_wrap_pos(last_line, to, copy)?;
    // The first row of a pre-wrap line starts at its first column.
    let from_line_start = from == 0
        && first_line
            .md_row
            .and_then(|md| copy.origins.get(md.row as usize))
            .is_some_and(|origin| origin.col == 0);
    copy.index
        .markdown_for(copy.source, start, end, from_line_start)
}

/// The table of the copy index that `geom` draws on `lines`.
fn copy_table(lines: &[BlockLine], geom: &TableGeometry, copy: &CopyIndex<'_>) -> Option<usize> {
    let md = lines.get(geom.line_range().start)?.md_row?;
    let top = copy.origins.get(md.row as usize)?.line;
    let table = copy.index.table_at_line(top)?;
    let t = copy.index.tables().get(table)?;
    (t.line_index == top && t.n_cols == geom.n_cols() && t.cells.len() == geom.n_rows() * t.n_cols)
        .then_some(table)
}

/// Markdown for a table-shaped selection: a rectangle of cells is a table, a selection in one cell is the Markdown of that text.
/// `cell_plain` is the result of `table_cell_plain_range` for the drag.
/// `None` for a linear drag, and when the copy index does not hold the table.
pub(crate) fn table_markdown(
    lines: &[BlockLine],
    geom: &TableGeometry,
    drag: &ActiveTextDrag,
    cell_plain: Option<(CellRef, Range<usize>)>,
    copy: &CopyIndex<'_>,
) -> Option<CopyText> {
    let table = copy_table(lines, geom, copy)?;
    match drag.kind {
        SelectionKind::Linear => None,
        SelectionKind::TableGrid { anchor, head } => copy
            .index
            .table_markdown(
                copy.source,
                table,
                min(anchor.row, head.row)..=max(anchor.row, head.row),
                min(anchor.col, head.col)..=max(anchor.col, head.col),
            )
            .map(CopyText::Source),
        SelectionKind::TableCell => {
            let (cell, plain) = cell_plain?;
            copy.index
                .cell_markdown(copy.source, table, cell.row, cell.col, Some(plain))
        }
    }
}

/// Markdown of one whole cell.
pub(crate) fn cell_markdown(
    lines: &[BlockLine],
    geom: &TableGeometry,
    cell: CellRef,
    copy: &CopyIndex<'_>,
) -> Option<CopyText> {
    let table = copy_table(lines, geom, copy)?;
    copy.index
        .cell_markdown(copy.source, table, cell.row, cell.col, None)
}
