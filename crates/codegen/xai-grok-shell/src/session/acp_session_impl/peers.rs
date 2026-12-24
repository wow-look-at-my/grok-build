//! This session's seat on the peer network: the roster entry, the inbox poll and the board notices.

use super::*;
use chrono::Utc;
use std::sync::atomic::Ordering;
use xai_grok_peers::{Membership, Poll, Store};
use xai_grok_tools::implementations::grok_build::{
    PeerNetwork, notice_text, notice_title, render_peer_message,
};

/// How often a session reads its inbox and the board.
const POLL_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// A session writes its roster entry again after this many polls.
const HEARTBEAT_EVERY_POLLS: u32 = 5;

/// The method of the notification that tells the pager what the seat holds.
pub(crate) const PEERS_STATUS_METHOD: &str = "example.invalid/peers/status";

#[cfg(test)]
thread_local! {
    /// The store that a session spawned on this thread joins. With none set, a test session joins no store.
    pub(crate) static TEST_STORE_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The store this process uses. A test names its own, so no test writes the home of the user.
fn store() -> Option<Store> {
    #[cfg(test)]
    {
        TEST_STORE_ROOT.with(|root| root.borrow().clone().map(Store::new))
    }
    #[cfg(not(test))]
    {
        Some(Store::for_grok_home())
    }
}

/// A process that a sandbox confines stays off the network. Its message would
/// reach an agent that runs outside the sandbox and can do what the sandbox denies.
pub(crate) fn process_is_confined() -> bool {
    xai_grok_sandbox::jail::is_jailed()
        || xai_grok_sandbox::requested_confinement_profile().is_some()
}

/// The seat of a new session, joined when the setting is on.
pub(crate) fn seat_for_session(
    is_subagent: bool,
    session_id: &str,
    cwd: &std::path::Path,
) -> Option<PeerNetwork> {
    if is_subagent || process_is_confined() {
        return None;
    }
    let network = PeerNetwork::default();
    if crate::util::config::peer_messaging_enabled() {
        join(&network, session_id, cwd, None);
    }
    Some(network)
}

/// Put the session on the roster. A failure is logged and the next poll tries again.
fn join(
    network: &PeerNetwork,
    session_id: &str,
    cwd: &std::path::Path,
    title: Option<String>,
) -> bool {
    let Some(store) = store() else {
        return false;
    };
    let cwd = cwd.to_string_lossy();
    match Membership::join(
        store,
        session_id,
        std::process::id(),
        &cwd,
        title,
        Utc::now(),
    ) {
        Ok(member) => {
            tracing::info!(session_id, handle = %member.me().handle, "peer messaging: joined");
            network.set_member(Some(member));
            true
        }
        Err(error) => {
            tracing::error!(
                session_id,
                %error,
                "peer messaging: this session could not join; it gets no message and no board notice until a join succeeds"
            );
            false
        }
    }
}

/// Take the session off the roster. Its inbox and its read marks stay for a resume.
fn leave(network: &PeerNetwork) {
    if let Some(member) = network.set_member(None)
        && let Err(error) = member.leave()
    {
        tracing::warn!(%error, "peer messaging: the roster entry was not removed; it goes stale by itself");
    }
}

/// Keeps a session on the network for as long as its run loop lives.
pub(super) struct PeerSeat {
    network: Option<PeerNetwork>,
    _task: Option<crate::util::AbortOnDrop>,
}

impl PeerSeat {
    /// Start the poll task of `session`. A session with no seat starts none.
    pub(super) fn start(session: &Arc<SessionActor>) -> Self {
        let Some(network) = session.tool_context.peer_network.clone() else {
            return Self {
                network: None,
                _task: None,
            };
        };
        let weak = Arc::downgrade(session);
        let task_network = network.clone();
        let task = xai_spawn::spawn_local(async move {
            let mut polls: u32 = 0;
            let mut last_status = None;
            loop {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                let status = session.peer_tick(&task_network, polls).await;
                session.send_peer_status(status, &mut last_status);
                drop(session);
                polls = polls.wrapping_add(1);
                tokio::time::sleep(POLL_EVERY).await;
            }
        });
        Self {
            network: Some(network),
            _task: Some(crate::util::AbortOnDrop(task)),
        }
    }
}

impl Drop for PeerSeat {
    fn drop(&mut self) {
        if let Some(network) = &self.network {
            leave(network);
        }
    }
}

impl SessionActor {
    /// One poll: follow the setting, write the heartbeat, deliver what arrived.
    /// Returns the status for the pager, or `None` when the poll learned nothing.
    pub(super) async fn peer_tick(
        self: &Arc<Self>,
        network: &PeerNetwork,
        polls: u32,
    ) -> Option<serde_json::Value> {
        let enabled = crate::util::config::peer_messaging_enabled();
        if enabled != network.is_joined() {
            if enabled {
                let joined = join(
                    network,
                    self.session_info.id.0.as_ref(),
                    self.tool_context.cwd.as_path(),
                    self.peer_title(),
                );
                if !joined {
                    return None;
                }
            } else {
                leave(network);
            }
            // The `peers` tool is listed only while the session is on the network.
            self.settings_rebuild_pending.store(true, Ordering::Relaxed);
            self.apply_pending_settings_rebuild().await;
        }
        if !enabled {
            return Some(serde_json::json!({
                "sessionId": self.session_info.id.0.as_ref(),
                "joined": false,
            }));
        }
        if polls % HEARTBEAT_EVERY_POLLS == 0 {
            let busy = self.turn_is_running();
            let title = self.peer_title();
            if let Some(Err(error)) =
                network.with_member(|member| member.heartbeat(busy, title, Utc::now()))
            {
                tracing::error!(%error, "peer messaging: the heartbeat was not written; the other sessions see this one as stopped until one is");
            }
        }
        let poll = match network.with_member(|member| member.poll()) {
            Some(Ok(poll)) => poll,
            Some(Err(error)) => {
                tracing::error!(%error, "peer messaging: the inbox and the board could not be read; the next poll tries again");
                return None;
            }
            None => return None,
        };
        self.deliver_peer_poll(&poll);
        Some(self.peer_status(network, &poll))
    }

    /// Hand a poll to the model. A direct message goes the way a subagent's
    /// message does: it joins the running turn, or it wakes an idle session.
    /// A board notice never starts a turn.
    pub(super) fn deliver_peer_poll(&self, poll: &Poll) {
        for message in &poll.messages {
            let text = render_peer_message(message);
            let sent = self
                .goal_background
                .session_cmd_tx
                .as_ref()
                .is_some_and(|tx| {
                    tx.send(SessionCommand::InterjectWithoutCancel { text })
                        .is_ok()
                });
            if !sent {
                tracing::error!(
                    from = %message.from.handle,
                    "peer messaging: a direct message arrived while the session shut down and was not delivered"
                );
            }
        }
        for notice in &poll.notices {
            self.deliver_reminder_to_main_agent(notice_text(notice));
        }
    }

    /// The title of this session for the roster, from its summary on disk.
    fn peer_title(&self) -> Option<String> {
        let path =
            crate::session::persistence::session_dir(&self.session_info).join("summary.json");
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice::<crate::session::persistence::Summary>(&bytes)
            .ok()?
            .display_title_opt()
    }

    /// What the pager shows for the seat after a poll.
    fn peer_status(&self, network: &PeerNetwork, poll: &Poll) -> serde_json::Value {
        let (handle, peers) = network
            .with_member(|member| {
                (
                    member.me().handle.clone(),
                    member.peers(Utc::now()).map_or(0, |peers| peers.len()),
                )
            })
            .unwrap_or_default();
        serde_json::json!({
            "sessionId": self.session_info.id.0.as_ref(),
            "joined": true,
            "handle": handle,
            "peers": peers,
            "unreadPosts": poll.unread_posts,
            "directMessages": poll.messages.iter().map(|message| message.from.handle.clone()).collect::<Vec<_>>(),
            "notices": poll.notices.iter().map(notice_title).collect::<Vec<_>>(),
        })
    }

    /// Send `status` to the pager. The pager keeps the last one, so an unchanged status is not sent again.
    pub(super) fn send_peer_status(
        &self,
        status: Option<serde_json::Value>,
        last: &mut Option<serde_json::Value>,
    ) {
        let Some(payload) = status else {
            return;
        };
        if last.as_ref() == Some(&payload) {
            return;
        }
        *last = Some(payload.clone());
        if let Ok(params) = serde_json::value::to_raw_value(&payload) {
            self.notifications
                .gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    PEERS_STATUS_METHOD,
                    params.into(),
                ));
        }
    }
}
