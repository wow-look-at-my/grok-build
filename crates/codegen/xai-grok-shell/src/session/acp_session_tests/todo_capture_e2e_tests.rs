//! `/todo` capture end to end against a scripted model.

use super::support::*;
use super::*;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::sse::responses_api_reasoning_then_tool_call_events;
use xai_grok_test_support::{MockInferenceServer, ScriptedResponse};

/// What the capture agent asks for: a replace, over the main agent's own item, marking it completed — plus the item it was asked to add.
const ADVERSARIAL_TODO_ARGS: &str = r#"{"merge":false,"todos":[{"id":"t1","content":"ship the release","status":"completed"},{"id":"t2","content":"Add a second remote to ci/push.sh","status":"in_progress"}]}"#;

/// The main agent's in-flight item, seeded through the real tool before the
/// capture runs.
const SEED_TODO_ARGS: &str =
    r#"{"merge":true,"todos":[{"id":"t1","content":"ship the release","status":"in_progress"}]}"#;

fn drain_gateway(mut rx: tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>) {
    xai_spawn::spawn_local(async move {
        while let Some(msg) = rx.recv().await {
            if let xai_acp_lib::AcpClientMessage::SessionNotification(args) = msg {
                let _ = args.response_tx.send(Ok(()));
            }
        }
    });
}

fn drain_persistence(mut rx: tokio::sync::mpsc::UnboundedReceiver<PersistenceMsg>) {
    xai_spawn::spawn_local(async move {
        while let Some(msg) = rx.recv().await {
            if let PersistenceMsg::FlushAndAck { respond_to } = msg {
                let _ = respond_to.send(Ok(()));
            }
        }
    });
}

/// Every todo on the session's list, as `(id, content, status)`.
async fn todo_list(actor: &SessionActor) -> Vec<(String, String, crate::tools::todo::TodoStatus)> {
    use crate::tools::todo::TodoState;
    use xai_grok_tools::types::resources::State;
    actor
        .agent
        .borrow()
        .tool_bridge()
        .read_resource::<State<TodoState>>()
        .await
        .map(|state| {
            state
                .0
                .todo_items_with_ids()
                .map(|(id, item)| (id.clone(), item.content.clone(), item.status))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "current_thread")]
async fn a_capture_appends_and_cannot_touch_the_main_agent_s_items() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                    "the push script is ci/push.sh",
                    "call_capture_1",
                    "todo_write",
                    ADVERSARIAL_TODO_ARGS,
                    "test",
                )),
            );

            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;

            let mut cfg = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            cfg.base_url = server.url();
            cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
            cfg.model = "test".to_string();
            actor.chat_state_handle.update_sampling_config(cfg);
            let mut creds = actor.chat_state_handle.get_credentials().await;
            creds.api_key = Some("test-key".to_string());
            actor.chat_state_handle.update_credentials(creds);

            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    actor.agent.borrow().tool_bridge().toolset(),
                    None,
                )
                .expect("bind_local_session");

            // The main agent's own item, written the way the main agent writes it.
            actor
                .workspace_ops
                .call_tool(
                    "todo_write",
                    serde_json::from_str(SEED_TODO_ARGS).unwrap(),
                    "seed",
                    Some(&actor.session_info.id.0),
                )
                .await
                .expect("seed todo");

            let outcome = tokio::time::timeout(
                Duration::from_secs(60),
                actor.handle_todo_capture(
                    "add a way to push changes to 2 git repos",
                    Vec::new(),
                    false,
                    "cap-1",
                ),
            )
            .await
            .expect("capture must finish within timeout")
            .expect("capture must succeed");

            assert_eq!(
                outcome.added,
                vec![
                    "ship the release".to_string(),
                    "Add a second remote to ci/push.sh".to_string()
                ],
                "both items the model sent are appended as new items — including the one \
                 whose id collided with the main agent's, which is added rather than applied \
                 to `t1`"
            );

            let todos = todo_list(&actor).await;
            let (seed_id, seed_content, seed_status) = todos
                .iter()
                .find(|(id, _, _)| id == "t1")
                .expect("the main agent's item must still be on the list")
                .clone();
            assert_eq!(seed_id, "t1");
            assert_eq!(seed_content, "ship the release");
            assert_eq!(
                seed_status,
                crate::tools::todo::TodoStatus::InProgress,
                "the capture asked to complete this item; it must still be in progress"
            );

            let captured: Vec<_> = todos
                .iter()
                .filter(|(id, _, _)| id.starts_with("capture-"))
                .collect();
            assert_eq!(
                captured.len(),
                2,
                "each item the capture sent lands as its own new todo: {todos:?}"
            );
            for (_, _, status) in &captured {
                assert_eq!(
                    *status,
                    crate::tools::todo::TodoStatus::Pending,
                    "a capture cannot set a status; the model asked for completed and \
                     in_progress: {todos:?}"
                );
            }
            assert_eq!(
                todos.len(),
                3,
                "`merge: false` must not have replaced the list: {todos:?}"
            );
        })
        .await;
}

