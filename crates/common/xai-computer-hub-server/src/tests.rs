//! Drives the hub with the real SDK on both sides, over loopback sockets.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use xai_computer_hub_sdk::pool::HubConnectionPool;
use xai_computer_hub_sdk::{
    AuthCredential, ClientError, HubNotification, ToolHarness, ToolHarnessBuilder, ToolServer,
    ToolServerBuilder, ToolServerHandler, is_workspace_unavailable,
};
use xai_tool_protocol::{ServerId, SessionId, ToolId};
use xai_tool_runtime::{
    ToolCallContext, ToolError, ToolStream, ToolStreamItem, TypedToolOutput, terminal_only,
};
use xai_tool_types::ToolDescription;

use super::*;

const HARNESS: &str = "harness-secret";
const SERVER: &str = "server-secret";
const LIMIT: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(3600);

fn tool_id(name: &str) -> ToolId {
    ToolId::new(name).unwrap()
}

/// Echoes its arguments.
struct Echo;

/// Reports when a call starts, and when the call is dropped.
struct Hang {
    started: mpsc::UnboundedSender<&'static str>,
}

struct Dropped(mpsc::UnboundedSender<&'static str>);
impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.0.send("dropped");
    }
}

fn describe(name: &str) -> ToolDescription {
    serde_json::from_value(json!({"name": name, "description": name})).unwrap()
}

#[async_trait::async_trait]
impl ToolServerHandler for Echo {
    fn tool_id(&self) -> ToolId {
        tool_id("echo")
    }
    fn description(&self) -> ToolDescription {
        describe("echo")
    }
    async fn handle_call(&self, _: ToolCallContext, args: Value) -> ToolStream<TypedToolOutput> {
        terminal_only(Ok(TypedToolOutput::from_value(tool_id("echo"), args)))
    }
}

#[async_trait::async_trait]
impl ToolServerHandler for Hang {
    fn tool_id(&self) -> ToolId {
        tool_id("hang")
    }
    fn description(&self) -> ToolDescription {
        describe("hang")
    }
    async fn handle_call(&self, _: ToolCallContext, _: Value) -> ToolStream<TypedToolOutput> {
        let started = self.started.clone();
        Box::pin(futures::stream::once(async move {
            let _ = started.send("started");
            let _guard = Dropped(started);
            std::future::pending::<ToolStreamItem<TypedToolOutput>>().await
        }))
    }
}

async fn start_hub(retention: Duration) -> url::Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let secrets = HubSecrets {
        harness: HARNESS.to_owned(),
        tool_server: SERVER.to_owned(),
    };
    tokio::spawn(serve(listener, secrets, retention));
    format!("ws://{addr}{HUB_PATH}").parse().unwrap()
}

fn bearer(secret: &str) -> AuthCredential {
    AuthCredential::headers([("authorization", format!("Bearer {secret}"))]).unwrap()
}

struct Workspace {
    server: ToolServer,
    events: mpsc::UnboundedReceiver<&'static str>,
    unbound: Arc<AtomicBool>,
}

async fn start_workspace(hub: &url::Url) -> Workspace {
    let (started, events) = mpsc::unbounded_channel();
    let unbound = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&unbound);
    let server = ToolServerBuilder::default()
        .pool(HubConnectionPool::new())
        .url(hub.clone())
        .auth(bearer(SERVER))
        .server_id(ServerId::new("box").unwrap())
        .tool(Echo)
        .tool(Hang { started })
        .on_session_unbound(move |_: &SessionId| flag.store(true, Ordering::SeqCst))
        .build()
        .await
        .unwrap();
    let running = server.clone();
    tokio::spawn(async move { running.run().await });
    Workspace {
        server,
        events,
        unbound,
    }
}

async fn harness_with(
    hub: &url::Url,
    session: &str,
    secret: &str,
) -> Result<ToolHarness, ClientError> {
    ToolHarnessBuilder::default()
        .pool(HubConnectionPool::new())
        .url(hub.clone())
        .auth(bearer(secret))
        .session(SessionId::new(session).unwrap())
        .build()
        .await
}

async fn bound_harness(hub: &url::Url, session: &str) -> ToolHarness {
    let harness = harness_with(hub, session, HARNESS).await.unwrap();
    let tools = harness
        .session_bind("box", Some("/work"), None)
        .await
        .unwrap();
    let mut names: Vec<String> = tools.into_iter().map(|tool| tool.name).collect();
    names.sort();
    assert_eq!(names, ["echo", "hang"]);
    harness
}

async fn call(harness: &ToolHarness, name: &str, args: Value) -> Result<Value, ToolError> {
    let mut stream = harness
        .call(tool_id(name), args, ToolCallContext::default())
        .await;
    loop {
        match stream.next().await.expect("a terminal item") {
            ToolStreamItem::Progress(_) => {}
            ToolStreamItem::Terminal(result) => return result.map(|output| output.value),
        }
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, future).await.expect("in time")
}

