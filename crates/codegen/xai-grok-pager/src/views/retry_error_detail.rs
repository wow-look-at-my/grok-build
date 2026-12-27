//! Retry error popup: the whole text of the error that a retry row reports.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::render::SafeBuf;
use crate::theme::Theme;
use crate::views::goal_detail::strip_control_chars;

/// The popup keeps its own copy, so it stays readable after the retry ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryErrorDetail {
    pub text: String,
    pub scroll: u16,
}

/// The borders, the footer hint and the blank row above it.
const CHROME_ROWS: u16 = 4;

/// The borders and one column of padding a side.
const CHROME_COLS: u16 = 4;

impl RetryErrorDetail {
    pub fn new(text: &str) -> Self {
        Self {
            text: strip_control_chars(text, true),
            scroll: 0,
        }
    }

    fn lines(&self, area: Rect) -> Vec<String> {
        let width = area.width.saturating_sub(CHROME_COLS).max(1);
        textwrap::wrap(&self.text, width as usize)
            .into_iter()
            .map(|line| line.into_owned())
            .collect()
    }

    /// The centered rect the popup takes on `screen`.
    pub fn area(&self, screen: Rect) -> Rect {
        let width = screen.width.saturating_sub(4).min(120);
        let rows = self.lines(Rect { width, ..screen }).len();
        let height = u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_add(CHROME_ROWS)
            .min(screen.height.saturating_sub(2));
        Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        )
    }

    /// Draw the popup and return the rect of its close button.
    pub fn render(&mut self, buf: &mut Buffer, area: Rect, close_hovered: bool) -> Option<Rect> {
        if area.width < 20 || area.height <= CHROME_ROWS {
            return None;
        }
        let theme = Theme::current();
        let base = Style::default().bg(theme.bg_base);
        Clear.render(area, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(base.fg(theme.gray))
            .title(Span::styled(
                " Why the request is retried ",
                base.fg(theme.accent_error).add_modifier(Modifier::BOLD),
            ))
            .style(base);
        let inner = block.inner(area);
        block.render(area, buf);

        let close = format!("[{}]", crate::glyphs::ballot_x());
        let close_width = close.width() as u16;
        let close_rect = Rect::new(area.right() - close_width - 1, area.y, close_width, 1);
        let close_color = if close_hovered {
            theme.text_primary
        } else {
            theme.gray
        };
        buf.set_span_safe(
            close_rect.x,
            close_rect.y,
            &Span::styled(close, base.fg(close_color)),
            close_width,
        );

        let lines = self.lines(area);
        let rows = area.height - CHROME_ROWS;
        let max_scroll = u16::try_from(lines.len())
            .unwrap_or(u16::MAX)
            .saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        let (x, width) = (inner.x + 1, area.width - CHROME_COLS);
        let shown = lines.into_iter().skip(self.scroll as usize);
        for (y, line) in (inner.y..inner.y + rows).zip(shown) {
            let span = Span::styled(line, base.fg(theme.text_primary));
            buf.set_span_safe(x, y, &span, width);
        }
        let hint = if max_scroll > 0 {
            "Esc close · ↑/↓ scroll"
        } else {
            "Esc close"
        };
        buf.set_span_safe(
            x,
            inner.bottom() - 1,
            &Span::styled(hint, base.fg(theme.gray_dim)),
            width,
        );
        Some(close_rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_text(detail: &mut RetryErrorDetail, screen: Rect) -> String {
        let mut buf = Buffer::empty(screen);
        let area = detail.area(screen);
        assert!(detail.render(&mut buf, area, false).is_some());
        (0..screen.height)
            .map(|y| {
                (0..screen.width)
                    .filter_map(|x| buf.cell((x, y)).map(|cell| cell.symbol()))
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn a_long_error_scrolls_to_its_last_line() {
        let text = (1..=100)
            .map(|n| format!("line {n} of the trace"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut detail = RetryErrorDetail::new(&text);
        let screen = Rect::new(0, 0, 80, 24);
        let top = screen_text(&mut detail, screen);
        assert!(top.contains("line 1 of the trace"), "{top}");
        assert!(top.contains("scroll"), "{top}");

        detail.scroll = u16::MAX;
        let bottom = screen_text(&mut detail, screen);
        assert!(bottom.contains("line 100 of the trace"), "{bottom}");
        assert!(detail.scroll < 100, "the scroll stops at the end");
    }
}