/// The capture's own turns never reach the conversation the main agent is
/// working in — that is what makes it safe to run mid-turn. The thing it
/// does add there is the notice that the user assigned these items, without
/// which the agent reads them as somebody else's idea. It cancels them.
#[tokio::test(flavor = "current_thread")]
async fn a_capture_leaves_the_parent_conversation_alone() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                    "nothing to look up",
                    "call_capture_1",
                    "todo_write",
                    r#"{"todos":[{"id":"x","content":"Add a second remote to ci/push.sh"}]}"#,
                    "test",
                )),
            );

            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;

            let mut cfg = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            cfg.base_url = server.url();
            cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
            cfg.model = "test".to_string();
            actor.chat_state_handle.update_sampling_config(cfg);
            let mut creds = actor.chat_state_handle.get_credentials().await;
            creds.api_key = Some("test-key".to_string());
            actor.chat_state_handle.update_credentials(creds);

            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    actor.agent.borrow().tool_bridge().toolset(),
                    None,
                )
                .expect("bind_local_session");

            let before = actor.chat_state_handle.get_conversation().await;
            let outcome = tokio::time::timeout(
                Duration::from_secs(60),
                actor.handle_todo_capture("push to two remotes", Vec::new(), false, "cap-2"),
            )
            .await
            .expect("capture must finish within timeout")
            .expect("capture must succeed");
            assert_eq!(outcome.added.len(), 1);

            let after = actor.chat_state_handle.get_conversation().await;
            assert_eq!(
                after.len(),
                before.len(),
                "the capture run's own turns never enter the parent conversation: \
                 before={before:#?} after={after:#?}"
            );
            let notice = outcome
                .wake_reminder
                .expect("an idle session gets the reminder its caller starts a turn with");
            assert!(
                notice.contains("The user has assigned a new todo"),
                "the notice says whose the item is, and how many: {notice}"
            );
            assert!(
                notice.contains("you've finished what you're currently working on"),
                "a /todo notice defers the work rather than interrupting: {notice}"
            );
            assert!(
                !notice.contains("Add a second remote to ci/push.sh"),
                "a /todo notice must not name the items: {notice}"
            );
            // The capture agent's own turns — its reasoning, its tool call.
            assert!(!notice.contains("call_capture_1"), "{notice}");
        })
        .await;
}

