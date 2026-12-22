//! A tooltip: what a control says when the pointer rests on it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEventKind, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use xai_ratatui_inline::LinkSpan;

use crate::render::SafeBuf;
use crate::theme::Theme;

/// How long the pointer rests on a control before its tooltip shows.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(400);

/// The longest line of a tooltip, in cells. A longer text wraps.
const TOOLTIP_WIDTH: usize = 48;

/// What a control is, so the tooltip can look its content up when it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TooltipSource {
    /// The model with this catalog id.
    Model(String),
    /// The model with this id or display name. It must name exactly one model.
    ModelNamed(String),
    /// This text.
    Text(String),
}

/// The content of a tooltip: a title and rows of `label value`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TooltipCard {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    rect: Rect,
    source: TooltipSource,
    /// What the control drew. A popup that draws over it changes this.
    text: String,
}

thread_local! {
    /// The targets of the frame that is being drawn, bottom first.
    static FRAME: RefCell<Vec<Target>> = const { RefCell::new(Vec::new()) };
}

fn text_in(buf: &Buffer, rect: Rect) -> String {
    rect.positions()
        .filter_map(|pos| buf.cell(pos))
        .map(|cell| cell.symbol())
        .collect()
}

/// Give the control at `rect` a tooltip for this frame. Call it after the control is drawn.
pub fn register(buf: &Buffer, rect: Rect, source: TooltipSource) {
    let rect = rect.intersection(buf.area);
    if rect.is_empty() {
        return;
    }
    let text = text_in(buf, rect);
    FRAME.with_borrow_mut(|frame| frame.push(Target { rect, source, text }));
}

/// Give the first occurrence of `needle` in `row` a tooltip. For a renderer that
/// draws the control as part of a longer line. Nothing happens when it is not there.
pub fn register_text(buf: &Buffer, row: Rect, needle: &str, source: TooltipSource) {
    if needle.is_empty() {
        return;
    }
    let row = Rect { height: 1, ..row }.intersection(buf.area);
    for x in row.left()..row.right() {
        let mut rest = needle;
        let mut end = x;
        while !rest.is_empty() && end < row.right() {
            let Some(cell) = buf.cell(Position::new(end, row.y)) else {
                break;
            };
            let Some(next) = rest
                .strip_prefix(cell.symbol())
                .filter(|_| !cell.symbol().is_empty())
            else {
                break;
            };
            rest = next;
            end += u16::try_from(cell.symbol().width()).unwrap_or(1).max(1);
        }
        if rest.is_empty() {
            register(buf, Rect::new(x, row.y, end - x, 1), source);
            return;
        }
    }
}

/// Give each list row a tooltip for the model it names. `rows` holds each
/// visible row with its model id, if it names one.
pub fn register_model_rows<'a>(
    buf: &Buffer,
    rows: impl IntoIterator<Item = (Rect, Option<&'a str>)>,
) {
    for (rect, id) in rows {
        if let Some(id) = id {
            register(buf, rect, TooltipSource::Model(id.to_owned()));
        }
    }
}

/// Hide every target registered so far that `rect` touches. A popup calls it for its area.
pub fn cover(rect: Rect) {
    FRAME.with_borrow_mut(|frame| frame.retain(|target| !target.rect.intersects(rect)));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    target: Target,
    x: u16,
    card: TooltipCard,
}

/// What the app knows about the pointer and the tooltip between frames.
#[derive(Debug, Default)]
pub struct Tooltip {
    /// The cell the pointer rests on. `None` after any other input.
    rest: Option<(u16, u16)>,
    /// When the wait began. `None` when nothing waits.
    since: Option<Instant>,
    targets: Vec<Target>,
    shown: Option<Shown>,
}

impl Tooltip {
    /// Note one input. Any key or pointer input takes the tooltip away and starts
    /// the wait again. The answer is whether a tooltip went away.
    pub fn observe(&mut self, event: &Event, now: Instant) -> bool {
        match event {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved => {
                let at = (mouse.column, mouse.row);
                if self.rest == Some(at) {
                    return false;
                }
                self.rest = Some(at);
                self.since = Some(now);
            }
            Event::Key(key) if key.kind == KeyEventKind::Release => return false,
            Event::FocusGained => return false,
            Event::Key(_)
            | Event::Mouse(_)
            | Event::Paste(_)
            | Event::FocusLost
            | Event::Resize(_, _) => {
                self.rest = None;
                self.since = None;
            }
        }
        self.shown.take().is_some()
    }

