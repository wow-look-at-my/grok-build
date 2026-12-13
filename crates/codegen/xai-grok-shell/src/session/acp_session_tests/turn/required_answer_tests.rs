//! Required-answer mode: a question asked mid-turn fails every tool call until the model replies in text. The question also asked that reply does not end the turn.

use super::asap_injection_tests::{
    actor_with_mock_sampler, drain_gateway, drain_persistence, user_message_blobs,
};
use super::support::*;
use super::*;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::sse::{
    responses_api_reasoning_then_tool_call_events, responses_api_script_exact,
};
use xai_grok_test_support::{
    InferenceEndpoint, InferenceRequestMatcher, MockInferenceServer, ScriptedResponse,
};

const QUESTION: &str = "hey what is REQUIRED_ANSWER_PROBE for?";
const ANSWER: &str = "REQUIRED_ANSWER_PROBE is for the test";

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn enqueue_command(server: &MockInferenceServer, call_id: &str, command: &str) {
    let args = serde_json::json!({ "command": command, "description": "test command" });
    server.enqueue_response(
        "/v1/responses",
        ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
            "thinking",
            call_id,
            "run_terminal_command",
            &args.to_string(),
            "test",
        )),
    );
}

fn enqueue_text(server: &MockInferenceServer, text: &str) {
    server.enqueue_response(
        "/v1/responses",
        ScriptedResponse::sse(responses_api_script_exact(text, "test")),
    );
}

/// A command that runs until `flag` exists.
fn gated_command(flag: &Path) -> String {
    format!(
        "while [ ! -e {} ]; do /bin/sleep 0.05; done",
        flag.display()
    )
}

async fn new_actor(server: &MockInferenceServer) -> Arc<SessionActor> {
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    drain_gateway(gateway_rx);
    let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
    drain_persistence(persistence_rx);
    actor_with_mock_sampler(server, persistence_tx, gateway_tx).await
}

fn start_turn(
    actor: &Arc<SessionActor>,
) -> tokio::task::JoinHandle<PromptTurnResult> {
    let actor = actor.clone();
    xai_spawn::spawn_local(async move {
        let prompt = vec![acp::ContentBlock::Text(acp::TextContent::new(
            "do the work".to_string(),
        ))];
        tokio::time::timeout(
            Duration::from_secs(120),
            actor.handle_prompt(
                "required-answer",
                prompt,
                PromptMode::Agent,
                None,
                None,
                None,
                None,
                true,
                false,
                None,
                None,
                None,
            ),
        )
        .await
        .expect("the turn ends before the timeout")
    })
}

/// Ask `QUESTION` while the first tool call of the turn runs, then let that call end.
async fn ask_during_first_tool_call(
    server: &MockInferenceServer,
    actor: &Arc<SessionActor>,
    release_flag: &Path,
) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.request_bodies().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first model request is sent");
    tokio::time::sleep(Duration::from_millis(200)).await;
    actor.pending_interjections.push(PendingInterjection {
        text: QUESTION.to_string(),
        attachments: vec![],
    });
    std::fs::write(release_flag, b"released").unwrap();
}

#[tokio::test]
async fn a_mid_turn_question_fails_tool_calls_until_the_reply_and_the_turn_goes_on() {
    tokio::task::LocalSet::new()
        .run_until(async {
            crate::util::config::set_required_answer_cache(true);
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("required-answer-on");
            let release_flag = dir.join("release.flag");
            let refused_marker = dir.join("refused.marker");
            let resumed_marker = dir.join("resumed.marker");

            enqueue_command(&server, "call-1", &gated_command(&release_flag));
            // The model ignores the question and calls a tool. The call must fail.
            enqueue_command(
                &server,
                "call-2",
                &format!("touch {}", refused_marker.display()),
            );
            enqueue_text(&server, ANSWER);
            // After the answer the turn goes on, and tools work again.
            enqueue_command(
                &server,
                "call-3",
                &format!("touch {}", resumed_marker.display()),
            );
            enqueue_text(&server, "all done");

            let actor = new_actor(&server).await;
            let turn = start_turn(&actor);
            ask_during_first_tool_call(&server, &actor, &release_flag).await;
            let outcome = turn.await.expect("turn task");
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 5, "the turn makes every scripted request");

            let asked = user_message_blobs(&bodies[1]).join("\n");
            assert!(asked.contains("REQUIRED_ANSWER_PROBE"), "{asked}");
            assert!(
                asked.contains("Every tool call fails until you do"),
                "the question arrives with the rule: {asked}"
            );

            let after_refusal = bodies[2].to_string();
            assert!(
                after_refusal.contains("Not run. The user asked a question"),
                "the tool call gets the failure as its result"
            );
            assert!(
                !refused_marker.exists(),
                "a tool call made before the answer does not run"
            );

            let after_answer = user_message_blobs(&bodies[3]).join("\n");
            assert!(
                after_answer.contains("Continue the work you were doing"),
                "the answer does not end the turn: {after_answer}"
            );
            assert!(
                resumed_marker.exists(),
                "a tool call made after the answer runs"
            );
            assert!(!actor.required_answer.is_owed());
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn the_setting_turned_off_lets_tool_calls_run_after_a_question() {
    tokio::task::LocalSet::new()
        .run_until(async {
            crate::util::config::set_required_answer_cache(false);
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("required-answer-off");
            let release_flag = dir.join("release.flag");
            let marker = dir.join("ran.marker");

            enqueue_command(&server, "call-1", &gated_command(&release_flag));
            enqueue_command(&server, "call-2", &format!("touch {}", marker.display()));
            enqueue_text(&server, "all done");

            let actor = new_actor(&server).await;
            let turn = start_turn(&actor);
            ask_during_first_tool_call(&server, &actor, &release_flag).await;
            let outcome = turn.await.expect("turn task");
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            assert_eq!(server.request_bodies().len(), 3);
            assert!(marker.exists(), "the tool call after the question runs");
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn a_question_after_the_last_reply_gets_an_answer_and_the_turn_ends() {
    tokio::task::LocalSet::new()
        .run_until(async {
            crate::util::config::set_required_answer_cache(true);
            let server = MockInferenceServer::start().await.expect("mock server");
            // The model streams its last reply of the turn. The question arrives during it.
            let mut last_reply = server.expect_response_blocked(
                "last-reply",
                InferenceRequestMatcher::foreground(InferenceEndpoint::Responses),
                ScriptedResponse::sse(responses_api_script_exact("the work is done", "test")),
            );
            enqueue_text(&server, ANSWER);

            let actor = new_actor(&server).await;
            let turn = start_turn(&actor);
            last_reply.wait_blocked().await;
            actor.pending_interjections.push(PendingInterjection {
                text: QUESTION.to_string(),
                attachments: vec![],
            });
            last_reply.release();
            let outcome = turn.await.expect("turn task");
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            // A third request would be the order to continue work that does not exist.
            assert_eq!(server.request_bodies().len(), 2);
            assert!(!actor.required_answer.is_owed());
        })
        .await;
}
