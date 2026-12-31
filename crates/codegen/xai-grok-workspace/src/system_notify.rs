//! Sends a session's tool events to its harness over the hub: a finished background task, a monitor line.

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use xai_grok_tools::notification::AcknowledgedToolNotification;
use xai_grok_tools::notification::types::{FileWritten, ToolNotification, ToolNotificationHandle};
use xai_tool_protocol::{MAX_SYSTEM_NOTIFY_PAYLOAD_BYTES, SessionId, SystemNotifyParams};

use crate::session::{WorkspaceSession, WorkspaceShared};

/// How long the forwarder waits before it sends an event again.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// The task output that still fits when the whole snapshot does not.
const TRIMMED_OUTPUT_BYTES: usize = MAX_SYSTEM_NOTIFY_PAYLOAD_BYTES / 8;

pub(crate) type NotifyChannel = (
    ToolNotificationHandle,
    UnboundedReceiver<AcknowledgedToolNotification>,
);

/// Open the channel only for a session that gets a forwarder. An unread channel blocks every acknowledged event.
pub(crate) fn channel(enabled: bool) -> Option<NotifyChannel> {
    enabled.then(ToolNotificationHandle::acknowledged_channel)
}

/// Start the forwarder of `session`. Does nothing for a session without the channel.
pub(crate) fn start(shared: &Arc<WorkspaceShared>, session: &Arc<WorkspaceSession>) {
    if session.system_notify_handle().is_none() || session.has_system_notify_producers() {
        return;
    }
    let task = xai_spawn::spawn(forward(Arc::downgrade(shared), Arc::downgrade(session)));
    session.set_system_notify_producers(vec![task]);
}

async fn forward(shared: Weak<WorkspaceShared>, session: Weak<WorkspaceSession>) {
    let Some(strong) = session.upgrade() else {
        return;
    };
    let Ok(session_id) = SessionId::new(strong.session_id()) else {
        tracing::error!("the session id is not valid on the hub; its tool events are lost");
        return;
    };
    let Some(mut events) = strong.take_pending_notif_rx().await else {
        return;
    };
    drop(strong);
    while let Some(event) = events.recv().await {
        let result = match event.notification {
            ToolNotification::FileWritten(written) => match session.upgrade() {
                Some(session) => {
                    record_write(&session, written).await;
                    Ok(())
                }
                None => return,
            },
            notification => match payload(notification) {
                Ok(payload) => {
                    send(&shared, &session_id, payload).await;
                    Ok(())
                }
                Err(e) => {
                    tracing::error!(%session_id, "dropped a tool event: {e}");
                    Err(e)
                }
            },
        };
        if let Some(acknowledgement) = event.acknowledgement {
            let _ = acknowledgement.send(result);
        }
    }
}

async fn record_write(session: &WorkspaceSession, written: FileWritten) {
    let tracker = session.file_state_tracker();
    let Some(prompt_index) = tracker.current_prompt_index().await else {
        tracing::warn!(
            path = %written.absolute_path.display(),
            "a file was written outside a prompt; rewind cannot restore it"
        );
        return;
    };
    session.hunk_tracker().record_agent_write(
        written.absolute_path.clone(),
        written.content,
        prompt_index,
        written.previous_content.clone(),
    );
    if written.previous_content.is_some() || written.is_new_file {
        tracker
            .add_before_snapshot_for_prompt(
                prompt_index,
                &written.absolute_path,
                &session.cwd(),
                written.previous_content,
            )
            .await;
    }
}

fn payload(mut notification: ToolNotification) -> Result<serde_json::Value, String> {
    let encode = |n: &ToolNotification| serde_json::to_value(n).map_err(|e| e.to_string());
    let fits = |v: &serde_json::Value| v.to_string().len() <= MAX_SYSTEM_NOTIFY_PAYLOAD_BYTES;
    let value = encode(&notification)?;
    if fits(&value) {
        return Ok(value);
    }
    if let ToolNotification::TaskCompleted(task) = &mut notification {
        // The full output stays in `output_file`, which `read_file` opens on this machine.
        let from = task
            .output
            .ceil_char_boundary(task.output.len().saturating_sub(TRIMMED_OUTPUT_BYTES));
        task.output = task.output.split_off(from);
        task.truncated = true;
        let value = encode(&notification)?;
        if fits(&value) {
            return Ok(value);
        }
    }
    Err("the event is larger than the hub accepts".to_owned())
}

/// Send until the hub takes the event. The hub holds it for a harness that is away.
async fn send(shared: &Weak<WorkspaceShared>, session_id: &SessionId, payload: serde_json::Value) {
    loop {
        let Some(server) = shared.upgrade() else {
            return;
        };
        let sent = match server.hub_server_blocking().await {
            Some(server) => server
                .send_system_notification(
                    session_id.clone(),
                    SystemNotifyParams {
                        payload: payload.clone(),
                        conversation_id_override: None,
                        echo_to_subscribers: false,
                        request_id: None,
                    },
                )
                .await
                .map_err(|e| e.to_string()),
            None => Err("no hub is connected".to_owned()),
        };
        drop(server);
        match sent {
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(%session_id, "a tool event was not delivered, sending it again: {e}");
            }
        }
        tokio::time::sleep(RETRY_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(output: String) -> ToolNotification {
        ToolNotification::TaskCompleted(xai_grok_tools::types::TaskSnapshot {
            output,
            ..crate::system_notify::tests::snapshot()
        })
    }

    fn snapshot() -> xai_grok_tools::types::TaskSnapshot {
        serde_json::from_value(serde_json::json!({
            "task_id": "t1",
            "command": "make",
            "cwd": "/work",
            "start_time": {"secs_since_epoch": 1, "nanos_since_epoch": 0},
            "end_time": null,
            "output": "",
            "output_file": "/tmp/t1.log",
            "truncated": false,
            "exit_code": 0,
            "signal": null,
            "completed": true,
        }))
        .unwrap()
    }

    #[test]
    fn a_large_task_output_is_cut_to_its_end_and_marked() {
        let output = format!("{}end", "é\u{1}".repeat(400_000));
        let value = payload(finished(output)).unwrap();
        assert!(value.to_string().len() <= MAX_SYSTEM_NOTIFY_PAYLOAD_BYTES);
        let ToolNotification::TaskCompleted(task) = serde_json::from_value(value).unwrap() else {
            panic!("the event changed its type");
        };
        assert!(task.truncated);
        assert!(task.output.ends_with("end"));
        assert_eq!(task.exit_code, Some(0));
    }

    #[test]
    fn a_small_task_output_is_sent_whole() {
        let value = payload(finished("done".to_owned())).unwrap();
        let ToolNotification::TaskCompleted(task) = serde_json::from_value(value).unwrap() else {
            panic!("the event changed its type");
        };
        assert_eq!((task.output.as_str(), task.truncated), ("done", false));
    }

    #[test]
    fn the_channel_opens_only_on_request() {
        assert!(channel(false).is_none());
        assert!(channel(true).is_some());
    }
}