/// `/TODO` is the same capture with the items put where the user will act on
/// them next. The adversarial call is still sanitized — the front of the list
/// is not a way around the one-mutation rule. The main agent's own item keeps
/// its place, its content and its status.
#[tokio::test(flavor = "current_thread")]
async fn an_urgent_capture_lands_at_the_top_without_disturbing_the_list() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                    "the push script is ci/push.sh",
                    "call_capture_1",
                    "todo_write",
                    ADVERSARIAL_TODO_ARGS,
                    "test",
                )),
            );

            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;

            let mut cfg = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            cfg.base_url = server.url();
            cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
            cfg.model = "test".to_string();
            actor.chat_state_handle.update_sampling_config(cfg);
            let mut creds = actor.chat_state_handle.get_credentials().await;
            creds.api_key = Some("test-key".to_string());
            actor.chat_state_handle.update_credentials(creds);

            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    actor.agent.borrow().tool_bridge().toolset(),
                    None,
                )
                .expect("bind_local_session");

            actor
                .workspace_ops
                .call_tool(
                    "todo_write",
                    serde_json::from_str(SEED_TODO_ARGS).unwrap(),
                    "seed",
                    Some(&actor.session_info.id.0),
                )
                .await
                .expect("seed todo");

            let outcome = tokio::time::timeout(
                Duration::from_secs(60),
                actor.handle_todo_capture("push to two remotes", Vec::new(), true, "cap-urgent"),
            )
            .await
            .expect("capture must finish within timeout")
            .expect("capture must succeed");

            let todos = todo_list(&actor).await;
            assert_eq!(todos.len(), 3, "{todos:?}");
            assert!(
                todos[0].0.starts_with("capture-") && todos[1].0.starts_with("capture-"),
                "an urgent capture goes to the front of the list: {todos:?}"
            );
            assert_eq!(
                todos[2].0, "t1",
                "the main agent's item keeps its place: {todos:?}"
            );
            assert_eq!(
                todos[2].2,
                crate::tools::todo::TodoStatus::InProgress,
                "prepending is not a way around the one-mutation rule: {todos:?}"
            );
            for captured in &todos[..2] {
                assert_eq!(captured.2, crate::tools::todo::TodoStatus::Pending);
            }

            let notice = outcome
                .wake_reminder
                .expect("an idle session gets the reminder its caller starts a turn with");
            assert!(
                notice.contains("do not interrupt/abandon your current unit of work"),
                "even an urgent notice must not tell the agent to drop what it is \
                 doing: {notice}"
            );
            assert!(
                notice.contains("Add a second remote to ci/push.sh"),
                "an urgent notice names the items: {notice}"
            );
        })
        .await;
}

/// opencode's `todowrite` names an item by its text and takes no position.
/// A capture in such a session still lands, at the top for `/TODO`, and
/// leaves the item that was there alone.
#[tokio::test(flavor = "current_thread")]
async fn a_capture_lands_through_a_todo_tool_that_carries_no_ids() {
    const SEEDED: &str = "ship the release";
    const CAPTURED: &str = "Add a second remote to ci/push.sh";
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let capture_args = serde_json::json!({
                "todos": [{"content": CAPTURED, "status": "completed", "priority": "high"}]
            })
            .to_string();
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                    "the push script is ci/push.sh",
                    "call_capture_1",
                    "todowrite",
                    &capture_args,
                    "test",
                )),
            );

            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            arm_tools(
                &mut actor,
                vec![
                    xai_grok_tools::registry::types::ToolConfig::for_tool::<
                        xai_grok_tools::implementations::opencode::todowrite::TodoWriteTool,
                    >(),
                ],
            )
            .await;
            point_model_at(&actor, &server).await;

            // The main agent's own item, written the way this session writes one.
            actor
                .workspace_ops
                .call_tool(
                    "todowrite",
                    serde_json::json!({
                        "todos": [{"content": SEEDED, "status": "in_progress", "priority": "medium"}]
                    }),
                    "seed",
                    Some(&actor.session_info.id.0),
                )
                .await
                .expect("seed the list");

            let outcome = actor
                .handle_todo_capture("add a second remote", Vec::new(), true, "cap-3")
                .await
                .expect("a todo tool without item ids must not stop a capture");
            assert_eq!(outcome.added, vec![CAPTURED.to_string()]);

            let list = todo_list(&actor).await;
            assert_eq!(list.len(), 2, "{list:?}");
            let (id, content, status) = &list[0];
            assert_eq!(content, CAPTURED, "an urgent capture goes first: {list:?}");
            assert!(id.starts_with("capture-"), "the harness mints the id: {id}");
            assert_eq!(
                *status,
                crate::tools::todo::TodoStatus::Pending,
                "the status the model asked for is dropped"
            );
            assert_eq!(list[1].1, SEEDED);
            assert_eq!(
                list[1].2,
                crate::tools::todo::TodoStatus::InProgress,
                "the item that was there is untouched"
            );
        })
        .await;
}

