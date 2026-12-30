//! Glyphs that a terminal can draw wider than the layout counts.

use ratatui::buffer::{Buffer, Cell};
use unicode_width::UnicodeWidthStr as _;

/// Code points that the linked width tables count as narrow and later Unicode versions count as wide.
/// A terminal with the later tables moves its cursor too far, and the cell written next lands a column late.
const WIDENED: &[std::ops::RangeInclusive<u32>] = &[
    0x2630..=0x2637,
    0x268A..=0x268F,
    0x31E4..=0x31E5,
    0x4DC0..=0x4DFF,
    0x16FF2..=0x16FF6,
    0x187F8..=0x187FF,
    0x18CFF..=0x18CFF,
    0x18D09..=0x18D1E,
    0x18D80..=0x18DF2,
    0x1D300..=0x1D356,
    0x1D360..=0x1D376,
    0x1F6D8..=0x1F6D8,
    0x1FA89..=0x1FA8A,
    0x1FA8E..=0x1FA8F,
    0x1FABE..=0x1FABE,
    0x1FAC6..=0x1FAC6,
    0x1FAC8..=0x1FAC8,
    0x1FACD..=0x1FACD,
    0x1FADC..=0x1FADC,
    0x1FADF..=0x1FADF,
    0x1FAE9..=0x1FAEA,
    0x1FAEF..=0x1FAEF,
];

/// Whether a terminal can give this cell more columns than the layout does.
pub(crate) fn is_disputed(cell: &Cell) -> bool {
    let symbol = cell.symbol();
    if symbol.is_ascii() || symbol.width() != 1 {
        return false;
    }
    symbol
        .chars()
        .any(|c| WIDENED.iter().any(|range| range.contains(&u32::from(c))))
}

/// Orders one frame's cell updates so that the terminal shows the same row for both widths of a disputed glyph.
///
/// The cell after the glyph goes first and the glyph goes second. A wide glyph then covers that cell, and a narrow
/// one leaves it as written. The backend moves the cursor for each update that does not follow the last one, so the
/// update after the glyph gets its own position.
pub(crate) fn order_for_disputed_widths<'a>(
    updates: Vec<(u16, u16, &'a Cell)>,
    next: &'a Buffer,
) -> Vec<(u16, u16, &'a Cell)> {
    let touches_disputed = |&(x, y, cell): &(u16, u16, &Cell)| {
        is_disputed(cell) || left_neighbour(next, x, y).is_some_and(is_disputed)
    };
    if !updates.iter().any(touches_disputed) {
        return updates;
    }
    let mut ordered = Vec::with_capacity(updates.len() + 1);
    let mut rest = updates.into_iter().peekable();
    while let Some((x, y, cell)) = rest.next() {
        if is_disputed(cell) {
            if let Some(after) =
                rest.next_if(|&(nx, ny, _)| ny == y && x.checked_add(1) == Some(nx))
            {
                ordered.push(after);
            }
            ordered.push((x, y, cell));
            continue;
        }
        ordered.push((x, y, cell));
        // A write to the cell after an unchanged wide glyph erases the glyph, so the glyph goes again.
        if let Some(glyph) = left_neighbour(next, x, y).filter(|glyph| is_disputed(glyph)) {
            ordered.push((x - 1, y, glyph));
        }
    }
    ordered
}

