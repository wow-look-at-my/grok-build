//! Copy as Markdown, from a selection over a real block to the clipboard text.

use super::*;
use crate::app::agent_view::test_fixtures::make_agent;
use crate::appearance::CopyFormat;
use crate::appearance::cache::set_copy_format;
use crate::scrollback::block::RenderBlock;
use crate::scrollback::table_geometry::CellRef;
use crate::scrollback::text_selection::{ResolvedSelectableLine, VisibleBlockGeometry};
use crate::scrollback::types::{derive_selection_text, selectable_cols, str_display_cells};

const WIDTH: u16 = 40;

/// An agent with `block` as its only entry, and a selection model made from the lines that the block draws at `width`.
fn agent_with(block: RenderBlock, width: u16) -> AgentView {
    set_copy_format(CopyFormat::Markdown);
    let mut agent = make_agent();
    agent.scrollback.push_block(block);
    let mut model = ResolvedSelectionModel::default();
    {
        let entry = agent.scrollback.get(0).expect("the block is entry 0");
        let appearance = agent.scrollback.appearance();
        let effective = entry.effective_output(width, appearance, false, agent.scrollback.cwd());
        for (i, line) in effective.output().lines.iter().enumerate() {
            let (Some(range_id), Some(cols)) = (
                line.selection_range,
                selectable_cols(&line.content, &line.selectable),
            ) else {
                continue;
            };
            model.push_line(ResolvedSelectableLine {
                entry_idx: 0,
                range_id,
                block_line_idx: i,
                screen_y: i as u16,
                screen_x: 0,
                selectable_cols: cols,
                text: derive_selection_text(line),
                painted_region: None,
                joiner_to_previous: line.joiner.clone(),
            });
        }
    }
    let area = Rect::new(0, 0, width, 200);
    model.visible_blocks.push(VisibleBlockGeometry {
        entry_idx: 0,
        area,
        content_area: area,
        selection_area: area,
        content_width: width,
        top_clipped: false,
        bottom_clipped: false,
        drag_startable: true,
    });
    agent.update_scrollback_selection_state(model, Default::default());
    agent
}

fn agent_with_message(markdown: &str, width: u16) -> AgentView {
    agent_with(RenderBlock::agent_message(markdown), width)
}

/// The block line and the column of `needle` in the selectable text, at or after `from`.
/// `last_cell` gives the last cell of the needle, else the first one.
fn locate(agent: &AgentView, needle: &str, from: (usize, u16), last_cell: bool) -> RangeHit {
    for range in &agent.last_scrollback_selection_model.ranges {
        for line in &range.lines {
            if line.block_line_idx < from.0 {
                continue;
            }
            let skip = if line.block_line_idx == from.0 {
                from.1
            } else {
                0
            };
            let skip_bytes = line
                .text
                .char_indices()
                .map(|(at, _)| at)
                .find(|at| {
                    str_display_cells(line.text.get(..*at).unwrap_or("")) >= usize::from(skip)
                })
                .unwrap_or(line.text.len());
            let Some(at) = line
                .text
                .get(skip_bytes..)
                .and_then(|rest| rest.find(needle))
            else {
                continue;
            };
            let start = skip_bytes + at;
            let cells = |end: usize| str_display_cells(line.text.get(..end).unwrap_or("")) as u16;
            return RangeHit {
                entry_idx: 0,
                range_id: range.range_id,
                block_line_idx: line.block_line_idx,
                col_within_range: if last_cell {
                    cells(start + needle.len()).saturating_sub(1)
                } else {
                    cells(start)
                },
            };
        }
    }
    panic!("{needle:?} is not in the drawn lines");
}

/// The linear drag from the first cell of `first` to the last cell of `last`.
fn drag(agent: &AgentView, first: &str, last: &str) -> ActiveTextDrag {
    let anchor = locate(agent, first, (0, 0), false);
    let head = locate(
        agent,
        last,
        (anchor.block_line_idx, anchor.col_within_range),
        true,
    );
    ActiveTextDrag {
        anchor,
        head,
        kind: SelectionKind::Linear,
        anchor_content_width: None,
    }
}

/// What a drag from `first` to `last` puts on the clipboard.
fn copied(agent: &AgentView, first: &str, last: &str) -> String {
    agent
        .reconstruct_drag_copy(&drag(agent, first, last))
        .expect("the drag copies text")
        .0
}

#[test]
fn a_drag_over_inline_formatting_copies_the_markdown() {
    let agent = agent_with_message("Some **bold** and `code` and *it* text.", WIDTH);
    assert_eq!(copied(&agent, "bold", "it"), "**bold** and `code` and *it*");
    assert_eq!(copied(&agent, "ol", "ol"), "**ol**");
}

#[test]
fn the_text_setting_copies_the_drawn_text() {
    let agent = agent_with_message("Some **bold** and `code` text.", WIDTH);
    set_copy_format(CopyFormat::Text);
    assert_eq!(copied(&agent, "bold", "code"), "bold and code");
}

