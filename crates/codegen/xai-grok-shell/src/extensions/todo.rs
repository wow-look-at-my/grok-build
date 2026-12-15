//! `example.invalid/todo` extension handler.

use agent_client_protocol as acp;
use tokio::sync::oneshot;

use super::{ExtResult, parse_params};
use crate::agent::MvpAgent;
use crate::session::{SessionCommand, TodoCaptureError};

#[tracing::instrument(skip_all)]
pub async fn handle(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct TodoRequest {
        session_id: String,
        request: String,
        /// `/TODO`, not `/todo`.
        #[serde(default)]
        urgent: bool,
        /// Names the client's task row for this capture, so progress updates reach it.
        #[serde(default)]
        capture_id: Option<String>,
        /// Optional text and image blocks. Absent is the text-only wire.
        #[serde(default)]
        content: Vec<acp::ContentBlock>,
    }

    let req: TodoRequest = parse_params(args)?;
    tracing::info!("handling /todo capture request");

    let sid: acp::SessionId = req.session_id.clone().into();
    let Some(session) = agent.resident_handle(&sid) else {
        return Err(
            acp::Error::invalid_params().data(format!("session not found: {}", req.session_id))
        );
    };

    let (text_override, images) = super::content::split_content(req.content);
    let (images, omitted) = super::btw::cap_side_question_images(images);
    let mut request = text_override.unwrap_or(req.request);
    if omitted > 0 {
        request.push_str("\n\n");
        request.push_str(&super::btw::side_question_omit_notice(omitted));
    }
    let capture_id = req
        .capture_id
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (tx, rx) = oneshot::channel();
    let _ = session.cmd_tx.send(SessionCommand::TodoCapture {
        request,
        images,
        urgent: req.urgent,
        capture_id: capture_id.clone(),
        respond_to: tx,
    });
    let result = rx
        .await
        .map_err(|_| acp::Error::internal_error().data("session failed to respond"))?;

    match result {
        Ok(outcome) => {
            // A user-added item is work to start, not only a note on the list: with no turn running,
            // nothing else notices it. The capture hands back the reminder text for exactly that case,
            // and it is sent as its own prompt so a turn begins.
            if let Some(reminder) = outcome.wake_reminder.clone() {
                let (wake_tx, wake_rx) = oneshot::channel();
                let enqueued = session
                    .cmd_tx
                    .send(SessionCommand::Prompt {
                        prompt_id: format!("todo-added-{capture_id}"),
                        prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new(
                            reminder,
                        ))],
                        prompt_mode: crate::session::plan_mode::PromptMode::Agent,
                        artifact_upload_ctx: None,
                        client_identifier: None,
                        screen_mode: None,
                        verbatim: true,
                        traceparent: xai_grok_otel::current_traceparent(),
                        json_schema: None,
                        send_now: false,
                        admission: None,
                        tool_overrides_update: None,
                        respond_to: wake_tx,
                        prompt_admitted: None,
                        persist_ack: None,
                        parsed_prompt_tx: None,
                    })
                    .is_ok();
                if enqueued {
                    xai_spawn::spawn(async move {
                        let _ = wake_rx.await;
                    });
                }
            }
            super::to_ext_response(Ok(serde_json::json!({
                "added": outcome.added,
                "toolsUsed": outcome.tools_used,
                "attachments": outcome.attachments,
            })))
        }
        // Model errors take the canonical mapping so a rate limit keeps its
        // typed code and copy, same as `/btw`.
        Err(TodoCaptureError::Sampling(e)) => {
            Err(crate::sampling::error::map_sampling_err_to_acp(e))
        }
        // Everything else is already a readable sentence; `message` alone
        // keeps it out of the `Internal error: "…"` rendering that `data`
        // produces.
        Err(e) => Err(acp::Error::new(
            acp::ErrorCode::InternalError.into(),
            e.to_string(),
        )),
    }
}
