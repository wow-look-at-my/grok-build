//! The agent reports that one session's actor ended on a panic. The tab loads the session again from disk.

use agent_client_protocol as acp;

use crate::app::agent::AgentId;
use crate::app::app_view::AppView;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionCrashed {
    session_id: String,
    #[serde(default)]
    message: Option<String>,
}

/// Queues a reload of the tab that shows the crashed session. A session that no tab shows needs nothing.
pub(super) fn handle_session_crashed(notif: &acp::ExtNotification, app: &mut AppView) -> bool {
    let Ok(payload) = serde_json::from_str::<SessionCrashed>(notif.params.get()) else {
        tracing::warn!("ignoring a session-crashed notice with no session id");
        return false;
    };
    let Some(agent_id) = agent_showing(app, &payload.session_id) else {
        return false;
    };
    if !app.crashed_session_reloads.contains(&agent_id) {
        app.crashed_session_reloads.push(agent_id);
    }
    let message = payload
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(xai_grok_shell::session::SESSION_CRASHED_MESSAGE);
    app.show_toast(&format!("{message} Reloading it..."));
    true
}

fn agent_showing(app: &AppView, session_id: &str) -> Option<AgentId> {
    app.agents.iter().find_map(|(id, agent)| {
        agent
            .session
            .session_id
            .as_ref()
            .is_some_and(|sid| &*sid.0 == session_id)
            .then_some(*id)
    })
}
