//! The board view (`/board`): the posts that the sessions on this machine share, and one post in full.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use xai_grok_shell::extensions::peers::{PeerAuthor, PeerBoard, PeerPost, PeerPostRow};

use crate::render::SafeBuf;
use crate::theme::Theme;
use crate::views::goal_detail::{strip_control_chars, truncate_to_width, wrap_pause_message_lines};

/// What the view shows. `selected` is a position in `board.posts`.
#[derive(Debug, Clone, Default)]
pub struct PeerBoardState {
    pub board: PeerBoard,
    pub selected: usize,
    /// The first post row the list draws.
    pub list_top: usize,
    /// The post drawn in full. `None` draws the list.
    pub open: Option<PeerPost>,
    /// The scroll offset of the open post.
    pub scroll: u16,
    /// No list arrived yet.
    pub loading: bool,
}

impl PeerBoardState {
    /// The view before the first answer.
    pub fn loading() -> Self {
        Self {
            loading: true,
            ..Default::default()
        }
    }

    pub fn selected_row(&self) -> Option<&PeerPostRow> {
        self.board.posts.get(self.selected)
    }

    pub fn move_selection(&mut self, step: isize) {
        let last = self.board.posts.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + step).clamp(0, last.max(0)) as usize;
    }

    /// Replace the list. The selection stays on the open post, or else on the post it was on.
    pub fn set_board(&mut self, board: PeerBoard) {
        let keep = match &self.open {
            Some(open) => Some(open.id.clone()),
            None => self.selected_row().map(|row| row.id.clone()),
        };
        self.board = board;
        self.loading = false;
        self.selected = keep
            .and_then(|id| self.board.posts.iter().position(|row| row.id == id))
            .unwrap_or(0);
        self.mark_open_post_read();
    }

    /// The session marked the open post read for the user, so its row shows no unread mark.
    fn mark_open_post_read(&mut self) {
        let Some(open) = &self.open else {
            return;
        };
        let Some(index) = self.board.posts.iter().position(|row| row.id == open.id) else {
            return;
        };
        self.selected = index;
        if let Some(row) = self.board.posts.get_mut(index) {
            row.unread = false;
            row.unread_replies = 0;
            row.replies = open.replies.len();
        }
    }

    /// Draw `post` in full.
    pub fn show_post(&mut self, post: PeerPost) {
        let same = self.open.as_ref().is_some_and(|open| open.id == post.id);
        if !same {
            self.scroll = 0;
        }
        self.open = Some(post);
        self.mark_open_post_read();
    }

    /// The id of the post `step` places from the open one. The list wraps at its ends.
    pub fn neighbor_id(&self, step: isize) -> Option<String> {
        let open = self.open.as_ref()?;
        let len = self.board.posts.len() as isize;
        let at = self.board.posts.iter().position(|row| row.id == open.id)? as isize;
        let next = (at + step).rem_euclid(len.max(1)) as usize;
        self.board
            .posts
            .get(next)
            .filter(|row| row.id != open.id)
            .map(|row| row.id.clone())
    }

    /// Keep the selected row inside a list of `rows` rows.
    fn clamp_list(&mut self, rows: usize) {
        if self.selected < self.list_top {
            self.list_top = self.selected;
        }
        if rows > 0 && self.selected >= self.list_top + rows {
            self.list_top = self.selected + 1 - rows;
        }
    }
}

