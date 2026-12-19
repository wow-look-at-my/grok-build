//! The command channels of the running subagent sessions.

use crate::session::SessionCommand;
use tokio::sync::mpsc::{UnboundedSender, WeakUnboundedSender};

static CHILDREN: parking_lot::Mutex<Vec<WeakUnboundedSender<SessionCommand>>> =
    parking_lot::Mutex::new(Vec::new());

/// Record a subagent session. The entry goes away after the session drops its channel.
pub(crate) fn register(cmd_tx: &UnboundedSender<SessionCommand>) {
    let mut children = CHILDREN.lock();
    children.retain(|child| child.upgrade().is_some());
    children.push(cmd_tx.downgrade());
}

/// Send the command from `command` to every running subagent session. Returns how many took it.
pub(crate) fn send_each(command: impl Fn() -> SessionCommand) -> u32 {
    let live: Vec<_> = {
        let mut children = CHILDREN.lock();
        children.retain(|child| child.upgrade().is_some());
        children
            .iter()
            .filter_map(|child| child.upgrade())
            .collect()
    };
    let mut sent = 0;
    for child in live {
        if child.send(command()).is_ok() {
            sent += 1;
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reload_reaches_a_live_child_and_skips_a_dropped_one() {
        let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel();
        let (dropped_tx, dropped_rx) = tokio::sync::mpsc::unbounded_channel();
        register(&live_tx);
        register(&dropped_tx);
        drop(dropped_tx);
        drop(dropped_rx);
        send_each(|| SessionCommand::ReloadThinkingSummaries);
        assert!(matches!(
            live_rx.try_recv(),
            Ok(SessionCommand::ReloadThinkingSummaries)
        ));
    }
}
