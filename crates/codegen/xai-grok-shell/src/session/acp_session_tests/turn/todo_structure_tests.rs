//! Structured todos: a call that changes something needs a todo item in progress, and no call waits while a startable item is not in progress.

use super::asap_injection_tests::{
    actor_with_mock_sampler_and_tools, drain_gateway, drain_persistence, user_message_blobs,
};
use super::support::*;
use super::todo_structure::{RULES_MARKER, WAIT_GRACE};
use super::*;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::sse::{
    responses_api_reasoning_then_tool_call_events, responses_api_script_exact,
};
use xai_grok_test_support::{MockInferenceServer, ScriptedResponse};

const REFUSAL: &str = "no todo item is in progress";
const NO_WAIT: &str = "You cannot wait while a top-level todo item is not in progress";

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn enqueue_tool_call(
    server: &MockInferenceServer,
    call_id: &str,
    tool: &str,
    args: serde_json::Value,
) {
    server.enqueue_response(
        "/v1/responses",
        ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
            "thinking",
            call_id,
            tool,
            &args.to_string(),
            "test",
        )),
    );
}

fn enqueue_command(server: &MockInferenceServer, call_id: &str, command: &str) {
    enqueue_tool_call(
        server,
        call_id,
        "run_terminal_command",
        serde_json::json!({ "command": command, "description": "test command" }),
    );
}

