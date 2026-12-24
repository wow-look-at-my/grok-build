// peers.rs holds toast_text.

use super::*;
use crate::app::agent_view::PeerStatus;

/// What the shell sends after a poll of the peer network.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    session_id: String,
    joined: bool,
    #[serde(default)]
    handle: String,
    #[serde(default)]
    peers: usize,
    #[serde(default)]
    unread_posts: usize,
    /// The handle of the sender of each direct message this poll delivered.
    #[serde(default)]
    direct_messages: Vec<String>,
    /// One line for each board notice this poll delivered.
    #[serde(default)]
    notices: Vec<String>,
}

/// The toast for what one poll delivered, or `None` when it delivered nothing.
fn toast_text(direct_messages: &[String], notices: &[String]) -> Option<String> {
    let mut lines: Vec<String> = direct_messages
        .iter()
        .map(|from| format!("message from {from}"))
        .collect();
    lines.extend(notices.iter().cloned());
    (!lines.is_empty()).then(|| lines.join(" · "))
}

/// Keep the seat of the session the notification names, and show what the poll delivered.
pub(super) fn handle_peers_status(notif: &acp::ExtNotification, app: &mut AppView) -> bool {
    let Ok(payload) = serde_json::from_str::<Payload>(notif.params.get()) else {
        tracing::warn!("Failed to parse example.invalid/peers/status");
        return false;
    };
    let Some((is_active, agent)) = mcp_target_agent(app, Some(&payload.session_id)) else {
        return false;
    };
    let status = payload.joined.then_some(PeerStatus {
        handle: payload.handle,
        peers: payload.peers,
        unread_posts: payload.unread_posts,
    });
    let changed = agent.peer_status != status;
    agent.peer_status = status;
    let toast = toast_text(&payload.direct_messages, &payload.notices);
    if let Some(text) = &toast {
        agent.show_toast(text);
    }
    is_active && (changed || toast.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_that_delivered_nothing_shows_no_toast() {
        assert_eq!(toast_text(&[], &[]), None);
    }

    #[test]
    fn the_toast_names_each_sender_and_each_notice() {
        assert_eq!(
            toast_text(
                &["web-2222".to_owned()],
                &["new post: API freeze on Friday (api-1111)".to_owned()]
            ),
            Some("message from web-2222 · new post: API freeze on Friday (api-1111)".to_owned())
        );
    }

    #[test]
    fn a_status_from_a_session_that_left_parses_with_only_two_fields() {
        let payload: Payload =
            serde_json::from_str(r#"{"sessionId":"s-1","joined":false}"#).expect("parses");
        assert!(!payload.joined);
        assert_eq!(payload.unread_posts, 0);
        assert!(payload.notices.is_empty());
    }

    #[test]
    fn a_status_from_a_joined_session_carries_the_seat() {
        let payload: Payload = serde_json::from_str(
            r#"{"sessionId":"s-1","joined":true,"handle":"api-1111","peers":2,"unreadPosts":3,
                "directMessages":["web-2222"],"notices":["new post: t (web-2222)"]}"#,
        )
        .expect("parses");
        assert_eq!(payload.handle, "api-1111");
        assert_eq!(payload.peers, 2);
        assert_eq!(payload.unread_posts, 3);
        assert_eq!(payload.direct_messages, ["web-2222"]);
    }
}
