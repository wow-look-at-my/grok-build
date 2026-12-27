//! Input for the retry error popup (`crate::views::retry_error_detail`).
use super::{AgentView, MULTI_CLICK_TIMEOUT_MS};
use crate::app::app_view::InputOutcome;
use crate::key;
use crate::views::retry_error_detail::RetryErrorDetail;
use crate::views::turn_status;
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use std::time::Instant;

/// Rows that a page key or a wheel step moves.
const PAGE_ROWS: u16 = 10;
const WHEEL_ROWS: u16 = 3;

impl AgentView {
    /// A click on the retry row. The second one within the multi-click time opens the popup.
    pub(crate) fn click_retry_error(&mut self) {
        let now = Instant::now();
        let is_double = self
            .last_retry_error_click
            .is_some_and(|last| now.duration_since(last).as_millis() < MULTI_CLICK_TIMEOUT_MS);
        self.last_retry_error_click = Some(now);
        if !is_double {
            return;
        }
        self.last_retry_error_click = None;
        let activity = self.resolve_turn_activity();
        self.retry_error_detail =
            turn_status::retry_reason(&crate::app::agent::AgentState::TurnRunning, &activity)
                .map(RetryErrorDetail::new);
    }

    /// The popup owns all input while it is open. Returns `None` when it is closed.
    pub(super) fn handle_retry_error_input(&mut self, ev: &Event) -> Option<InputOutcome> {
        let detail = self.retry_error_detail.as_mut()?;
        match ev {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key!('q', CONTROL).matches(key) {
                    return Some(InputOutcome::Unchanged);
                }
                let scroll = &mut detail.scroll;
                match key.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        self.retry_error_detail = None
                    }
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(PAGE_ROWS),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(PAGE_ROWS),
                    KeyCode::Home => *scroll = 0,
                    KeyCode::End => *scroll = u16::MAX,
                    _ => {}
                }
                Some(InputOutcome::Changed)
            }
            Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left)
                        if self.hit_retry_error_close.contains(mouse.column, mouse.row) =>
                    {
                        self.retry_error_detail = None;
                    }
                    MouseEventKind::Moved => {
                        self.hit_retry_error_close
                            .update_hover(mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => {
                        detail.scroll = detail.scroll.saturating_sub(WHEEL_ROWS)
                    }
                    MouseEventKind::ScrollDown => {
                        detail.scroll = detail.scroll.saturating_add(WHEEL_ROWS)
                    }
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
mod tests {
    use super::super::test_fixtures::make_agent;
    use crate::acp::tracker::TurnActivity;
    use crate::actions::ActionRegistry;
    use crate::app::agent::AgentState;
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::layout::Rect;

    #[test]
    fn a_double_click_on_the_retry_row_opens_the_whole_error_and_esc_closes_it() {
        let mut agent = make_agent();
        let reg = ActionRegistry::defaults();
        agent.session.state = AgentState::TurnRunning;
        agent
            .session
            .set_retry_activity(Some(TurnActivity::Retrying {
                attempt: 1,
                max_retries: 15,
                reason: "first line\nlast line".to_owned(),
                retry_until: None,
                error_type: None,
            }));
        agent.hit_retry_error.set(Some(Rect::new(2, 10, 40, 3)));
        let click = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 11,
            modifiers: KeyModifiers::NONE,
        });

        agent.handle_input(&click, &reg);
        assert!(
            agent.retry_error_detail.is_none(),
            "one click opens nothing"
        );
        agent.handle_input(&click, &reg);
        assert_eq!(
            agent.retry_error_detail.as_ref().map(|d| d.text.as_str()),
            Some("first line\nlast line")
        );

        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        agent.handle_input(&esc, &reg);
        assert!(agent.retry_error_detail.is_none());
    }
}
