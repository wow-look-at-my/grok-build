// stdio_pool_tests.rs holds pending_client.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::super::{HttpConfig, McpClientTimeoutOverrides, PendingTransport};
use super::*;
use agent_client_protocol as acp;

/// A client that waits for its handshake, with no process behind it.
fn pending_client(name: &str) -> McpClient {
    crate::isolate_grok_home_for_tests();
    McpClient::new_with_transport(
        name.to_owned(),
        PendingTransport::Http(HttpConfig::default()),
        None,
        None,
        None,
        None,
        None,
        None,
    )
}

fn unique_key(test: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("{test}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn launch<'a>(args: &'a [String], base_env: &[(&str, &str)], cwd: &str) -> Launch<'a> {
    Launch {
        name: "probe",
        program: "node".to_owned(),
        args,
        configured_env: vec![("B", "2"), ("A", "1")],
        base_env: base_env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        cwd: Some(std::path::PathBuf::from(cwd)),
        share: McpServerShare::Folder,
    }
}

#[test]
fn the_same_launch_has_the_same_key() {
    let args = vec!["server.js".to_owned()];
    let env = [("PATH", "/usr/bin"), ("TOKEN", "abc")];
    assert_eq!(
        launch(&args, &env, "/work/a").key(),
        launch(&args, &env, "/work/a").key()
    );
}

#[test]
fn the_terminal_a_session_started_in_does_not_change_the_key() {
    let args = vec!["server.js".to_owned()];
    let first = [
        ("PATH", "/usr/bin"),
        ("TERM_SESSION_ID", "tab-1"),
        ("TMUX_PANE", "%1"),
        ("VSCODE_IPC_HOOK_CLI", "/tmp/a.sock"),
        ("SHLVL", "2"),
    ];
    let second = [
        ("PATH", "/usr/bin"),
        ("TERM_SESSION_ID", "tab-2"),
        ("TMUX_PANE", "%7"),
        ("VSCODE_IPC_HOOK_CLI", "/tmp/b.sock"),
        ("SHLVL", "5"),
    ];
    assert_eq!(
        launch(&args, &first, "/work/a").key(),
        launch(&args, &second, "/work/a").key()
    );
}

#[test]
fn a_variable_a_server_can_act_on_changes_the_key() {
    let args = vec!["server.js".to_owned()];
    assert_ne!(
        launch(&args, &[("TOKEN", "account-1")], "/work/a").key(),
        launch(&args, &[("TOKEN", "account-2")], "/work/a").key(),
        "two accounts must not share one server process"
    );
}

#[test]
fn the_arguments_change_the_key() {
    let one = vec!["server.js".to_owned()];
    let other = vec!["server.js".to_owned(), "--verbose".to_owned()];
    assert_ne!(
        launch(&one, &[], "/work/a").key(),
        launch(&other, &[], "/work/a").key()
    );
}

#[test]
fn the_folder_changes_the_key_unless_the_server_is_shared_across_the_machine() {
    let args = vec!["server.js".to_owned()];
    assert_ne!(
        launch(&args, &[], "/work/a").key(),
        launch(&args, &[], "/work/b").key()
    );
    let machine = |cwd| Launch {
        share: McpServerShare::Machine,
        ..launch(&args, &[], cwd)
    };
    assert_eq!(machine("/work/a").key(), machine("/work/b").key());
}

#[test]
fn the_order_of_the_configured_variables_does_not_change_the_key() {
    let args = vec!["server.js".to_owned()];
    let reordered = Launch {
        configured_env: vec![("A", "1"), ("B", "2")],
        ..launch(&args, &[], "/work/a")
    };
    assert_eq!(launch(&args, &[], "/work/a").key(), reordered.key());
}

#[tokio::test]
async fn sessions_that_ask_for_one_key_share_one_spawn() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("shared");
    let spawn = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        assert!(on_pool_thread(), "the spawn must run on the pool's runtime");
        Ok(pending_client("probe"))
    };
    let (first, second) = tokio::join!(
        acquire(key.clone(), None, spawn),
        acquire(key.clone(), None, spawn)
    );
    let ((first, _first_lease), (second, _second_lease)) =
        (first.expect("first"), second.expect("second"));
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 1);
    assert!(!on_pool_thread(), "the test itself runs on its own runtime");
}