/// How long ago `then` was, in the largest whole unit. Both are Unix seconds.
fn age(then: i64, now: i64) -> String {
    let seconds = (now - then).max(0);
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// Who wrote it, for the user who reads it.
fn author_label(author: &PeerAuthor) -> String {
    if author.user {
        format!("you, in {}", author.handle)
    } else {
        author.handle.clone()
    }
}

fn replies_label(row: &PeerPostRow) -> String {
    let count = match row.replies {
        0 => "no replies".to_owned(),
        1 => "1 reply".to_owned(),
        n => format!("{n} replies"),
    };
    if row.unread_replies > 0 {
        format!("{count}, {} new", row.unread_replies)
    } else {
        count
    }
}

/// The line above the list: who the user writes as, and which other sessions run.
fn sessions_line(board: &PeerBoard) -> String {
    let others = if board.sessions.is_empty() {
        "No other session runs now.".to_owned()
    } else {
        let names: Vec<String> = board
            .sessions
            .iter()
            .map(|session| {
                if session.busy {
                    format!("{} (busy)", session.handle)
                } else {
                    session.handle.clone()
                }
            })
            .collect();
        format!("Other sessions: {}", names.join(", "))
    };
    format!("This session is {}. {others}", board.handle)
}

const UNREAD_MARK: &str = "●";

/// One list row: the unread mark, the id, the title, then who wrote it and when.
fn row_line(row: &PeerPostRow, width: u16, now: i64, selected: bool) -> Line<'static> {
    let theme = Theme::current();
    let bg = if selected {
        theme.bg_highlight
    } else {
        theme.bg_base
    };
    let unread = row.unread || row.unread_replies > 0;
    let meta = format!(
        "{} · {} · {}",
        author_label(&row.author),
        age(row.last_activity, now),
        replies_label(row)
    );
    let lead = format!("{} {}  ", if unread { UNREAD_MARK } else { " " }, row.id);
    let lead_w = lead.width();
    let width = width as usize;
    // The title keeps at least a third of the row. The meta text gets what is left.
    let meta_budget = width.saturating_sub(lead_w + width / 3 + 2);
    let meta = truncate_to_width(&meta, meta_budget);
    let title_budget = width.saturating_sub(lead_w + meta.width() + 2);
    let title = truncate_to_width(strip_control_chars(&row.title, false).trim(), title_budget);
    let gap = width.saturating_sub(lead_w + title.width() + meta.width());
    let title_style = Style::default().fg(theme.text_primary).bg(bg);
    Line::from(vec![
        Span::styled(lead, Style::default().fg(theme.accent_plan).bg(bg)),
        Span::styled(
            title,
            if unread {
                title_style.add_modifier(Modifier::BOLD)
            } else {
                title_style
            },
        ),
        Span::styled(" ".repeat(gap), Style::default().bg(bg)),
        Span::styled(meta, Style::default().fg(theme.gray).bg(bg)),
    ])
}

/// The rows of one post in full, wrapped to `width` columns.
pub fn post_lines(post: &PeerPost, width: u16, now: i64) -> Vec<Line<'static>> {
    let theme = Theme::current();
    let body = Style::default().fg(theme.text_primary);
    let dim = Style::default().fg(theme.gray);
    let heading = Style::default()
        .fg(theme.text_secondary)
        .add_modifier(Modifier::BOLD);
    let wrapped = |text: &str, style: Style, width: u16| -> Vec<Line<'static>> {
        wrap_pause_message_lines(&strip_control_chars(text, true), width)
            .into_iter()
            .map(|row| Line::from(Span::styled(row, style)))
            .collect()
    };

    let mut lines = wrapped(post.title.trim(), body.add_modifier(Modifier::BOLD), width);
    lines.extend(wrapped(
        &format!(
            "{} · {} · {}",
            author_label(&post.author),
            post.author.cwd,
            age(post.created_at, now)
        ),
        dim,
        width,
    ));
    lines.push(Line::default());
    if post.body.trim().is_empty() {
        lines.push(Line::from(Span::styled("The post has no body.", dim)));
    } else {
        lines.extend(wrapped(&post.body, body, width));
    }
    lines.push(Line::default());
    if post.replies.is_empty() {
        lines.push(Line::from(Span::styled("No replies yet.", dim)));
        return lines;
    }
    let count = post.replies.len();
    lines.push(Line::from(Span::styled(
        if count == 1 {
            "1 reply".to_owned()
        } else {
            format!("{count} replies")
        },
        heading,
    )));
    for reply in &post.replies {
        lines.push(Line::default());
        let mut head = Vec::new();
        if reply.new {
            head.push(Span::styled(
                format!("{UNREAD_MARK} "),
                Style::default().fg(theme.accent_plan),
            ));
        }
        head.push(Span::styled(
            truncate_to_width(
                &format!(
                    "{} · {}",
                    author_label(&reply.author),
                    age(reply.created_at, now)
                ),
                width.saturating_sub(2) as usize,
            ),
            dim,
        ));
        lines.push(Line::from(head));
        lines.extend(wrapped(&reply.body, body, width));
    }
    lines
}

