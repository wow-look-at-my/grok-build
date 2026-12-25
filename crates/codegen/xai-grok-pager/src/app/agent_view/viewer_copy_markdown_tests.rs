//! Copy as Markdown in the block viewer, from mouse events on the viewer to the copied text.

use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::agent_view::AgentView;
use crate::app::agent_view::test_fixtures::make_agent;
use crate::appearance::CopyFormat;
use crate::appearance::cache::set_copy_format;
use crate::scrollback::block::RenderBlock;
use crate::views::block_viewer::BlockViewerPane;

/// An agent with a block viewer open on a message. No line of the message wraps at this width.
fn agent_with_viewer(markdown: &str) -> AgentView {
    set_copy_format(CopyFormat::Markdown);
    let mut agent = make_agent();
    let id = agent
        .scrollback
        .push_block(RenderBlock::agent_message(markdown));
    let mut viewer = {
        let entry = agent.scrollback.get_by_id(id).expect("the entry exists");
        BlockViewerPane::for_markdown(id, entry).expect("a Markdown viewer")
    };
    viewer.prepare_for_test(Rect::new(0, 0, 80, 24));
    agent.block_viewer = Some(viewer);
    agent
}

/// The viewer cell `(col, row)` of the first character of `needle`, or of its last one.
fn cell(agent: &AgentView, needle: &str, last: bool) -> (u16, u16) {
    let viewer = agent.block_viewer.as_ref().expect("the viewer is open");
    let entry = agent
        .scrollback
        .get_by_id(viewer.entry_id)
        .expect("the entry exists");
    let lines = entry
        .block
        .viewer_markdown_content()
        .expect("the block has Markdown")
        .pre_wrap_lines();
    for (row, line) in lines.iter().enumerate() {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        let Some(at) = text.find(needle) else {
            continue;
        };
        let before = text.get(..at).unwrap_or_default();
        let mut col = crate::scrollback::types::str_display_cells(before);
        if last {
            col += crate::scrollback::types::str_display_cells(needle) - 1;
        }
        return (col as u16, row as u16);
    }
    panic!("{needle:?} is not drawn");
}

fn press(agent: &mut AgentView, kind: MouseEventKind, at: (u16, u16)) {
    let viewer = agent.block_viewer.as_mut().expect("the viewer is open");
    viewer.handle_mouse(kind, at.0, at.1);
}

/// What a drag from the first cell of `first` to the last cell of `last` copies.
fn drag_copy(agent: &mut AgentView, first: &str, last: &str) -> String {
    let from = cell(agent, first, false);
    let to = cell(agent, last, true);
    press(agent, MouseEventKind::Down(MouseButton::Left), from);
    press(agent, MouseEventKind::Drag(MouseButton::Left), to);
    press(agent, MouseEventKind::Up(MouseButton::Left), to);
    agent
        .take_block_viewer_drag_copy()
        .expect("the drag copies text")
}

/// What `clicks` clicks on the first cell of `needle` copy.
fn click_copy(agent: &mut AgentView, needle: &str, clicks: usize) -> String {
    let at = cell(agent, needle, false);
    for _ in 0..clicks {
        press(agent, MouseEventKind::Down(MouseButton::Left), at);
        press(agent, MouseEventKind::Up(MouseButton::Left), at);
    }
    agent
        .take_block_viewer_drag_copy()
        .expect("the clicks copy text")
}

#[test]
fn a_viewer_drag_over_inline_formatting_copies_the_markdown() {
    let mut agent = agent_with_viewer("Some **bold** and `code` and *it* text.");
    assert_eq!(
        drag_copy(&mut agent, "bold", "it"),
        "**bold** and `code` and *it*"
    );
}

#[test]
fn the_text_setting_copies_the_drawn_text_in_the_viewer() {
    let mut agent = agent_with_viewer("Some **bold** and `code` text.");
    set_copy_format(CopyFormat::Text);
    assert_eq!(drag_copy(&mut agent, "bold", "code"), "bold and code");
}

#[test]
fn a_viewer_drag_over_whole_lines_keeps_the_line_markers() {
    let mut agent = agent_with_viewer("## Title here\n\n> quoted **words**\n\nlast line");
    assert_eq!(
        drag_copy(&mut agent, "Title", "words"),
        "## Title here\n\n> quoted **words**"
    );
}

#[test]
fn a_viewer_drag_over_table_rows_copies_the_table_source() {
    let mut agent =
        agent_with_viewer("| Name | Value |\n| --- | --- |\n| one | **two** |\n| three | four |");
    assert_eq!(
        drag_copy(&mut agent, "one", "four"),
        "| Name | Value |\n| --- | --- |\n| one | **two** |\n| three | four |"
    );
}

#[test]
fn viewer_click_selections_copy_markdown() {
    let mut agent = agent_with_viewer("first **bold** word\nsecond line\n\nother paragraph");
    assert_eq!(click_copy(&mut agent, "bold", 2), "**bold**");
    // A different cell starts a new click count.
    assert_eq!(
        click_copy(&mut agent, "second", 3),
        "first **bold** word\nsecond line"
    );
}

#[test]
fn a_viewer_drag_in_raw_mode_copies_the_drawn_source() {
    let mut agent = agent_with_viewer("Some **bold** text.");
    let id = agent.block_viewer.as_ref().expect("viewer").entry_id;
    agent
        .scrollback
        .get_by_id_mut(id)
        .expect("the entry exists")
        .toggle_raw();
    let viewer = agent.block_viewer.as_mut().expect("viewer");
    let entry = agent.scrollback.get_by_id(id).expect("the entry exists");
    viewer.rebuild_items(entry);
    viewer.prepare_for_test(Rect::new(0, 0, 80, 24));
    assert_eq!(drag_copy(&mut agent, "**bold", "text"), "**bold** text");
}