#[tokio::test]
async fn another_key_gets_its_own_spawn() {
    let spawn = || async { Ok(pending_client("probe")) };
    let (first, _first_lease) = acquire(unique_key("own"), None, spawn)
        .await
        .expect("first");
    let (second, _second_lease) = acquire(unique_key("own"), None, spawn)
        .await
        .expect("second");
    assert!(!Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn the_connection_ends_with_its_last_client_and_the_next_session_starts_a_new_one() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("ends");
    let spawn = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    let first = acquire(key.clone(), None, spawn).await.expect("first");
    let first_id = first.0.client_id;
    drop(first);
    let (second, _lease) = acquire(key, None, spawn).await.expect("second");
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
    assert_ne!(second.client_id, first_id);
}

#[tokio::test]
async fn a_connection_whose_last_session_left_is_replaced_while_a_client_still_holds_it() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("retired");
    let spawn = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    let (first, first_lease) = acquire(key.clone(), None, spawn).await.expect("first");
    let (same, same_lease) = acquire(key.clone(), None, spawn).await.expect("same");
    assert!(Arc::ptr_eq(&first, &same));
    drop(first_lease);
    assert!(!first.is_retired(), "one session still uses the connection");
    drop(same_lease);
    assert!(first.is_retired());
    let (second, _lease) = acquire(key, None, spawn).await.expect("second");
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_session_that_closed_its_process_scope_gives_up_its_lease() {
    let key = unique_key("scope");
    let spawn = || async { Ok(pending_client("probe")) };
    let (left, stays) = (ProcessScope::new(), ProcessScope::new());
    let (core, _left_lease) = acquire(key.clone(), Some(left.clone()), spawn)
        .await
        .expect("first");
    let (_, _stays_lease) = acquire(key, Some(stays.clone()), spawn)
        .await
        .expect("second");
    left.kill_all();
    reap_closed_scopes();
    assert!(
        !core.is_retired(),
        "the other session still uses the connection"
    );
    stays.kill_all();
    reap_closed_scopes();
    assert!(core.is_retired());
}

#[tokio::test]
async fn the_server_process_stops_when_its_last_session_leaves() {
    let key = unique_key("stops");
    let (core, first) = acquire(key.clone(), None, silent_stdio_client)
        .await
        .expect("the process starts");
    let (_, second) = acquire(key, None, silent_stdio_client)
        .await
        .expect("the second session shares it");
    let exited = || async {
        match &mut *core.state.lock().await {
            ClientState::Pending(PendingTransport::Stdio(process)) => process
                .child
                .as_mut()
                .expect("the process handle is kept")
                .try_wait()
                .expect("the process can be polled")
                .is_some(),
            _ => panic!("no handshake ran, so the process is still pending"),
        }
    };
    drop(first);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !exited().await,
        "the process must run while one session uses it"
    );
    drop(second);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !exited().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the process must stop with its last session"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_connection_that_failed_its_handshake_is_replaced() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("failed");
    let spawn = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    let (first, _first_lease) = acquire(key.clone(), None, spawn).await.expect("first");
    *first.state.lock().await = ClientState::Empty;
    let (second, _second_lease) = acquire(key, None, spawn).await.expect("second");
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_failed_spawn_is_an_error_and_the_next_session_tries_again() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("spawn-error");
    let failing = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Err(McpError::ClientError("the test fails the spawn".to_owned()))
    };
    assert!(acquire(key.clone(), None, failing).await.is_err());
    let working = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    assert!(acquire(key, None, working).await.is_ok());
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn every_session_of_a_connection_gets_its_events() {
    let (core, _lease) = acquire(unique_key("events"), None, || async {
        Ok(pending_client("probe"))
    })
    .await
    .expect("the connection starts");
    let overrides = McpClientTimeoutOverrides::default();
    let first = McpClient::pooled_view(&core, "probe".to_owned(), Some(&overrides), None);
    let second = McpClient::pooled_view(&core, "probe".to_owned(), Some(&overrides), None);
    let silent = McpClient::pooled_view(&core, "probe".to_owned(), Some(&overrides), None);
    let (first_tx, mut first_rx) = tokio::sync::mpsc::unbounded_channel();
    let (second_tx, mut second_rx) = tokio::sync::mpsc::unbounded_channel();
    first.set_event_tx(Some(first_tx));
    second.set_event_tx(Some(second_tx));
    assert_eq!(first.client_id(), second.client_id());

    let sender = core
        .fanout
        .lock()
        .clone()
        .expect("the connection has a sender");
    sender
        .send(McpClientEvent::ToolsChanged {
            server: "probe".into(),
        })
        .expect("the forwarder runs");
    for receiver in [&mut first_rx, &mut second_rx] {
        let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("each session gets the event")
            .expect("the channel stays open");
        assert!(matches!(event, McpClientEvent::ToolsChanged { .. }));
    }
    drop(silent);
}