#[test]
fn a_drag_inside_code_copies_the_code_without_backticks() {
    let agent = agent_with_message("Run `cargo build` now.\n\n```sh\nls -la\npwd\n```\n", WIDTH);
    assert_eq!(copied(&agent, "cargo", "build"), "cargo build");
    assert_eq!(copied(&agent, "ls", "pwd"), "ls -la\npwd");
    assert_eq!(
        copied(&agent, "now", "pwd"),
        "now.\n\n```sh\nls -la\npwd\n```"
    );
}

#[test]
fn a_drag_over_wrapped_rows_copies_one_source_line() {
    let agent = agent_with_message("alpha **bravo charlie delta** echo foxtrot golf hotel", 20);
    let lines = &agent.last_scrollback_selection_model.ranges;
    assert!(
        lines.iter().map(|r| r.lines.len()).sum::<usize>() > 1,
        "the paragraph wraps"
    );
    assert_eq!(copied(&agent, "charlie", "echo"), "**charlie delta** echo");
    assert_eq!(
        copied(&agent, "alpha", "hotel"),
        "alpha **bravo charlie delta** echo foxtrot golf hotel"
    );
}

#[test]
fn headings_lists_and_quotes_keep_their_markers() {
    let md =
        "## Title here\n\n- one\n- **two**\n\n> quoted **text** that wraps over a few lines here\n";
    let agent = agent_with_message(md, 20);
    assert_eq!(
        copied(&agent, "Title", "two"),
        "## Title here\n\n- one\n- **two**"
    );
    // A part of a heading is text. The whole heading line is a heading.
    assert_eq!(copied(&agent, "Title", "Title"), "Title");
    assert_eq!(copied(&agent, "Title", "here"), "## Title here");
    // The quote wraps: its first cell to its last cell is the whole source line, marker included.
    assert_eq!(
        copied(&agent, "quoted", "lines here"),
        "> quoted **text** that wraps over a few lines here"
    );
    assert_eq!(copied(&agent, "Title", "lines here"), md.trim_end());
}

#[test]
fn a_link_copies_with_its_url() {
    let agent = agent_with_message("See [the docs](https://example.com/x) now", 80);
    assert_eq!(
        copied(&agent, "the docs", "the docs"),
        "[the docs](https://example.com/x)"
    );
}

#[test]
fn a_linear_drag_over_a_table_copies_the_table_source() {
    let md = "Before\n\n| A | B |\n|---|---|\n| 1 | **2** |\n| 3 | 4 |\n\nAfter";
    let agent = agent_with_message(md, WIDTH);
    assert_eq!(copied(&agent, "Before", "After"), md);
}

/// The grid of the table in the first entry, as the copy path detects it.
fn table_geometry(agent: &AgentView) -> TableGeometry {
    (0..12)
        .find_map(|probe| {
            let found = agent
                .with_entry_output_text_source(0, 0, None, |src| TableGeometry::detect(src, probe))
                .flatten()?;
            // The copy path wants the geometry that a detect at the anchor line gives.
            let anchor = found.row_lines(0).start;
            agent
                .with_entry_output_text_source(0, 0, None, |src| TableGeometry::detect(src, anchor))
                .flatten()
        })
        .expect("the message draws a table")
}

fn hold_table(agent: &mut AgentView) -> TableGeometry {
    let geometry = table_geometry(agent);
    agent.drag_table_geometry = Some(TableSelectionGeometry {
        entry_idx: 0,
        range_id: 0,
        geometry: geometry.clone(),
    });
    geometry
}

#[test]
fn a_rectangle_of_cells_copies_as_a_markdown_table() {
    let md = "| Name | Role | Team |\n|------|:----:|-----:|\n| Alice | **Eng** | `core` |\n| Bob | Ops | infra |\n";
    let mut agent = agent_with_message(md, 60);
    let geometry = hold_table(&mut agent);
    let hit = |row: usize, col: usize| RangeHit {
        entry_idx: 0,
        range_id: 0,
        block_line_idx: geometry.row_lines(row).start,
        col_within_range: geometry.band(col).start + 1,
    };
    let drag = ActiveTextDrag {
        anchor: hit(1, 1),
        head: hit(2, 2),
        kind: SelectionKind::TableGrid {
            anchor: CellRef { row: 1, col: 1 },
            head: CellRef { row: 2, col: 2 },
        },
        anchor_content_width: None,
    };
    let (text, kind) = agent.reconstruct_drag_copy(&drag).expect("the grid copies");
    assert_eq!(
        text,
        "| Role | Team |\n| :---: | ---: |\n| **Eng** | `core` |\n| Ops | infra |"
    );
    assert_eq!(kind, drag.kind);

    set_copy_format(CopyFormat::Text);
    let (text, _) = agent.reconstruct_drag_copy(&drag).expect("the grid copies");
    assert_eq!(text, "Eng\tcore\nOps\tinfra");
}

