// stdio_pool_tests.rs holds pending_client.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::super::{HttpConfig, McpClientTimeoutOverrides, PendingTransport};
use super::*;

/// A client that waits for its handshake, with no process behind it.
fn pending_client(name: &str) -> McpClient {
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
    let (first, second) = tokio::join!(acquire(key.clone(), spawn), acquire(key.clone(), spawn));
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 1);
    assert!(!on_pool_thread(), "the test itself runs on its own runtime");
}

#[tokio::test]
async fn another_key_gets_its_own_spawn() {
    let spawn = || async { Ok(pending_client("probe")) };
    let first = acquire(unique_key("own"), spawn).await.expect("first");
    let second = acquire(unique_key("own"), spawn).await.expect("second");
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
    let first = acquire(key.clone(), spawn).await.expect("first");
    let first_id = first.client_id;
    drop(first);
    let second = acquire(key, spawn).await.expect("second");
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
    assert_ne!(second.client_id, first_id);
}

#[tokio::test]
async fn a_connection_that_failed_its_handshake_is_replaced() {
    static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    let key = unique_key("failed");
    let spawn = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    let first = acquire(key.clone(), spawn).await.expect("first");
    *first.state.lock().await = ClientState::Empty;
    let second = acquire(key, spawn).await.expect("second");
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
    assert!(acquire(key.clone(), failing).await.is_err());
    let working = || async {
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        Ok(pending_client("probe"))
    };
    assert!(acquire(key, working).await.is_ok());
    assert_eq!(SPAWNS.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn every_session_of_a_connection_gets_its_events() {
    let core = acquire(unique_key("events"), || async {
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
async fn a_session_that_left_gets_no_more_events_and_the_others_still_do() {
    let core = acquire(unique_key("left"), || async { Ok(pending_client("probe")) })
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
