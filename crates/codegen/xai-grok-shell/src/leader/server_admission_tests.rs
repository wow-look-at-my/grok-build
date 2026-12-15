//! A leader registers only the clients its admission rule lets in.

use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::leader::admission::{ADMISSION_REFUSED_CODE, Admission, AdmissionKey};
use crate::leader::protocol::{read_message, write_message};

const SHARE_ID: &str = "0123456789abcdef";
const SHARE_KEY: &str = "the-right-key";

/// A server that serves one sandbox. The test client holds a second connection open so the server does not end between cases.
async fn sandbox_leader(temp: &TempDir) -> (PathBuf, ServerHandle) {
    let sock_path = temp.path().join("leader.sock");
    let control_state = default_test_control_state(&sock_path).with_admission(Admission::Share {
        id: SHARE_ID.to_owned(),
        key: SHARE_KEY.to_owned(),
    });
    let handle = spawn_leader_server_with(sock_path.clone(), Some(control_state))
        .await
        .expect("the server starts");
    tokio::time::sleep(Duration::from_millis(50)).await;
    (sock_path, handle)
}

/// Connects, sends the key when there is one, then registers. Returns the leader's first answer.
async fn register(sock_path: &Path, key: Option<&str>) -> (ServerMessage, LeaderStream) {
    let mut stream = LeaderStream::connect(sock_path).await.expect("connect");
    if let Some(key) = key {
        write_message(
            &mut stream,
            &ClientMessage::Admit {
                key: AdmissionKey::new(key),
            },
        )
        .await
        .expect("the key is sent");
    }
    write_message(
        &mut stream,
        &ClientMessage::Register {
            client_type: "test".into(),
            mode: ClientMode::Stdio,
            capabilities: ClientCapabilities::default(),
        },
    )
    .await
    .expect("the registration is sent");
    let answer = tokio::time::timeout(Duration::from_secs(10), read_message(&mut stream))
        .await
        .expect("the leader answers")
        .expect("the answer decodes");
    (answer, stream)
}

#[tokio::test]
async fn a_sandbox_leader_registers_the_client_with_its_key_and_names_its_sandbox() {
    let temp = TempDir::new().unwrap();
    let (sock_path, _handle) = sandbox_leader(&temp).await;
    let (answer, _stream) = register(&sock_path, Some(SHARE_KEY)).await;
    let ServerMessage::Registered {
        leader_capabilities,
        ..
    } = answer
    else {
        panic!("the client with the key must be registered, got {answer:?}");
    };
    assert_eq!(
        leader_capabilities.and_then(|caps| caps.sandbox_share),
        Some(SHARE_ID.to_owned()),
        "the client checks this name against its own sandbox"
    );
}

#[tokio::test]
async fn a_sandbox_leader_refuses_a_client_with_no_key() {
    let temp = TempDir::new().unwrap();
    let (sock_path, _handle) = sandbox_leader(&temp).await;
    let (_, _keeps_the_server_alive) = register(&sock_path, Some(SHARE_KEY)).await;
    let (answer, _stream) = register(&sock_path, None).await;
    assert!(
        matches!(answer, ServerMessage::Error { code, .. } if code == ADMISSION_REFUSED_CODE),
        "a client with no key must be refused, got {answer:?}"
    );
}

#[tokio::test]
async fn a_sandbox_leader_refuses_a_client_with_another_sandboxes_key() {
    let temp = TempDir::new().unwrap();
    let (sock_path, _handle) = sandbox_leader(&temp).await;
    let (_, _keeps_the_server_alive) = register(&sock_path, Some(SHARE_KEY)).await;
    let (answer, _stream) = register(&sock_path, Some("another-key")).await;
    assert!(
        matches!(answer, ServerMessage::Error { code, .. } if code == ADMISSION_REFUSED_CODE),
        "a client with another key must be refused, got {answer:?}"
    );
}

#[tokio::test]
async fn an_unconfined_leader_registers_a_client_that_sends_a_key_it_does_not_need() {
    let temp = TempDir::new().unwrap();
    let sock_path = temp.path().join("leader.sock");
    let _handle = spawn_leader_server(sock_path.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (answer, _stream) = register(&sock_path, Some("any-key")).await;
    let ServerMessage::Registered {
        leader_capabilities,
        ..
    } = answer
    else {
        panic!("this process is not confined, so it must be registered, got {answer:?}");
    };
    assert_eq!(
        leader_capabilities.and_then(|caps| caps.sandbox_share),
        None,
        "an unconfined leader names no sandbox"
    );
}

#[tokio::test]
async fn a_second_key_after_registration_is_not_a_new_registration() {
    let temp = TempDir::new().unwrap();
    let (sock_path, _handle) = sandbox_leader(&temp).await;
    let (answer, mut stream) = register(&sock_path, Some(SHARE_KEY)).await;
    assert!(matches!(answer, ServerMessage::Registered { .. }));
    write_message(
        &mut stream,
        &ClientMessage::Admit {
            key: AdmissionKey::new("another-key"),
        },
    )
    .await
    .unwrap();
    let answer: ServerMessage =
        tokio::time::timeout(Duration::from_secs(10), read_message(&mut stream))
            .await
            .expect("the leader answers")
            .expect("the answer decodes");
    assert!(
        matches!(answer, ServerMessage::Error { code: 2, .. }),
        "got {answer:?}"
    );
}
