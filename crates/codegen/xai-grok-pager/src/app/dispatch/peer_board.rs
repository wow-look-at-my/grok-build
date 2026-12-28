//! Dispatch for the board view (`/board`): ask the session, then show its answer.

use xai_grok_shell::extensions::peers::{PeerBoardOp, PeerBoardResponse};

use crate::app::actions::Effect;
use crate::app::agent::AgentId;
use crate::app::agent_view::AgentView;
use crate::app::app_view::{ActiveView, AppView};
use crate::scrollback::block::RenderBlock;
use crate::views::peer_board::PeerBoardState;

/// The effect that reads the list again, for an agent with a session.
fn list_effect(agent_id: AgentId, agent: &AgentView) -> Vec<Effect> {
    agent
        .session
        .session_id
        .clone()
        .map(|session_id| Effect::PeerBoard {
            agent_id,
            session_id,
            op: PeerBoardOp::List,
        })
        .into_iter()
        .collect()
}

/// The agent on screen: the active one, or the one in the popup of the dashboard.
fn agent_on_screen(app: &AppView) -> Option<AgentId> {
    match app.active_view {
        ActiveView::Agent(id) => Some(id),
        ActiveView::AgentDashboard => app.dashboard.as_ref()?.attached_agent,
        _ => None,
    }
}

/// Send `op` to the session of the agent on screen. A list or a read opens the view at once.
/// A write opens it when the answer comes, so a refused text leaves no empty view.
pub(super) fn start(app: &mut AppView, op: PeerBoardOp) -> Vec<Effect> {
    let Some(agent_id) = agent_on_screen(app) else {
        return vec![];
    };
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return vec![];
    };
    let Some(session_id) = agent.session.session_id.clone() else {
        return vec![];
    };
    let mut effects = Vec::new();
    let reads = matches!(op, PeerBoardOp::List | PeerBoardOp::Read { .. });
    if reads && agent.peer_board.is_none() {
        agent.peer_board = Some(PeerBoardState::loading());
        // A post that opens first still needs the list for its neighbors.
        if op != PeerBoardOp::List {
            effects.extend(list_effect(agent_id, agent));
        }
    }
    effects.push(Effect::PeerBoard {
        agent_id,
        session_id,
        op,
    });
    effects
}

/// Put a line for the user in the transcript.
fn say(agent: &mut AgentView, text: String) {
    agent.scrollback.push_block(RenderBlock::system(text));
}

/// Close a view that never got a list and shows no post.
fn close_if_empty(agent: &mut AgentView) {
    if agent
        .peer_board
        .as_ref()
        .is_some_and(|view| view.loading && view.open.is_none())
    {
        agent.peer_board = None;
    }
}

/// Show what the session answered to `op`.
pub(super) fn handle_answer(
    app: &mut AppView,
    agent_id: AgentId,
    op: PeerBoardOp,
    result: Result<PeerBoardResponse, String>,
) -> Vec<Effect> {
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return vec![];
    };
    let wrote = matches!(op, PeerBoardOp::Post { .. } | PeerBoardOp::Reply { .. });
    match result {
        Err(error) => {
            close_if_empty(agent);
            say(agent, error);
            vec![]
        }
        Ok(PeerBoardResponse::Off { reason }) => {
            agent.peer_board = None;
            say(agent, reason);
            vec![]
        }
        Ok(PeerBoardResponse::Rejected { reason }) => {
            say(agent, format!("Nothing was written. {reason}"));
            vec![]
        }
        Ok(PeerBoardResponse::UnknownPost { id }) => {
            close_if_empty(agent);
            say(agent, format!("No post on the board has the id `{id}`."));
            // The list of an open view can still show the post that is gone.
            match agent.peer_board {
                Some(_) => list_effect(agent_id, agent),
                None => vec![],
            }
        }
        Ok(PeerBoardResponse::Board(board)) => {
            if let Some(view) = agent.peer_board.as_mut() {
                view.set_board(board);
            }
            vec![]
        }
        Ok(PeerBoardResponse::Post(post)) => {
            if wrote {
                agent
                    .peer_board
                    .get_or_insert_with(PeerBoardState::loading)
                    .show_post(post);
                // The list has a new row, or a row with one more reply.
                return list_effect(agent_id, agent);
            }
            // A read whose view the user closed in the meantime shows nothing.
            if let Some(view) = agent.peer_board.as_mut() {
                view.show_post(post);
            }
            vec![]
        }
    }
}
