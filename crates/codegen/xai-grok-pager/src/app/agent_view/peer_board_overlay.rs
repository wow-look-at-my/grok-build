//! Input for the board view (`crate::views::peer_board`).
use super::AgentView;
use crate::app::actions::Action;
use crate::app::app_view::InputOutcome;
use crate::key;
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use xai_grok_shell::extensions::peers::PeerBoardOp;

/// Rows one PageUp or PageDown moves an open post.
const PAGE_ROWS: u16 = 10;

fn read(id: String) -> Option<InputOutcome> {
    Some(InputOutcome::Action(Action::PeerBoard(PeerBoardOp::Read {
        id,
    })))
}

impl AgentView {
    /// Close the view and put the start of a `/board` command in the prompt, for the user to finish.
    fn compose_board_command(&mut self, command: String) {
        self.peer_board = None;
        self.prompt.set_text(&command);
    }

    /// The view owns all input while it is open. Returns `None` when it is closed.
    pub(super) fn handle_peer_board_input(&mut self, ev: &Event) -> Option<InputOutcome> {
        let view = self.peer_board.as_mut()?;
        let on_post = view.open.is_some();
        match ev {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key!('q', CONTROL).matches(key) {
                    return Some(InputOutcome::Unchanged);
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace if on_post => {
                        view.open = None;
                        view.scroll = 0;
                    }
                    KeyCode::Esc | KeyCode::Char('q') => self.peer_board = None,
                    KeyCode::Char('n') => self.compose_board_command("/board post ".to_owned()),
                    KeyCode::Char('r') => {
                        let id = match &view.open {
                            Some(post) => Some(post.id.clone()),
                            None => view.selected_row().map(|row| row.id.clone()),
                        };
                        if let Some(id) = id {
                            self.compose_board_command(format!("/board reply {id} "));
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') if on_post => {
                        view.scroll = view.scroll.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') if on_post => {
                        view.scroll = view.scroll.saturating_add(1)
                    }
                    KeyCode::PageUp if on_post => {
                        view.scroll = view.scroll.saturating_sub(PAGE_ROWS)
                    }
                    KeyCode::PageDown if on_post => {
                        view.scroll = view.scroll.saturating_add(PAGE_ROWS)
                    }
                    KeyCode::Left | KeyCode::Char('h') if on_post => {
                        if let Some(id) = view.neighbor_id(-1) {
                            return read(id);
                        }
                    }
                    KeyCode::Right | KeyCode::Char('l') if on_post => {
                        if let Some(id) = view.neighbor_id(1) {
                            return read(id);
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => view.move_selection(-1),
                    KeyCode::Down | KeyCode::Char('j') => view.move_selection(1),
                    KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                        if let Some(row) = view.selected_row() {
                            return read(row.id.clone());
                        }
                    }
                    _ => {}
                }
                Some(InputOutcome::Changed)
            }
            Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if self.hit_peer_board_close.contains(mouse.column, mouse.row) {
                            self.peer_board = None;
                            return Some(InputOutcome::Changed);
                        }
                        let position = ratatui::layout::Position::new(mouse.column, mouse.row);
                        let hit = self
                            .peer_board_rows
                            .iter()
                            .find(|(_, rect)| rect.contains(position))
                            .map(|(index, _)| *index);
                        if let Some(index) = hit {
                            view.selected = index;
                            if let Some(row) = view.selected_row() {
                                return read(row.id.clone());
                            }
                        }
                    }
                    MouseEventKind::Moved => {
                        self.hit_peer_board_close
                            .update_hover(mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp if on_post => {
                        view.scroll = view.scroll.saturating_sub(1)
                    }
                    MouseEventKind::ScrollDown if on_post => {
                        view.scroll = view.scroll.saturating_add(1)
                    }
                    MouseEventKind::ScrollUp => view.move_selection(-1),
                    MouseEventKind::ScrollDown => view.move_selection(1),
                    _ => {}
                }
                Some(InputOutcome::Changed)
            }
            Event::Paste(_) => Some(InputOutcome::Changed),
            _ => None,
        }
    }
}

#[cfg(test)]
mod peer_board_overlay_tests {
    use super::super::test_fixtures::make_agent;
    use super::*;
    use crate::actions::ActionRegistry;
    use crate::views::peer_board::PeerBoardState;
    use crossterm::event::{KeyEvent, KeyModifiers};
    use xai_grok_shell::extensions::peers::{PeerAuthor, PeerBoard, PeerPost, PeerPostRow};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn author() -> PeerAuthor {
        PeerAuthor {
            handle: "web-2222".into(),
            cwd: "/work/web".into(),
            user: false,
        }
    }

