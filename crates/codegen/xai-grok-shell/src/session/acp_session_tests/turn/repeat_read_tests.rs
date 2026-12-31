//! A repeat `read_file` call in a real turn loop against a scripted model.

use super::support::*;
use super::*;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::sse::{
    responses_api_reasoning_then_tool_call_events, responses_api_script_exact,
};
use xai_grok_test_support::{MockInferenceServer, ScriptedResponse};
use xai_grok_tools::implementations::grok_build::read_file::ReadFileTool;
use xai_grok_tools::registry::types::ToolConfig;

fn script_read(server: &MockInferenceServer, path: &str, call_id: &str, offset: usize) {
    let args = serde_json::json!({"target_file": path, "offset": offset, "limit": 20}).to_string();
    server.enqueue_response(
        "/v1/responses",
        ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
            "read",
            call_id,
            "read_file",
            &args,
            "test",
        )),
    );
}

fn script_end(server: &MockInferenceServer) {
    server.enqueue_response(
        "/v1/responses",
        ScriptedResponse::sse(responses_api_script_exact("done", "test")),
    );
}

async fn run_turn(actor: &Arc<SessionActor>, prompt_id: &str) {
    let blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
        "read the file".to_string(),
    ))];
    tokio::time::timeout(
        Duration::from_secs(60),
        actor.handle_prompt(
            prompt_id,
            blocks,
            PromptMode::Agent,
            None,
            None,
            None,
            None,
            true,
            /* send_now */ false,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("turn must finish within timeout")
    .expect("turn must succeed");
}

async fn result_of(actor: &SessionActor, call_id: &str) -> String {
    actor
        .chat_state_handle
        .get_conversation()
        .await
        .iter()
        .find_map(|item| match item {
            ConversationItem::ToolResult(result) if result.tool_call_id == call_id => {
                Some(item.text_content())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {call_id}"))
}

#[tokio::test(flavor = "current_thread")]
async fn a_repeat_read_gets_a_notice_until_the_next_turn() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a.txt");
            let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
            std::fs::write(&file, text).unwrap();
            let path = file.to_str().unwrap();

            let server = MockInferenceServer::start().await.expect("mock server");
            script_read(&server, path, "first", 30);
            script_read(&server, path, "other", 60);
            script_read(&server, path, "repeat", 30);
            script_end(&server);
            script_read(&server, path, "next-turn", 30);
            script_end(&server);

            let (sampler_event_tx, mut sampler_event_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_grok_sampler::SamplingEvent>();
            let sampler_handle = xai_grok_sampler::SamplerActor::spawn(
                xai_grok_sampler::SamplerConfig {
                    api_key: Some("test-key".to_string()),
                    base_url: server.url(),
                    model: "test".to_string(),
                    api_backend: xai_grok_sampler::ApiBackend::Responses,
                    context_window: 256_000,
                    max_retries: Some(0),
                    idle_timeout_secs: Some(30),
                    ..Default::default()
                },
                xai_grok_sampler::RetryPolicy {
                    max_retries: 0,
                    ..Default::default()
                },
                sampler_event_tx,
            );
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            xai_spawn::spawn_local(async move {
                while let Some(msg) = gateway_rx.recv().await {
                    if let xai_acp_lib::AcpClientMessage::SessionNotification(args) = msg {
                        let _ = args.response_tx.send(Ok(()));
                    }
                }
            });
            let (persistence_tx, mut persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            xai_spawn::spawn_local(async move {
                while let Some(msg) = persistence_rx.recv().await {
                    if let PersistenceMsg::FlushAndAck { respond_to } = msg {
                        let _ = respond_to.send(Ok(()));
                    }
                }
            });

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            actor.sampler_handle = sampler_handle;
            arm_tools(&mut actor, vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
            point_model_at(&actor, &server).await;
            let actor = Arc::new(actor);
            let drainer = actor.clone();
            xai_spawn::spawn_local(async move {
                while let Some(event) = sampler_event_rx.recv().await {
                    drainer.handle_sampling_event(event).await;
                }
            });

            run_turn(&actor, "turn-1").await;
            assert!(result_of(&actor, "first").await.contains("line 49"));
            assert!(result_of(&actor, "other").await.contains("line 79"));
            assert_eq!(
                result_of(&actor, "repeat").await,
                format!("You already read lines 30-49 of {path}; they have not changed.")
            );

            run_turn(&actor, "turn-2").await;
            assert!(result_of(&actor, "next-turn").await.contains("line 49"));
        })
        .await;
}