#[test]
fn a_selection_in_one_cell_copies_the_markdown_of_that_text() {
    let md = "| What | N |\n|------|---|\n| see **bold** and `code` here | 4 |\n";
    let mut agent = agent_with_message(md, 60);
    hold_table(&mut agent);
    let cell_drag = |first: &str, last: &str| ActiveTextDrag {
        kind: SelectionKind::TableCell,
        ..drag(&agent, first, last)
    };
    let copy = |first: &str, last: &str| {
        agent
            .reconstruct_drag_copy(&cell_drag(first, last))
            .expect("the cell copies")
            .0
    };
    assert_eq!(copy("bold", "and"), "**bold** and");
    assert_eq!(copy("see", "here"), "see **bold** and `code` here");
    assert_eq!(copy("code", "code"), "code");
}

#[test]
fn a_cell_that_wraps_copies_the_markdown_across_its_rows() {
    let md = "| What | N |\n|------|---|\n| alpha **bravo charlie delta** echo foxtrot | 4 |\n";
    let mut agent = agent_with_message(md, 26);
    let geometry = hold_table(&mut agent);
    assert!(
        geometry.row_lines(1).len() > 1,
        "the cell wraps at this width"
    );
    let drag = ActiveTextDrag {
        kind: SelectionKind::TableCell,
        ..drag(&agent, "charlie", "echo")
    };
    let (text, _) = agent.reconstruct_drag_copy(&drag).expect("the cell copies");
    assert_eq!(text, "**charlie delta** echo");
}

#[test]
fn click_selections_copy_markdown() {
    let md = "Some **bold** text here.\n\n| A | B |\n|---|---|\n| 1 | **2** |\n";
    let agent = agent_with_message(md, WIDTH);
    // A double-click on a bold word.
    let word = locate(&agent, "bold", (0, 0), false);
    let end = |hit: RangeHit, cols: u16| SelectionEndpoint {
        block_line_idx: hit.block_line_idx,
        col_within_range: hit.col_within_range + cols,
    };
    assert_eq!(
        agent.markdown_for_endpoints(0, 0, end(word, 0), end(word, 3)),
        Some("**bold**".to_string())
    );
    // A triple-click on the line.
    let line = locate(&agent, "Some", (0, 0), false);
    assert_eq!(
        agent.markdown_for_endpoints(0, 0, end(line, 0), end(line, 19)),
        Some("Some **bold** text here.".to_string())
    );
    // A whole cell.
    let geometry = table_geometry(&agent);
    let cell = agent.markdown_copy(0, 0, None, |lines, copy| {
        copy_markdown::cell_markdown(lines, &geometry, CellRef { row: 1, col: 1 }, copy)
    });
    assert_eq!(cell, Some("**2**".to_string()));
    // The whole table: from the top border to the bottom border.
    let table_lines = geometry.line_range();
    let whole = agent.markdown_for_endpoints(
        0,
        0,
        SelectionEndpoint {
            block_line_idx: table_lines.start,
            col_within_range: 0,
        },
        SelectionEndpoint {
            block_line_idx: table_lines.end - 1,
            col_within_range: geometry.band(1).end,
        },
    );
    assert_eq!(
        whole,
        Some("| A | B |\n|---|---|\n| 1 | **2** |".to_string())
    );
}

#[test]
fn a_thinking_block_copies_markdown_from_its_body() {
    let agent = agent_with(
        RenderBlock::thinking("Plan: **do** the `thing` first."),
        WIDTH,
    );
    assert_eq!(copied(&agent, "do", "thing"), "**do** the `thing`");
}

#[test]
fn the_btw_panel_copies_markdown() {
    set_copy_format(CopyFormat::Markdown);
    let mut agent = make_agent();
    agent.btw_state = Some(crate::views::btw_overlay::BtwOverlayState::done(
        "q".to_string(),
        "Some **bold** and `code` text.".to_string(),
    ));
    let line = agent
        .with_btw_output(0, Some(WIDTH), |src, _, _| src(0))
        .flatten()
        .expect("the panel draws the answer");
    let col = |needle: &str| str_display_cells(line.split(needle).next().unwrap_or("")) as u16;
    let anchor = RangeHit {
        entry_idx: BTW_OVERLAY_ENTRY_IDX,
        range_id: 0,
        block_line_idx: 0,
        col_within_range: col("bold"),
    };
    let drag = ActiveTextDrag {
        anchor,
        head: RangeHit {
            col_within_range: col("code") + 3,
            ..anchor
        },
        kind: SelectionKind::Linear,
        anchor_content_width: Some(WIDTH),
    };
    let (text, _) = agent
        .reconstruct_drag_copy(&drag)
        .expect("the panel copies");
    assert_eq!(text, "**bold** and `code`");
}

#[test]
fn a_block_drag_copies_the_markdown_source_of_a_message() {
    let md = "## Title\n\nSome **bold** text.\n\n| A | B |\n|---|---|\n| 1 | 2 |";
    let agent = agent_with_message(md, WIDTH);
    let entry = agent.scrollback.entry(0).expect("the block is entry 0");
    let ctx = entry.context(WIDTH, agent.scrollback.appearance(), None);
    assert_eq!(
        entry.block.markdown_source_in_state(&ctx),
        Some(md.to_string())
    );
    let raw = crate::scrollback::types::BlockContext { raw: true, ..ctx };
    assert_eq!(entry.block.markdown_source_in_state(&raw), None);
}