fn enqueue_todo_write(server: &MockInferenceServer, call_id: &str, todos: serde_json::Value) {
    enqueue_tool_call(
        server,
        call_id,
        "todo_write",
        serde_json::json!({ "todos": todos }),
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

/// An actor with the bash tool and the todo tool. `structured` turns the rules on.
async fn new_actor(server: &MockInferenceServer, structured: bool) -> Arc<SessionActor> {
    use xai_grok_tools::implementations::grok_build::todo::TodoWriteTool;
    use xai_grok_tools::registry::types::ToolConfig;
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    drain_gateway(gateway_rx);
    let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
    drain_persistence(persistence_rx);
    let actor = actor_with_mock_sampler_and_tools(
        server,
        persistence_tx,
        gateway_tx,
        vec![ToolConfig::for_tool::<TodoWriteTool>()],
    )
    .await;
    actor
        .agent
        .borrow_mut()
        .reminder_policy_mut()
        .todo_structure = structured;
    actor
}

async fn run_turn(actor: &Arc<SessionActor>) -> PromptTurnResult {
    let prompt = vec![acp::ContentBlock::Text(acp::TextContent::new(
        "do the work".to_string(),
    ))];
    tokio::time::timeout(
        Duration::from_secs(120),
        actor.handle_prompt(
            "todo-structure",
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
}

#[tokio::test]
async fn a_call_that_changes_something_fails_until_an_item_is_in_progress() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("todo-structure-gate");
            let refused_marker = dir.join("refused.marker");
            let ran_marker = dir.join("ran.marker");

            enqueue_command(
                &server,
                "call-1",
                &format!("touch {}", refused_marker.display()),
            );
            enqueue_todo_write(
                &server,
                "call-2",
                serde_json::json!([
                    { "id": "marker", "content": "Write the marker", "status": "in_progress" }
                ]),
            );
            enqueue_command(
                &server,
                "call-3",
                &format!("touch {}", ran_marker.display()),
            );
            enqueue_text(&server, "all done");

            let actor = new_actor(&server, true).await;
            let outcome = run_turn(&actor).await;
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 4, "the turn makes every scripted request");
            let first = user_message_blobs(&bodies[0]).join("\n");
            assert!(
                first.contains(RULES_MARKER),
                "the model is told the rules before its first call: {first}"
            );
            assert!(
                bodies[1].to_string().contains(REFUSAL),
                "the call gets the refusal as its result"
            );
            assert!(
                !refused_marker.exists(),
                "a call that changes something does not run with no item in progress"
            );
            assert!(ran_marker.exists(), "the call after the todo_write runs");
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn the_setting_turned_off_lets_a_call_run_with_no_item() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("todo-structure-off");
            let marker = dir.join("ran.marker");

            enqueue_command(&server, "call-1", &format!("touch {}", marker.display()));
            enqueue_text(&server, "all done");

            let actor = new_actor(&server, false).await;
            let outcome = run_turn(&actor).await;
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 2);
            assert!(marker.exists(), "the call runs");
            assert!(
                !user_message_blobs(&bodies[0])
                    .join("\n")
                    .contains(RULES_MARKER),
                "no rules are told when the setting is off"
            );
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn a_command_that_only_reads_runs_with_no_item() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("todo-structure-read");
            std::fs::write(dir.join("visible-probe.txt"), b"x").unwrap();

            enqueue_command(&server, "call-1", &format!("ls {}", dir.display()));
            enqueue_text(&server, "all done");

            let actor = new_actor(&server, true).await;
            let outcome = run_turn(&actor).await;
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 2);
            let result = bodies[1].to_string();
            assert!(!result.contains(REFUSAL), "a read is not refused");
            assert!(
                result.contains("visible-probe.txt"),
                "the command ran and its output reached the model"
            );
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn a_wait_moves_to_the_background_while_a_top_level_item_is_pending() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("todo-structure-wait");
            let release_flag = dir.join("release.flag");

            enqueue_todo_write(
                &server,
                "call-1",
                serde_json::json!([
                    { "id": "build", "content": "Run the long build", "status": "in_progress" },
                    { "id": "notes", "content": "Write the release notes" }
                ]),
            );
            // `notes` can start and is still pending, so this command cannot hold the turn.
            enqueue_command(&server, "call-2", &gated_command(&release_flag));
            // The model ends its turn to wait on the command. That is a wait too.
            enqueue_text(&server, "waiting for the build");
            enqueue_todo_write(
                &server,
                "call-3",
                serde_json::json!([{ "id": "notes", "dependsOn": ["build"] }]),
            );
            enqueue_text(&server, "the notes wait for the build");

            let actor = new_actor(&server, true).await;
            let started = std::time::Instant::now();
            let outcome = run_turn(&actor).await;
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );
            assert!(
                !release_flag.exists(),
                "the turn ended while the command still ran"
            );
            assert!(
                started.elapsed() >= WAIT_GRACE,
                "the command had its grace before it moved"
            );

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 5, "the turn makes every scripted request");
            let moved = bodies[2].to_string();
            assert!(
                moved.contains(NO_WAIT),
                "the result says why the command moved"
            );
            assert!(
                moved.contains("- notes: Write the release notes"),
                "the result names the idle item"
            );
            let stopped = user_message_blobs(&bodies[3]).join("\n");
            assert!(
                stopped.contains("You ended your turn while"),
                "ending the turn to wait is sent back: {stopped}"
            );
            assert!(stopped.contains(NO_WAIT), "{stopped}");
            // With `notes` under `build` nothing at the top level is pending, and the turn may end.
            let last = user_message_blobs(&bodies[4]).join("\n");
            assert_eq!(
                last.matches("You ended your turn while").count(),
                1,
                "the stop is sent back one time: {last}"
            );

            std::fs::write(&release_flag, b"released").unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test]
async fn a_wait_holds_the_turn_when_no_top_level_item_is_pending() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let server = MockInferenceServer::start().await.expect("mock server");
            let dir = scratch_dir("todo-structure-hold");
            let release_flag = dir.join("release.flag");

            enqueue_todo_write(
                &server,
                "call-1",
                serde_json::json!([
                    { "id": "build", "content": "Run the long build", "status": "in_progress" },
                    { "id": "notes", "content": "Write the release notes", "dependsOn": ["build"] }
                ]),
            );
            enqueue_command(&server, "call-2", &gated_command(&release_flag));
            enqueue_text(&server, "all done");

            let actor = new_actor(&server, true).await;
            let releaser = {
                let release_flag = release_flag.clone();
                xai_spawn::spawn_local(async move {
                    tokio::time::sleep(WAIT_GRACE + Duration::from_secs(2)).await;
                    std::fs::write(release_flag, b"released").unwrap();
                })
            };
            let outcome = run_turn(&actor).await;
            assert!(
                outcome.is_ok(),
                "the turn ends without an error: {outcome:?}"
            );
            releaser.await.expect("releaser task");

            let bodies = server.request_bodies();
            assert_eq!(bodies.len(), 3);
            assert!(
                !bodies[2].to_string().contains(NO_WAIT),
                "the command ran in the foreground to its end"
            );
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}