    fn row(id: &str) -> PeerPostRow {
        PeerPostRow {
            id: id.into(),
            title: format!("post {id}"),
            author: author(),
            last_activity: 0,
            replies: 0,
            unread: true,
            unread_replies: 0,
        }
    }

    fn post(id: &str) -> PeerPost {
        PeerPost {
            id: id.into(),
            title: format!("post {id}"),
            body: "body".into(),
            author: author(),
            created_at: 0,
            replies: Vec::new(),
        }
    }

    fn open_view(ids: &[&str]) -> AgentView {
        let mut agent = make_agent();
        let mut view = PeerBoardState::default();
        view.set_board(PeerBoard {
            handle: "api-1111".into(),
            sessions: Vec::new(),
            posts: ids.iter().map(|id| row(id)).collect(),
        });
        agent.peer_board = Some(view);
        agent
    }

    /// The post id that `outcome` asks the session to open.
    fn asked_to_read(outcome: InputOutcome) -> Option<String> {
        match outcome {
            InputOutcome::Action(Action::PeerBoard(PeerBoardOp::Read { id })) => Some(id),
            _ => None,
        }
    }

    #[test]
    fn enter_asks_for_the_selected_post_and_esc_steps_back_then_closes() {
        let mut agent = open_view(&["a", "b", "c"]);
        let reg = ActionRegistry::defaults();
        agent.handle_input(&key(KeyCode::Down), &reg);
        let outcome = agent.handle_input(&key(KeyCode::Enter), &reg);
        assert_eq!(asked_to_read(outcome).as_deref(), Some("b"));

        agent.peer_board.as_mut().unwrap().show_post(post("b"));
        let outcome = agent.handle_input(&key(KeyCode::Right), &reg);
        assert_eq!(
            asked_to_read(outcome).as_deref(),
            Some("c"),
            "right opens the next post"
        );
        let outcome = agent.handle_input(&key(KeyCode::Left), &reg);
        assert_eq!(asked_to_read(outcome).as_deref(), Some("a"));

        agent.handle_input(&key(KeyCode::Esc), &reg);
        let view = agent.peer_board.as_ref().expect("the list is still open");
        assert!(view.open.is_none(), "Esc on a post goes back to the list");
        agent.handle_input(&key(KeyCode::Esc), &reg);
        assert!(
            agent.peer_board.is_none(),
            "Esc on the list closes the view"
        );
    }

    #[test]
    fn the_arrows_scroll_an_open_post_and_do_not_move_the_selection() {
        let mut agent = open_view(&["a", "b"]);
        let reg = ActionRegistry::defaults();
        agent.peer_board.as_mut().unwrap().show_post(post("a"));
        agent.handle_input(&key(KeyCode::Down), &reg);
        agent.handle_input(&key(KeyCode::Down), &reg);
        let view = agent.peer_board.as_ref().unwrap();
        assert_eq!((view.scroll, view.selected), (2, 0));
    }

    #[test]
    fn n_and_r_close_the_view_and_start_the_command_in_the_prompt() {
        let reg = ActionRegistry::defaults();
        let mut agent = open_view(&["a", "b"]);
        agent.handle_input(&key(KeyCode::Char('n')), &reg);
        assert!(agent.peer_board.is_none());
        assert_eq!(agent.prompt.text(), "/board post ");

        let mut agent = open_view(&["a", "b"]);
        agent.handle_input(&key(KeyCode::Down), &reg);
        agent.handle_input(&key(KeyCode::Char('r')), &reg);
        assert_eq!(
            agent.prompt.text(),
            "/board reply b ",
            "r on the list answers the selected post"
        );

        let mut agent = open_view(&["a", "b"]);
        agent.peer_board.as_mut().unwrap().show_post(post("a"));
        agent.handle_input(&key(KeyCode::Char('r')), &reg);
        assert_eq!(agent.prompt.text(), "/board reply a ");
    }

    #[test]
    fn an_empty_board_takes_enter_and_r_and_stays_open() {
        let mut agent = open_view(&[]);
        let reg = ActionRegistry::defaults();
        let outcome = agent.handle_input(&key(KeyCode::Enter), &reg);
        assert!(asked_to_read(outcome).is_none());
        agent.handle_input(&key(KeyCode::Char('r')), &reg);
        assert!(agent.peer_board.is_some());
        assert_eq!(agent.prompt.text(), "");
    }
}