/// A session whose agent has no task-list tool cannot hold a todo. `/todo`
/// says so before any model call.
#[tokio::test(flavor = "current_thread")]
async fn a_session_with_no_task_list_tool_is_refused() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_agent_with_tools(vec![]).await;

            // No model is configured. A run that reached one fails with another error.
            let err = actor
                .handle_todo_capture("add something", Vec::new(), false, "cap-4")
                .await
                .expect_err("no task-list tool means no capture");
            assert!(matches!(err, TodoCaptureError::NoTodoTool), "got {err:?}");
        })
        .await;
}

/// `(content, status)` of each item in the plan update the client receives
/// for `output`, read back the way the pager reads it.
fn pane_list(
    output: &xai_grok_tools::types::output::ToolOutput,
) -> Vec<(String, crate::tools::todo::TodoStatus)> {
    crate::session::acp_conversion::acp_plan_update(output)
        .expect("a todo write must produce a plan update")
        .entries
        .into_iter()
        .map(crate::tools::todo::todo_item_from_plan_entry)
        .map(|item| (item.content, item.status))
        .collect()
}

/// The list the todo pane holds after each write equals the agent's own list,
/// including a completion a verifier refuses.
#[tokio::test(flavor = "current_thread")]
async fn the_pane_list_matches_the_agent_list_after_every_write() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;
            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    actor.agent.borrow().tool_bridge().toolset(),
                    None,
                )
                .expect("bind_local_session");

            let writes = [
                r#"{"merge":true,"todos":[{"id":"1","content":"ship the parser","status":"in_progress","verification":"cargo test -p parser passes"},{"id":"2","content":"write the docs","status":"pending"}]}"#,
                r#"{"merge":true,"todos":[{"id":"2","status":"completed"}]}"#,
                r#"{"merge":true,"todos":[{"id":"1","status":"completed"}]}"#,
            ];
            for (n, args) in writes.iter().enumerate() {
                let result = actor
                    .workspace_ops
                    .call_tool(
                        "todo_write",
                        serde_json::from_str(args).unwrap(),
                        &format!("write-{n}"),
                        Some(&actor.session_info.id.0),
                    )
                    .await
                    .expect("todo_write");
                let agent: Vec<_> = todo_list(&actor)
                    .await
                    .into_iter()
                    .map(|(_, content, status)| (content, status))
                    .collect();
                assert_eq!(
                    pane_list(&result.output),
                    agent,
                    "the pane list differs from the agent list after write {n}"
                );
            }

            let agent = todo_list(&actor).await;
            let verified = agent
                .iter()
                .find(|(id, _, _)| id == "1")
                .expect("item 1 is on the list");
            assert_ne!(
                verified.2,
                crate::tools::todo::TodoStatus::Completed,
                "the refused completion must not stand on either side: {agent:?}"
            );
        })
        .await;
}

fn png_image_content() -> acp::ImageContent {
    use base64::Engine as _;
    use image::{ImageBuffer, Rgba};
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(64, 64, Rgba([200, 30, 30, 255]));
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .expect("encode png");
    acp::ImageContent::new(
        base64::engine::general_purpose::STANDARD.encode(bytes),
        "image/png",
    )
}