    /// The control on top at the resting pointer.
    fn target(&self) -> Option<&Target> {
        let at = Position::from(self.rest?);
        self.targets
            .iter()
            .rev()
            .find(|target| target.rect.contains(at))
    }

    /// Whether the app must wake up later to show a tooltip.
    pub fn is_waiting(&self) -> bool {
        self.since.is_some() && self.shown.is_none() && self.target().is_some()
    }

    /// The source to build a card for, when the wait is over.
    pub fn due(&self, now: Instant) -> Option<TooltipSource> {
        let rested = now.saturating_duration_since(self.since?) >= TOOLTIP_DELAY;
        (rested && self.is_waiting())
            .then(|| self.target().map(|target| target.source.clone()))
            .flatten()
    }

    /// End the wait with `card`. `None` is a control that has nothing to say, and
    /// the wait does not start again until the pointer moves. The answer is
    /// whether a tooltip came up.
    pub fn show(&mut self, card: Option<TooltipCard>) -> bool {
        self.since = None;
        let shown = match (card, self.rest, self.target()) {
            (Some(card), Some((x, _)), Some(target)) => Some(Shown {
                target: target.clone(),
                x,
                card,
            }),
            _ => None,
        };
        self.shown = shown;
        self.shown.is_some()
    }

    /// Take the targets of the drawn frame, and paint the tooltip over it. The
    /// tooltip goes away when its control moved, changed or is covered.
    pub fn end_frame(&mut self, buf: &mut Buffer) {
        self.targets = FRAME.with_borrow_mut(std::mem::take);
        self.targets
            .retain(|target| text_in(buf, target.rect) == target.text);
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| self.target() != Some(&shown.target))
        {
            self.shown = None;
        }
        if let Some(shown) = &self.shown {
            paint(buf, shown, &Theme::current());
        }
    }

    /// The card on screen.
    #[cfg(test)]
    pub fn card(&self) -> Option<&TooltipCard> {
        self.shown.as_ref().map(|shown| &shown.card)
    }
}

/// Wrap a frame's draw function: `draw` runs first, then the tooltip goes on top.
pub fn over_frame<'t, R>(
    tooltip: &'t mut Tooltip,
    draw: impl FnOnce(&mut ratatui::Frame<'_>, &mut Vec<LinkSpan>) -> R + 't,
) -> impl FnOnce(&mut ratatui::Frame<'_>, &mut Vec<LinkSpan>) -> R + 't
where
    R: 't,
{
    move |frame, links| {
        FRAME.with_borrow_mut(Vec::clear);
        let drawn = draw(frame, links);
        tooltip.end_frame(frame.buffer_mut());
        drawn
    }
}

/// Break `text` into lines of at most `width` cells, at a space where one fits.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let gap = usize::from(!line.is_empty());
            if line.width() + gap + word.width() <= width {
                if gap == 1 {
                    line.push(' ');
                }
                line.push_str(word);
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            for ch in word.chars() {
                if line.width() + ch.width().unwrap_or(0) > width {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(ch);
            }
        }
        lines.push(line);
    }
    lines
}

fn card_lines(card: &TooltipCard, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let title_style = Style::default()
        .fg(theme.text_primary)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(theme.gray);
    let value_style = Style::default().fg(theme.text_primary);
    let mut lines: Vec<Line<'static>> = wrap(&card.title, width)
        .into_iter()
        .map(|line| Line::from(Span::styled(line, title_style)))
        .collect();
    let label_w = card
        .rows
        .iter()
        .map(|(label, _)| label.width() + 2)
        .max()
        .unwrap_or(0);
    for (label, value) in &card.rows {
        for (i, part) in wrap(value, width.saturating_sub(label_w))
            .into_iter()
            .enumerate()
        {
            let label = if i == 0 { label.as_str() } else { "" };
            let pad = " ".repeat(label_w.saturating_sub(label.width()));
            lines.push(Line::from(vec![
                Span::styled(format!("{label}{pad}"), label_style),
                Span::styled(part, value_style),
            ]));
        }
    }
    lines
}