#[tokio::test]
async fn a_session_hears_a_failed_handshake_before_its_call_returns() {
    let (core, _lease) = acquire(unique_key("handshake-fails"), None, || async {
        Ok(pending_client("probe"))
    })
    .await
    .expect("the connection starts");
    let view = McpClient::pooled_view(&core, "probe".to_owned(), None, None);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    view.set_event_tx(Some(tx));
    // The fixture names no URL, so the handshake fails.
    assert!(view.ensure_initialized().await.is_err());
    assert!(
        matches!(rx.try_recv(), Ok(McpClientEvent::HandshakeFailed { .. })),
        "the session's own sender must hold the outcome when the call returns"
    );
}

/// A server that starts and never answers `initialize`.
async fn silent_stdio_client() -> Result<McpClient, McpError> {
    crate::isolate_grok_home_for_tests();
    let writer = xai_grok_session_events::EventWriter::noop();
    let ctx = super::super::McpSpawnCtx::standalone(&writer);
    let server = acp::McpServer::Stdio(
        acp::McpServerStdio::new("silent".to_owned(), "sleep")
            .args(vec!["300".to_owned()])
            .env(vec![]),
    );
    super::super::start_mcp_server(server, None, None, None, &ctx).await
}

#[tokio::test]
async fn a_handshake_that_no_session_waits_for_stops_and_frees_the_server() {
    let (core, _lease) = acquire(unique_key("abandoned"), None, silent_stdio_client)
        .await
        .expect("the process starts");
    let view = McpClient::pooled_view(&core, "silent".to_owned(), None, None);
    {
        let handshake = view.ensure_initialized();
        tokio::pin!(handshake);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), handshake.as_mut())
                .await
                .is_err(),
            "the server never answers, so the handshake still runs"
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(&*core.state.lock().await, ClientState::Empty) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the abandoned handshake must stop and give up its process"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_handshake_goes_on_while_one_session_still_waits() {
    let (core, _lease) = acquire(unique_key("still-waited"), None, silent_stdio_client)
        .await
        .expect("the process starts");
    let leaves = McpClient::pooled_view(&core, "silent".to_owned(), None, None);
    let stays = McpClient::pooled_view(&core, "silent".to_owned(), None, None);
    let staying = stays.ensure_initialized();
    tokio::pin!(staying);
    {
        let leaving = leaves.ensure_initialized();
        tokio::pin!(leaving);
        let both = async {
            let _ = tokio::join!(staying.as_mut(), leaving.as_mut());
        };
        assert!(
            tokio::time::timeout(Duration::from_millis(300), both)
                .await
                .is_err()
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), staying.as_mut())
            .await
            .is_err(),
        "the remaining session still waits for the same handshake"
    );
    assert!(
        matches!(&*core.state.lock().await, ClientState::Initializing),
        "the handshake must still run for the session that stayed"
    );
}

#[tokio::test]
async fn a_session_that_left_gets_no_more_events_and_the_others_still_do() {
    let (core, _lease) = acquire(unique_key("left"), None, || async {
        Ok(pending_client("probe"))
    })
    .await
    .expect("the connection starts");
    let gone = McpClient::pooled_view(&core, "probe".to_owned(), None, None);
    let stays = McpClient::pooled_view(&core, "probe".to_owned(), None, None);
    let (gone_tx, gone_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stays_tx, mut stays_rx) = tokio::sync::mpsc::unbounded_channel();
    gone.set_event_tx(Some(gone_tx));
    stays.set_event_tx(Some(stays_tx));
    drop(gone);
    drop(gone_rx);

    let sender = core
        .fanout
        .lock()
        .clone()
        .expect("the connection has a sender");
    sender
        .send(McpClientEvent::Ready {
            server: "probe".into(),
        })
        .expect("the forwarder runs");
    let event = tokio::time::timeout(Duration::from_secs(10), stays_rx.recv())
        .await
        .expect("the remaining session gets the event")
        .expect("the channel stays open");
    assert!(matches!(event, McpClientEvent::Ready { .. }));
}