fn left_neighbour(buffer: &Buffer, x: u16, y: u16) -> Option<&Cell> {
    let left = x.checked_sub(1)?;
    if left < buffer.area.x {
        return None;
    }
    buffer.cell((left, y))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use ratatui::backend::{Backend, WindowSize};
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::{Position, Rect, Size};
    use ratatui::style::{Modifier, Style};
    use ratatui::{TerminalOptions, Viewport};

    use super::{is_disputed, order_for_disputed_widths};
    use crate::{LinkSpan, Terminal};

    const WIDTH: u16 = 10;
    const REST: &str = "\u{2039} 2/2 \u{203A}";
    const HOVERED: &str = "\u{2039}  \u{2630}  \u{203A}";
    const MIDDLE: std::ops::Range<u16> = 1..6;
    const NEXT: std::ops::Range<u16> = 6..7;
    const NONE: std::ops::Range<u16> = 0..0;

    #[derive(Clone, PartialEq)]
    enum Shown {
        Narrow(String),
        WideHead(String),
        WideTail,
    }

    /// One terminal row. It gives a disputed glyph `glyph_columns` columns and every other symbol one.
    struct ModelTerminal {
        row: Vec<Shown>,
        glyph_columns: u16,
    }

    impl ModelTerminal {
        fn new(glyph_columns: u16) -> Self {
            Self {
                row: vec![Shown::Narrow(" ".into()); usize::from(WIDTH)],
                glyph_columns,
            }
        }

        fn blank(&mut self, column: usize) {
            if let Some(shown) = self.row.get_mut(column) {
                *shown = Shown::Narrow(" ".into());
            }
        }

        /// A write over one half of a wide glyph erases the other half.
        fn put(&mut self, column: usize, symbol: &str, columns: u16) {
            for covered in column..column + usize::from(columns) {
                match self.row.get(covered) {
                    Some(Shown::WideHead(_)) => self.blank(covered + 1),
                    Some(Shown::WideTail) => self.blank(covered.saturating_sub(1)),
                    _ => {}
                }
            }
            let head = if columns > 1 {
                self.blank(column + 1);
                if let Some(tail) = self.row.get_mut(column + 1) {
                    *tail = Shown::WideTail;
                }
                Shown::WideHead(symbol.into())
            } else {
                Shown::Narrow(symbol.into())
            };
            if let Some(shown) = self.row.get_mut(column) {
                *shown = head;
            }
        }

        /// The row as text. The second column of a wide glyph reads as a space, so a character index is a column.
        fn text(&self) -> String {
            self.row
                .iter()
                .map(|shown| match shown {
                    Shown::Narrow(symbol) | Shown::WideHead(symbol) => symbol.as_str(),
                    Shown::WideTail => " ",
                })
                .collect()
        }
    }

    impl Write for ModelTerminal {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Backend for ModelTerminal {
        /// Like the crossterm backend: the cursor moves to a cell unless that cell follows the last one written.
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            let mut cursor = 0u16;
            let mut last: Option<u16> = None;
            for (x, _y, cell) in content {
                if last.and_then(|last| last.checked_add(1)) != Some(x) {
                    cursor = x;
                }
                last = Some(x);
                let columns = if is_disputed(cell) {
                    self.glyph_columns
                } else {
                    1
                };
                self.put(usize::from(cursor), cell.symbol(), columns);
                cursor += columns;
            }
            Ok(())
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn get_cursor_position(&mut self) -> io::Result<Position> {
            Ok(Position::ORIGIN)
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, _position: P) -> io::Result<()> {
            Ok(())
        }
        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn clear_region(&mut self, _clear_type: ratatui::backend::ClearType) -> io::Result<()> {
            Ok(())
        }
        fn append_lines(&mut self, _n: u16) -> io::Result<()> {
            Ok(())
        }
        fn size(&self) -> io::Result<Size> {
            Ok(Size::new(WIDTH, 1))
        }
        fn window_size(&mut self) -> io::Result<WindowSize> {
            Ok(WindowSize {
                columns_rows: Size::new(WIDTH, 1),
                pixels: Size::new(0, 0),
            })
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn terminal(glyph_columns: u16) -> Terminal<ModelTerminal> {
        Terminal::with_options(
            ModelTerminal::new(glyph_columns),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, WIDTH, 1)),
            },
        )
        .unwrap()
    }

    /// Writes `text` from one column with the `hot` part of it bold, the way a hover restyles a part of the switcher.
    fn write_switcher(buffer: &mut Buffer, text: &str, hot: &std::ops::Range<u16>) {
        buffer.set_string(1, 0, text, Style::default());
        buffer.set_style(
            Rect::new(1 + hot.start, 0, hot.end - hot.start, 1),
            Style::default().add_modifier(Modifier::BOLD),
        );
    }

    /// Draws one frame through the terminal and returns the row the model terminal shows.
    fn frame(
        t: &mut Terminal<ModelTerminal>,
        text: &str,
        hot: std::ops::Range<u16>,
        links: &[LinkSpan],
    ) -> String {
        {
            let mut frame = t.get_frame();
            write_switcher(frame.buffer_mut(), text, &hot);
        }
        t.set_frame_links(links);
        t.flush_with_links().unwrap();
        t.swap_buffers();
        t.backend().text()
    }

    fn padded(text: &str) -> String {
        format!(" {text}  ")
    }

    #[test]
    fn only_a_code_point_with_two_widths_is_disputed() {
        let cell = |symbol: &str| {
            let mut cell = Cell::default();
            cell.set_symbol(symbol);
            cell
        };
        assert!(is_disputed(&cell("\u{2630}")));
        for symbol in ["a", " ", "\u{203A}", "\u{2502}", "\u{4E2D}"] {
            assert!(!is_disputed(&cell(symbol)), "{symbol:?}");
        }
    }

    #[test]
    fn cell_order_strands_the_chevron_after_a_wide_glyph() {
        let buffer = |text: &str, hot: std::ops::Range<u16>| {
            let mut buffer = Buffer::empty(Rect::new(0, 0, WIDTH, 1));
            write_switcher(&mut buffer, text, &hot);
            buffer
        };
        let frames = [
            buffer(REST, NONE),
            buffer(REST, NEXT),
            buffer(HOVERED, MIDDLE),
            buffer(REST, NONE),
            buffer(REST, NEXT),
        ];
        let mut model = ModelTerminal::new(2);
        let mut previous = Buffer::empty(Rect::new(0, 0, WIDTH, 1));
        let mut shown = Vec::new();
        for next in &frames {
            model.draw(previous.diff(next).into_iter()).unwrap();
            shown.push(model.text());
            previous = next.clone();
        }
        assert_eq!(
            shown.get(3).map(String::as_str),
            Some(" \u{2039} 2/2  \u{203A} ")
        );
        assert_eq!(
            shown.get(4).map(String::as_str),
            Some(" \u{2039} 2/2 \u{203A}\u{203A} ")
        );
    }

    /// The pointer goes from the chevron to the middle and away. Both terminals show the frame as drawn.
    #[test]
    fn a_hover_from_the_chevron_keeps_the_chevron_in_place() {
        for glyph_columns in [1, 2] {
            let mut t = terminal(glyph_columns);
            let steps = [
                (REST, NONE),
                (REST, NEXT),
                (HOVERED, MIDDLE),
                (REST, NONE),
                (REST, NEXT),
                (REST, NONE),
            ];
            for (step, (text, hot)) in steps.into_iter().enumerate() {
                assert_eq!(
                    frame(&mut t, text, hot, &[]),
                    padded(text),
                    "step {step}, the glyph takes {glyph_columns} columns"
                );
            }
        }
    }

    /// The switcher is new on screen while the pointer is over its middle.
    #[test]
    fn a_first_draw_under_the_pointer_keeps_the_chevron_in_place() {
        for glyph_columns in [1, 2] {
            let mut t = terminal(glyph_columns);
            for (text, hot) in [(HOVERED, MIDDLE), (REST, NONE)] {
                assert_eq!(
                    frame(&mut t, text, hot, &[]),
                    padded(text),
                    "the glyph takes {glyph_columns} columns"
                );
            }
        }
    }

    #[test]
    fn a_link_over_the_switcher_keeps_the_chevron_in_place() {
        let link = LinkSpan {
            row: 0,
            col_start: 1,
            col_end: 8,
            url: "https://example.invalid".into(),
            id: None,
        };
        for glyph_columns in [1, 2] {
            let mut t = terminal(glyph_columns);
            let links = std::slice::from_ref(&link);
            for (text, hot) in [(REST, NEXT), (HOVERED, MIDDLE), (REST, NONE)] {
                assert_eq!(
                    frame(&mut t, text, hot, links),
                    padded(text),
                    "the glyph takes {glyph_columns} columns"
                );
            }
        }
    }

    /// A change to the cell after an unchanged glyph writes the glyph again, so a wide glyph stays on screen.
    #[test]
    fn a_write_after_an_unchanged_glyph_keeps_the_glyph() {
        let glyph_then = |after: &str| {
            let mut buffer = Buffer::empty(Rect::new(0, 0, WIDTH, 1));
            buffer.set_string(1, 0, format!("\u{2630}{after}a"), Style::default());
            buffer
        };
        for (glyph_columns, expected) in [(1, " \u{2630}xa"), (2, " \u{2630} a")] {
            let mut model = ModelTerminal::new(glyph_columns);
            let mut previous = Buffer::empty(Rect::new(0, 0, WIDTH, 1));
            for next in [glyph_then(" "), glyph_then("x")] {
                let updates = order_for_disputed_widths(previous.diff(&next), &next);
                model.draw(updates.into_iter()).unwrap();
                previous = next;
            }
            assert!(
                model.text().starts_with(expected),
                "{:?}, the glyph takes {glyph_columns} columns",
                model.text()
            );
        }
    }
}