/// Where a tooltip of `width` by `height` goes: under `target`, or over it when
/// there is no room. It never leaves `screen`.
fn place(screen: Rect, target: Rect, x: u16, width: u16, height: u16) -> Rect {
    let width = width.min(screen.width);
    let below = screen.bottom().saturating_sub(target.bottom());
    let above = target.y.saturating_sub(screen.y);
    let (y, height) = if height <= below || below >= above {
        (target.bottom(), height.min(below))
    } else {
        let height = height.min(above);
        (target.y - height, height)
    };
    let x = x.min(screen.right() - width).max(screen.x);
    Rect::new(x, y, width, height)
}

fn paint(buf: &mut Buffer, shown: &Shown, theme: &Theme) {
    let screen = buf.area;
    if screen.width < 4 || screen.height < 2 {
        return;
    }
    let room = usize::from(screen.width) - 2;
    let lines = card_lines(&shown.card, TOOLTIP_WIDTH.min(room), theme);
    let width = lines.iter().map(Line::width).max().unwrap_or(0) + 2;
    let area = place(
        screen,
        shown.target.rect,
        shown.x,
        u16::try_from(width).unwrap_or(u16::MAX),
        u16::try_from(lines.len()).unwrap_or(u16::MAX),
    );
    ratatui::widgets::Widget::render(ratatui::widgets::Clear, area, buf);
    let mut base = Style::default().fg(theme.text_primary).bg(theme.bg_visual);
    if theme.is_bandless() {
        base = base.add_modifier(Modifier::REVERSED);
    }
    buf.set_style(area, base);
    for (y, line) in (area.y..area.bottom()).zip(&lines) {
        buf.set_line_safe(area.x + 1, y, line, area.width.saturating_sub(2));
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};

    use super::*;

    fn moved(x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn card() -> TooltipCard {
        TooltipCard {
            title: "Title".into(),
            rows: vec![("cost".into(), "$1.20 in".into())],
        }
    }

    fn screen() -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 6));
        buf.set_string(2, 1, "opus", Style::default());
        buf
    }

    /// Draw one frame with a target on `opus`, and `then` on top.
    fn frame(tooltip: &mut Tooltip, then: impl FnOnce(&mut Buffer)) -> Buffer {
        let mut buf = screen();
        register(
            &buf,
            Rect::new(2, 1, 4, 1),
            TooltipSource::Text("opus".into()),
        );
        then(&mut buf);
        tooltip.end_frame(&mut buf);
        buf
    }

    fn shown_tooltip(start: Instant) -> Tooltip {
        let mut tooltip = Tooltip::default();
        frame(&mut tooltip, |_| {});
        tooltip.observe(&moved(3, 1), start);
        assert!(tooltip.show(Some(card())));
        tooltip
    }

    #[test]
    fn a_rest_on_a_control_shows_its_tooltip_after_the_delay() {
        let start = Instant::now();
        let mut tooltip = Tooltip::default();
        frame(&mut tooltip, |_| {});
        assert!(!tooltip.observe(&moved(3, 1), start));
        assert!(tooltip.is_waiting());
        assert_eq!(tooltip.due(start + TOOLTIP_DELAY / 2), None);
        assert_eq!(
            tooltip.due(start + TOOLTIP_DELAY),
            Some(TooltipSource::Text("opus".into()))
        );
        assert!(tooltip.show(Some(card())));
        assert!(!tooltip.is_waiting(), "a shown tooltip needs no more ticks");
        let buf = frame(&mut tooltip, |_| {});
        assert_eq!(text_in(&buf, Rect::new(3, 2, 7, 1)), " Title ");
        assert_eq!(text_in(&buf, Rect::new(2, 1, 4, 1)), "opus");
    }

    #[test]
    fn a_rest_beside_every_control_waits_for_nothing() {
        let start = Instant::now();
        let mut tooltip = Tooltip::default();
        frame(&mut tooltip, |_| {});
        tooltip.observe(&moved(20, 4), start);
        assert!(!tooltip.is_waiting());
        assert_eq!(tooltip.due(start + TOOLTIP_DELAY * 2), None);
    }

    #[test]
    fn a_control_with_nothing_to_say_stops_the_wait() {
        let mut tooltip = Tooltip::default();
        frame(&mut tooltip, |_| {});
        tooltip.observe(&moved(3, 1), Instant::now());
        assert!(!tooltip.show(None));
        assert!(!tooltip.is_waiting());
    }

    #[test]
    fn any_input_takes_the_tooltip_away() {
        let start = Instant::now();
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        for input in [key, moved(4, 1), Event::Paste("x".into())] {
            let mut tooltip = shown_tooltip(start);
            assert!(tooltip.observe(&input, start), "{input:?}");
            assert_eq!(tooltip.card(), None);
        }
        let mut tooltip = shown_tooltip(start);
        assert!(
            !tooltip.observe(&moved(3, 1), start),
            "a report of the same cell is no movement"
        );
        assert!(tooltip.card().is_some());
    }

    #[test]
    fn a_covered_or_changed_control_has_no_tooltip() {
        let start = Instant::now();
        let mut covered = shown_tooltip(start);
        frame(&mut covered, |_| cover(Rect::new(0, 0, 10, 3)));
        assert_eq!(covered.card(), None);

        let mut drawn_over = shown_tooltip(start);
        frame(&mut drawn_over, |buf| {
            buf.set_string(3, 1, "##", Style::default());
        });
        assert_eq!(drawn_over.card(), None);
    }

    #[test]
    fn the_control_on_top_wins() {
        let mut tooltip = Tooltip::default();
        frame(&mut tooltip, |buf| {
            register(
                buf,
                Rect::new(2, 1, 4, 1),
                TooltipSource::Text("top".into()),
            );
        });
        let start = Instant::now();
        tooltip.observe(&moved(3, 1), start);
        assert_eq!(
            tooltip.due(start + TOOLTIP_DELAY),
            Some(TooltipSource::Text("top".into()))
        );
    }

    #[test]
    fn the_tooltip_stays_on_screen_and_off_its_control() {
        let screen = Rect::new(0, 0, 40, 10);
        for target in [
            Rect::new(0, 0, 5, 1),
            Rect::new(35, 9, 5, 1),
            Rect::new(0, 4, 40, 2),
            Rect::new(38, 5, 2, 1),
        ] {
            for height in [1, 4, 30] {
                let area = place(screen, target, target.right() - 1, 20, height);
                assert_eq!(area.intersection(screen), area, "{target:?} {height}");
                assert!(!area.intersects(target), "{target:?} {height}: {area:?}");
                assert!(area.height > 0);
            }
        }
        assert_eq!(place(screen, Rect::new(35, 9, 5, 1), 36, 20, 3).y, 6);
    }

    #[test]
    fn a_long_text_wraps_by_cells() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("abcdef", 4), vec!["abcd", "ef"]);
        for line in wrap("深度求索 深度求索模型", 6) {
            assert!(line.width() <= 6, "{line}");
        }
    }

    #[test]
    fn register_text_finds_the_control_inside_a_line() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 1));
        buf.set_string(0, 0, "模型 (opus) x", Style::default());
        let mut tooltip = Tooltip::default();
        register_text(&buf, buf.area, "opus", TooltipSource::Text("opus".into()));
        register_text(&buf, buf.area, "absent", TooltipSource::Text("opus".into()));
        tooltip.end_frame(&mut buf);
        let rects: Vec<Rect> = tooltip.targets.iter().map(|t| t.rect).collect();
        assert_eq!(rects, vec![Rect::new(6, 0, 4, 1)]);
    }
}

/// The targets a renderer registered since the last call, for its own tests.
#[cfg(test)]
pub fn take_targets_for_test(buf: &Buffer) -> Vec<(String, TooltipSource)> {
    FRAME
        .with_borrow_mut(std::mem::take)
        .into_iter()
        .filter(|target| text_in(buf, target.rect) == target.text)
        .map(|target| (target.text, target.source))
        .collect()
}