async fn eventually(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !holds() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_call_reaches_the_bound_server_and_comes_back() {
    let hub = start_hub(LONG).await;
    let _workspace = start_workspace(&hub).await;
    let first = bound_harness(&hub, "first").await;
    let second = bound_harness(&hub, "second").await;
    let (a, b) = within(async {
        tokio::join!(
            call(&first, "echo", json!({"from": "first"})),
            call(&second, "echo", json!({"from": "second"})),
        )
    })
    .await;
    assert_eq!(a.unwrap(), json!({"from": "first"}));
    assert_eq!(b.unwrap(), json!({"from": "second"}));
    let listed = within(first.query_remote_tools()).await.unwrap();
    assert_eq!(listed.tools.len(), 2);
    assert_eq!(listed.workspace_bound, Some(true));
    let servers = within(first.list_servers()).await.unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].server_id.as_str(), "box");
}

#[tokio::test]
async fn an_unbound_session_reports_that_the_workspace_is_unavailable() {
    let hub = start_hub(LONG).await;
    let harness = harness_with(&hub, "lonely", HARNESS).await.unwrap();
    let error = within(call(&harness, "echo", json!({}))).await.unwrap_err();
    assert!(is_workspace_unavailable(&error), "{error}");
    within(harness.session_bind("box", None, None))
        .await
        .expect_err("no server has this id");
}

#[tokio::test]
async fn a_wrong_secret_is_refused() {
    let hub = start_hub(LONG).await;
    let refused = within(harness_with(&hub, "intruder", "guess")).await;
    assert!(matches!(
        refused,
        Err(ClientError::HandshakeAuthFailed { status: 401, .. })
    ));
}

#[tokio::test]
async fn the_harness_secret_cannot_register_a_tool_server() {
    let hub = start_hub(LONG).await;
    let _workspace = start_workspace(&hub).await;
    let impostor = ToolServerBuilder::default()
        .pool(HubConnectionPool::new())
        .url(hub.clone())
        .auth(bearer(HARNESS))
        .server_id(ServerId::new("box").unwrap())
        .tool(Echo)
        .build();
    let joined = tokio::time::timeout(Duration::from_secs(2), impostor).await;
    assert!(!matches!(joined, Ok(Ok(_))), "the impostor registered");
    let harness = bound_harness(&hub, "victim").await;
    assert_eq!(
        within(call(&harness, "echo", json!({"n": 1})))
            .await
            .unwrap(),
        json!({"n": 1})
    );
}

#[tokio::test]
async fn a_server_that_leaves_fails_the_calls_it_owes() {
    let hub = start_hub(LONG).await;
    let mut workspace = start_workspace(&hub).await;
    let harness = bound_harness(&hub, "cut-off").await;
    let pending = tokio::spawn({
        let harness = harness.clone();
        async move { call(&harness, "hang", json!({})).await }
    });
    assert_eq!(within(workspace.events.recv()).await, Some("started"));
    workspace.server.shutdown().await.unwrap();
    drop(workspace.server);
    let result = within(pending).await.unwrap();
    assert!(result.is_err(), "{result:?}");
}

#[tokio::test]
async fn a_harness_that_leaves_cancels_its_call() {
    let hub = start_hub(LONG).await;
    let mut workspace = start_workspace(&hub).await;
    let harness = bound_harness(&hub, "leaver").await;
    let pending = tokio::spawn(async move { call(&harness, "hang", json!({})).await });
    assert_eq!(within(workspace.events.recv()).await, Some("started"));
    pending.abort();
    assert_eq!(within(workspace.events.recv()).await, Some("dropped"));
    assert!(!workspace.unbound.load(Ordering::SeqCst));
}

#[tokio::test]
async fn an_event_for_an_absent_harness_arrives_when_it_binds_again() {
    let hub = start_hub(LONG).await;
    let workspace = start_workspace(&hub).await;
    let harness = bound_harness(&hub, "away").await;
    let mut events = harness.subscribe_notifications().await.unwrap();
    let notify = |n: u32| {
        workspace.server.send_system_notification(
            SessionId::new("away").unwrap(),
            serde_json::from_value(json!({"payload": {"n": n}})).unwrap(),
        )
    };
    let number = |event: Option<HubNotification>| match event {
        Some(HubNotification::Unknown { method, params }) if method == "system.notify" => {
            params["payload"]["n"].as_u64().unwrap()
        }
        other => panic!("expected a tool event, got {other:?}"),
    };
    notify(1).await.unwrap();
    assert_eq!(number(within(events.recv()).await), 1);
    drop(events);
    drop(harness);
    tokio::time::sleep(Duration::from_millis(300)).await;
    notify(2).await.unwrap();
    notify(3).await.unwrap();
    let harness = harness_with(&hub, "away", HARNESS).await.unwrap();
    let mut events = harness.subscribe_notifications().await.unwrap();
    harness.session_bind("box", None, None).await.unwrap();
    assert_eq!(number(within(events.recv()).await), 2);
    assert_eq!(number(within(events.recv()).await), 3);
}

#[tokio::test]
async fn an_abandoned_session_is_unbound_after_the_retention() {
    let hub = start_hub(Duration::from_millis(200)).await;
    let workspace = start_workspace(&hub).await;
    let harness = bound_harness(&hub, "gone").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !workspace.unbound.load(Ordering::SeqCst),
        "a held session stays bound"
    );
    drop(harness);
    eventually("the session is unbound", || {
        workspace.unbound.load(Ordering::SeqCst)
    })
    .await;
}