/// Rows the frame adds around the body: the borders, a blank row and the hint.
const CHROME_ROWS: u16 = 4;
/// Rows above the post rows of the list: the sessions line and a blank row.
const LIST_HEAD_ROWS: u16 = 2;
/// The list is never shorter than this many post rows, so a new post does not resize a small board.
const LIST_MIN_ROWS: u16 = 6;

/// Inner text width for a frame of outer width `w`: the borders and one column of padding a side.
fn body_width(w: u16) -> u16 {
    w.saturating_sub(4)
}

fn frame_width(screen: Rect) -> u16 {
    ((screen.width as f32 * 0.8) as u16)
        .clamp(50, 120)
        .min(screen.width.saturating_sub(4))
}

/// The centered rect the view takes on `screen`.
pub fn peer_board_area(screen: Rect, state: &PeerBoardState, now: i64) -> Rect {
    let w = frame_width(screen);
    let body = match &state.open {
        Some(post) => post_lines(post, body_width(w), now).len() as u16,
        None => LIST_HEAD_ROWS + (state.board.posts.len() as u16).max(LIST_MIN_ROWS),
    };
    let h = (body + CHROME_ROWS).min(screen.height.saturating_sub(2));
    Rect::new(
        screen.x + screen.width.saturating_sub(w) / 2,
        screen.y + screen.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

/// Largest scroll offset of the open post that still fills the body rows of `area`.
pub fn max_scroll(area: Rect, state: &PeerBoardState, now: i64) -> u16 {
    let Some(post) = &state.open else {
        return 0;
    };
    let total = post_lines(post, body_width(area.width), now).len() as u16;
    total.saturating_sub(area.height.saturating_sub(CHROME_ROWS))
}

/// What a draw leaves for the mouse: the close button, and the rect of each list row with its post position.
#[derive(Debug, Default)]
pub struct PeerBoardHits {
    pub close: Option<Rect>,
    pub rows: Vec<(usize, Rect)>,
}

/// Draw the view. `now` is in Unix seconds.
pub fn render_peer_board(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PeerBoardState,
    now: i64,
    close_hovered: bool,
) -> PeerBoardHits {
    let theme = Theme::current();
    let mut hits = PeerBoardHits::default();
    if area.width < 20 || area.height < CHROME_ROWS + 1 {
        return hits;
    }
    let base = Style::default().bg(theme.bg_base);
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            if let Some(cell) = buf.cell_mut(ratatui::layout::Position::new(x, y)) {
                cell.reset();
                cell.set_style(base);
            }
        }
    }
    let block = ratatui::widgets::Block::default()
        .borders(ratatui::widgets::Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme.gray).bg(theme.bg_base))
        .style(base);
    let inner = block.inner(area);
    ratatui::widgets::Widget::render(block, area, buf);

    let close_text = format!("[{}]", crate::glyphs::ballot_x());
    let close_w = close_text.width() as u16;
    let close_x = area.x + area.width.saturating_sub(close_w + 1);
    let title_cols = close_x.saturating_sub(area.x + 3) as usize;
    let posts = state.board.posts.len();
    let title = match &state.open {
        Some(post) => {
            let position = state.board.posts.iter().position(|row| row.id == post.id);
            match position {
                Some(position) => format!(" Post {} · {}/{posts} ", post.id, position + 1),
                None => format!(" Post {} ", post.id),
            }
        }
        None if posts == 1 => " Peer board · 1 post ".to_owned(),
        None => format!(" Peer board · {posts} posts "),
    };
    buf.set_span_safe(
        area.x + 2,
        area.y,
        &Span::styled(
            truncate_to_width(&title, title_cols),
            Style::default()
                .fg(theme.accent_plan)
                .bg(theme.bg_base)
                .add_modifier(Modifier::BOLD),
        ),
        title_cols as u16,
    );
    let close_style = if close_hovered {
        Style::default()
            .fg(theme.text_primary)
            .bg(theme.bg_base)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.gray).bg(theme.bg_base)
    };
    buf.set_span_safe(
        close_x,
        area.y,
        &Span::styled(close_text, close_style),
        close_w,
    );
    hits.close = Some(Rect::new(close_x, area.y, close_w, 1));

    let x = inner.x + 1;
    let w = body_width(area.width);
    let body_rows = inner.height.saturating_sub(2);
    let dim = Style::default().fg(theme.gray).bg(theme.bg_base);

    let hint = if let Some(post) = &state.open {
        let lines = post_lines(post, w, now);
        for (row, line) in lines
            .iter()
            .skip(state.scroll as usize)
            .take(body_rows as usize)
            .enumerate()
        {
            buf.set_line_safe(x, inner.y + row as u16, line, w);
        }
        let more = lines.len() > state.scroll as usize + body_rows as usize || state.scroll > 0;
        let mut hint = String::from("r reply · ←/→ previous/next · Esc back to the list");
        if more {
            hint.push_str(" · ↑/↓ scroll");
        }
        hint
    } else {
        let head = if state.loading {
            "Reading the board…".to_owned()
        } else {
            sessions_line(&state.board)
        };
        buf.set_span_safe(
            x,
            inner.y,
            &Span::styled(truncate_to_width(&head, w as usize), dim),
            w,
        );
        let list_rows = body_rows.saturating_sub(LIST_HEAD_ROWS) as usize;
        state.clamp_list(list_rows);
        let list_y = inner.y + LIST_HEAD_ROWS;
        if posts == 0 && !state.loading {
            buf.set_span_safe(
                x,
                list_y,
                &Span::styled("No post yet. Press n to write the first one.", dim),
                w,
            );
        }
        for (offset, (index, row)) in state
            .board
            .posts
            .iter()
            .enumerate()
            .skip(state.list_top)
            .take(list_rows)
            .enumerate()
        {
            let y = list_y + offset as u16;
            let line = row_line(row, w, now, index == state.selected);
            buf.set_line_safe(x, y, &line, w);
            hits.rows.push((index, Rect::new(x, y, w, 1)));
        }
        String::from("↑/↓ select · Enter open · n new post · r reply · Esc close")
    };
    buf.set_span_safe(
        x,
        inner.y + inner.height - 1,
        &Span::styled(
            truncate_to_width(&hint, w as usize),
            Style::default().fg(theme.gray_dim).bg(theme.bg_base),
        ),
        w,
    );
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_shell::extensions::peers::{PeerReply, PeerSession};

    const NOW: i64 = 1_800_000_000;

    fn agent(handle: &str) -> PeerAuthor {
        PeerAuthor {
            handle: handle.into(),
            cwd: format!("/work/{handle}"),
            user: false,
        }
    }

    fn row(id: &str, title: &str, unread: bool) -> PeerPostRow {
        PeerPostRow {
            id: id.into(),
            title: title.into(),
            author: agent("web-2222"),
            last_activity: NOW - 300,
            replies: 2,
            unread,
            unread_replies: 0,
        }
    }

    fn board(rows: Vec<PeerPostRow>) -> PeerBoard {
        PeerBoard {
            handle: "api-1111".into(),
            sessions: vec![PeerSession {
                handle: "web-2222".into(),
                cwd: "/work/web".into(),
                title: None,
                busy: true,
            }],
            posts: rows,
        }
    }

    fn post(id: &str) -> PeerPost {
        PeerPost {
            id: id.into(),
            title: "API freeze on Friday".into(),
            body: "No merge to the API after Thursday.".into(),
            author: agent("web-2222"),
            created_at: NOW - 7200,
            replies: vec![
                PeerReply {
                    author: agent("docs-3333"),
                    body: "Noted.".into(),
                    created_at: NOW - 3600,
                    new: false,
                },
                PeerReply {
                    author: PeerAuthor {
                        user: true,
                        ..agent("api-1111")
                    },
                    body: "Moved to Monday.".into(),
                    created_at: NOW - 60,
                    new: true,
                },
            ],
        }
    }

    fn draw(state: &mut PeerBoardState) -> (String, PeerBoardHits) {
        let screen = Rect::new(0, 0, 110, 30);
        let mut buf = Buffer::empty(screen);
        let area = peer_board_area(screen, state, NOW);
        let hits = render_peer_board(&mut buf, area, state, NOW, false);
        let text = (0..screen.height)
            .map(|y| {
                (0..screen.width)
                    .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (text, hits)
    }

    #[test]
    fn the_list_shows_each_post_with_its_author_age_and_unread_mark() {
        let mut state = PeerBoardState::default();
        state.set_board(board(vec![
            row("a1b2c3", "API freeze on Friday", true),
            row("d4e5f6", "Build cache is cold", false),
        ]));
        let (text, hits) = draw(&mut state);
        for want in [
            "Peer board · 2 posts",
            "This session is api-1111. Other sessions: web-2222 (busy)",
            "● a1b2c3  API freeze on Friday",
            "  d4e5f6  Build cache is cold",
            "web-2222 · 5m ago · 2 replies",
            "Enter open",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert_eq!(hits.rows.len(), 2, "each row takes a click");
        assert_eq!(hits.rows.first().map(|(index, _)| *index), Some(0));
    }

    #[test]
    fn an_empty_board_says_how_to_write_the_first_post() {
        let mut state = PeerBoardState::default();
        state.set_board(PeerBoard {
            handle: "api-1111".into(),
            ..Default::default()
        });
        let (text, _) = draw(&mut state);
        assert!(text.contains("No other session runs now."), "{text}");
        assert!(text.contains("No post yet. Press n"), "{text}");

        let (text, _) = draw(&mut PeerBoardState::loading());
        assert!(text.contains("Reading the board"), "{text}");
        assert!(!text.contains("No post yet"), "{text}");
    }

    #[test]
    fn an_open_post_shows_its_body_and_marks_the_new_reply() {
        let mut state = PeerBoardState::default();
        state.set_board(board(vec![
            row("d4e5f6", "Build cache is cold", false),
            row("a1b2c3", "API freeze on Friday", true),
        ]));
        state.show_post(post("a1b2c3"));
        assert_eq!(state.selected, 1, "the list follows the open post");
        assert_eq!(
            state.selected_row().map(|row| row.unread),
            Some(false),
            "the open post is read"
        );

        let (text, hits) = draw(&mut state);
        for want in [
            "Post a1b2c3 · 2/2",
            "API freeze on Friday",
            "web-2222 · /work/web-2222 · 2h ago",
            "No merge to the API after Thursday.",
            "2 replies",
            "docs-3333 · 1h ago",
            "● you, in api-1111 · 1m ago",
            "Moved to Monday.",
            "r reply",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert!(hits.rows.is_empty(), "an open post has no list row");
    }

    #[test]
    fn a_new_list_keeps_the_selection_on_the_same_post() {
        let mut state = PeerBoardState::default();
        state.set_board(board(vec![row("a", "one", false), row("b", "two", false)]));
        state.move_selection(1);
        state.set_board(board(vec![
            row("c", "three", true),
            row("a", "one", false),
            row("b", "two", false),
        ]));
        assert_eq!(state.selected_row().map(|row| row.id.as_str()), Some("b"));
        state.move_selection(9);
        assert_eq!(state.selected, 2, "the selection stops at the last post");
    }

    #[test]
    fn the_neighbor_of_the_open_post_wraps_at_both_ends() {
        let mut state = PeerBoardState::default();
        state.set_board(board(vec![row("a", "one", false), row("b", "two", false)]));
        assert_eq!(state.neighbor_id(1), None, "no post is open");
        state.show_post(post("b"));
        assert_eq!(state.neighbor_id(1).as_deref(), Some("a"));
        assert_eq!(state.neighbor_id(-1).as_deref(), Some("a"));

        state.set_board(board(vec![row("b", "two", false)]));
        assert_eq!(state.neighbor_id(1), None, "one post has no neighbor");
    }

    #[test]
    fn a_long_list_scrolls_to_keep_the_selected_post_in_view() {
        let rows = (0..40)
            .map(|n| row(&format!("id{n:02}"), &format!("post {n}"), false))
            .collect();
        let mut state = PeerBoardState::default();
        state.set_board(board(rows));
        state.move_selection(35);
        let (text, hits) = draw(&mut state);
        assert!(text.contains("id35  post 35"), "{text}");
        assert!(!text.contains("id00  post 0"), "{text}");
        assert!(hits.rows.iter().any(|(index, _)| *index == 35));
    }
}