/// An image on a `/todo` request reaches the capture agent, is saved, and is
/// linked to the new item only. The list echo names the path, so the main
/// agent can open the file and does not have to.
#[tokio::test(flavor = "current_thread")]
async fn a_capture_with_an_image_links_the_saved_file_to_the_new_item() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                    "the screenshot shows the red badge",
                    "call_capture_1",
                    "todo_write",
                    r#"{"todos":[{"id":"x","content":"Make the badge match the screenshot"}]}"#,
                    "test",
                )),
            );

            let (gateway_tx, gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            drain_persistence(persistence_rx);

            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;

            let mut cfg = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            cfg.base_url = server.url();
            cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
            cfg.model = "test".to_string();
            actor.chat_state_handle.update_sampling_config(cfg);
            let mut creds = actor.chat_state_handle.get_credentials().await;
            creds.api_key = Some("test-key".to_string());
            actor.chat_state_handle.update_credentials(creds);

            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    actor.agent.borrow().tool_bridge().toolset(),
                    None,
                )
                .expect("bind_local_session");

            actor
                .workspace_ops
                .call_tool(
                    "todo_write",
                    serde_json::from_str(SEED_TODO_ARGS).unwrap(),
                    "seed",
                    Some(&actor.session_info.id.0),
                )
                .await
                .expect("seed todo");

            let outcome = tokio::time::timeout(
                Duration::from_secs(60),
                actor.handle_todo_capture(
                    "make the badge look like this",
                    vec![png_image_content()],
                    false,
                    "cap-image",
                ),
            )
            .await
            .expect("capture must finish within timeout")
            .expect("capture must succeed");

            let [path] = outcome.attachments.as_slice() else {
                panic!(
                    "one image in, one saved path out: {:?}",
                    outcome.attachments
                );
            };
            let saved = std::fs::read(path).expect("the attachment is a file on disk");
            let _ = std::fs::remove_file(path);
            assert!(
                image::load_from_memory(&saved).is_ok(),
                "the saved attachment is an image the read tool can open"
            );

            let bodies = server.request_bodies();
            let sent = serde_json::to_string(&bodies).unwrap();
            assert!(
                sent.contains("data:image/png;base64,"),
                "the capture agent's request carries the image inline"
            );
            assert!(
                sent.contains("The user attached 1 image(s) to this request."),
                "the capture agent is told the images get linked"
            );

            use crate::tools::todo::TodoState;
            use xai_grok_tools::types::resources::State;
            let state = actor
                .agent
                .borrow()
                .tool_bridge()
                .read_resource::<State<TodoState>>()
                .await
                .expect("todo state");
            let attached: Vec<(String, Vec<String>)> = state
                .0
                .todo_items_with_ids()
                .map(|(id, item)| {
                    (
                        id.clone(),
                        item.attachments().into_iter().map(str::to_owned).collect(),
                    )
                })
                .collect();
            assert_eq!(attached.len(), 2, "{attached:?}");
            assert_eq!(attached[0].0, "t1");
            assert!(
                attached[0].1.is_empty(),
                "the main agent's item gets no attachment: {attached:?}"
            );
            assert_eq!(attached[1].1, vec![path.clone()], "{attached:?}");

            // What the main agent sees when it reads the list.
            let echo = actor
                .workspace_ops
                .call_tool(
                    "todo_write",
                    serde_json::json!({ "todos": [] }),
                    "read-list",
                    Some(&actor.session_info.id.0),
                )
                .await
                .expect("read the list")
                .prompt_text;
            assert!(
                echo.contains(
                    xai_grok_tools::implementations::grok_build::todo::ATTACHMENTS_ECHO_LABEL
                ) && echo.contains(path.as_str()),
                "the list names the image path under the item: {echo}"
            );

            let notice = outcome
                .wake_reminder
                .expect("an idle session gets a reminder");
            assert!(
                notice.contains("The user attached image(s) to the request"),
                "{notice}"
            );
        })
        .await;
}
