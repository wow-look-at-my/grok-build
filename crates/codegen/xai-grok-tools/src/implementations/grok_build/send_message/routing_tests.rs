// routing_tests.rs holds seat.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use pretty_assertions::assert_eq;
use xai_grok_peers::{Membership, Store};

use super::*;
use crate::implementations::grok_build::task::types::ActiveSubagentSummary;
use crate::types::resources::Resources;
use crate::types::tool_metadata::test_ctx;

const SESSION: &str = "aaaa-1111";

/// A session on the store in `dir`, as the resource the tools read.
fn seat(dir: &tempfile::TempDir, session_id: &str, cwd: &str) -> PeerNetwork {
    let member = Membership::join(Store::new(dir.path()), session_id, 1, cwd, None, Utc::now())
        .expect("join");
    let network = PeerNetwork::default();
    network.set_member(Some(member));
    network
}

/// The texts that wait in the inbox of `network`, oldest first.
fn inbox(network: &PeerNetwork) -> Vec<String> {
    network
        .with_member(|member| member.poll())
        .expect("joined")
        .expect("poll")
        .messages
        .into_iter()
        .map(|message| format!("{}: {}", message.from.handle, message.text))
        .collect()
}

type Delivered = Arc<Mutex<Vec<(String, String)>>>;

/// A coordinator that owns `children` for [`SESSION`] and records each message a child gets.
fn coordinator(children: &'static [&'static str]) -> (SubagentEventSender, Delivered) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let delivered: Delivered = Arc::default();
    let sink = Arc::clone(&delivered);
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                SubagentEvent::MessageChild(request) => {
                    let outcome = if request.parent_session_id != SESSION {
                        SubagentMessageOutcome::NotOwned
                    } else if children.contains(&request.subagent_id.as_str()) {
                        sink.lock()
                            .unwrap()
                            .push((request.subagent_id, request.text));
                        SubagentMessageOutcome::Delivered
                    } else {
                        SubagentMessageOutcome::NotFound
                    };
                    let _ = request.respond_to.send(outcome);
                }
                SubagentEvent::ListActive(request) => {
                    let summaries = children
                        .iter()
                        .map(|id| ActiveSubagentSummary {
                            subagent_id: (*id).to_owned(),
                            subagent_type: "general-purpose".to_owned(),
                            description: "a task".to_owned(),
                            elapsed_ms: 0,
                        })
                        .collect();
                    let _ = request.respond_to.send(summaries);
                }
                _ => {}
            }
        }
    });
    (SubagentEventSender(tx), delivered)
}

async fn send(
    subagents: Option<SubagentEventSender>,
    network: Option<&PeerNetwork>,
    input: serde_json::Value,
) -> Result<SendMessageOutput, xai_tool_runtime::ToolError> {
    let mut resources = Resources::new();
    if let Some(sender) = subagents {
        resources.insert(sender);
        resources.insert(SessionIdResource(SESSION.to_owned()));
    }
    if let Some(network) = network {
        resources.insert(network.clone());
    }
    let input: SendMessageInput = serde_json::from_value(input).expect("valid input");
    xai_tool_runtime::Tool::run(&SendMessageTool, test_ctx(resources.into_shared()), input).await
}

fn code(error: &xai_tool_runtime::ToolError) -> String {
    error
        .details
        .as_ref()
        .and_then(|details| details.get("code"))
        .and_then(|code| code.as_str())
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn to_reads_one_name_a_comma_list_or_a_json_list() {
    let parse = |to: serde_json::Value| -> Vec<String> {
        serde_json::from_value::<SendMessageInput>(serde_json::json!({"to": to, "message": "m"}))
            .expect("valid input")
            .recipients()
    };
    assert_eq!(parse(serde_json::json!("web-2222")), ["web-2222"]);
    assert_eq!(
        parse(serde_json::json!("web-2222, docs-3333 ,web-2222,")),
        ["web-2222", "docs-3333"]
    );
    assert_eq!(
        parse(serde_json::json!(["web-2222", "docs-3333"])),
        ["web-2222", "docs-3333"]
    );
}

#[tokio::test]
async fn one_call_sends_each_peer_its_own_text() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    let docs = seat(&dir, "cccc-3333", "/work/docs");

    let output = send(
        None,
        Some(&api),
        serde_json::json!({
            "to": "web-2222, docs-3333",
            "message": "The API changed. Update {{what}} before {{when}}.",
            "vars": {
                "web-2222": {"what": "the client"},
                "docs-3333": {"what": "the reference pages"},
                "*": {"when": "Friday"},
            },
        }),
    )
    .await
    .unwrap();

    assert_eq!(output.delivered_to, "web-2222, docs-3333");
    assert!(
        output
            .summary
            .starts_with("2 of 2 recipients got the message.\n"),
        "{}",
        output.summary
    );
    assert_eq!(
        inbox(&web),
        ["api-1111: The API changed. Update the client before Friday."]
    );
    assert_eq!(
        inbox(&docs),
        ["api-1111: The API changed. Update the reference pages before Friday."]
    );
    assert!(inbox(&api).is_empty());
}

#[tokio::test]
async fn a_placeholder_with_no_value_stops_the_call_before_any_message_goes_out() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    let docs = seat(&dir, "cccc-3333", "/work/docs");

    let error = send(
        None,
        Some(&api),
        serde_json::json!({
            "to": "web-2222, docs-3333",
            "message": "Update {{what}}.",
            "vars": {"web-2222": {"what": "the client"}},
        }),
    )
    .await
    .unwrap_err();

    assert_eq!(code(&error), "send_message_template");
    assert!(error.detail.contains("`docs-3333`"), "{}", error.detail);
    assert!(inbox(&web).is_empty());
    assert!(inbox(&docs).is_empty());
}

#[tokio::test]
async fn a_recipient_nobody_knows_is_reported_and_the_others_still_get_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");

    let output = send(
        None,
        Some(&api),
        serde_json::json!({"to": "web-2222, nobody-0000", "message": "status?"}),
    )
    .await
    .unwrap();

    assert_eq!(output.delivered_to, "web-2222");
    assert!(
        output
            .summary
            .starts_with("1 of 2 recipients got the message.\n"),
        "{}",
        output.summary
    );
    assert!(
        output.summary.contains("- NOT DELIVERED to `nobody-0000`:"),
        "{}",
        output.summary
    );
    assert_eq!(inbox(&web), ["api-1111: status?"]);
}

#[tokio::test]
async fn a_call_that_reaches_nobody_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");

    let many = send(
        None,
        Some(&api),
        serde_json::json!({"to": "nobody-0000, nobody-1111", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&many), "send_message_none_delivered");

    let one = send(
        None,
        Some(&api),
        serde_json::json!({"to": "nobody-0000", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&one), "send_message_unknown_recipient");
}

#[tokio::test]
async fn a_name_that_fits_two_sessions_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let _web_a = seat(&dir, "bbbb-2222", "/work/web");
    let _web_b = seat(&dir, "cccc-3333", "/work/web");

    let error = send(
        None,
        Some(&api),
        serde_json::json!({"to": "web", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&error), "send_message_ambiguous_peer");
    assert!(
        error.detail.contains("web-2222, web-3333"),
        "{}",
        error.detail
    );
}

#[tokio::test]
async fn a_message_to_a_peer_has_a_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");

    let error = send(
        None,
        Some(&api),
        serde_json::json!({"to": "web-2222", "message": "x".repeat(PEER_TEXT_MAX_BYTES + 1)}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&error), "send_message_too_long");
    assert!(inbox(&web).is_empty());
}

#[tokio::test]
async fn the_word_subagents_reaches_each_running_child_with_its_own_values() {
    let (sender, delivered) = coordinator(&["child-a", "child-b"]);

    let output = send(
        Some(sender),
        None,
        serde_json::json!({
            "to": "subagents",
            "message": "Stop. Write what you found about {{topic}} to {{file}}.",
            "vars": {
                "child-a": {"topic": "the parser", "file": "a.md"},
                "child-b": {"topic": "the lexer", "file": "b.md"},
            },
        }),
    )
    .await
    .unwrap();

    assert_eq!(output.delivered_to, "child-a, child-b");
    assert_eq!(
        *delivered.lock().unwrap(),
        [
            (
                "child-a".to_owned(),
                "Stop. Write what you found about the parser to a.md.".to_owned()
            ),
            (
                "child-b".to_owned(),
                "Stop. Write what you found about the lexer to b.md.".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn the_word_subagents_with_no_running_child_is_an_error() {
    let (sender, _) = coordinator(&[]);
    let error = send(
        Some(sender),
        None,
        serde_json::json!({"to": "subagents", "message": "stop"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&error), "send_message_no_running_subagents");
}

#[tokio::test]
async fn one_call_reaches_a_subagent_and_a_peer() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, SESSION, "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    let (sender, delivered) = coordinator(&["child-a"]);

    let output = send(
        Some(sender),
        Some(&api),
        serde_json::json!({"to": ["child-a", "web-2222"], "message": "the schema is final"}),
    )
    .await
    .unwrap();

    assert_eq!(output.delivered_to, "child-a, web-2222");
    assert_eq!(
        *delivered.lock().unwrap(),
        [("child-a".to_owned(), "the schema is final".to_owned())]
    );
    assert_eq!(inbox(&web), ["api-1111: the schema is final"]);
}

#[tokio::test]
async fn one_subagent_keeps_the_answer_it_always_had() {
    let (sender, _) = coordinator(&["child-a"]);
    let output = send(
        Some(sender.clone()),
        None,
        serde_json::json!({"to": "child-a", "message": "status?"}),
    )
    .await
    .unwrap();
    assert_eq!(output.delivered_to, "child-a");
    assert_eq!(
        output.summary,
        "Delivered. The subagent reads the message at its next step; there is no reply on this call."
    );

    let unknown = send(
        Some(sender),
        None,
        serde_json::json!({"to": "child-z", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&unknown), "send_message_unknown_subagent");

    let no_subagents = send(
        None,
        None,
        serde_json::json!({"to": "child-a", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&no_subagents), "send_message_no_subagents");
}

#[tokio::test]
async fn a_seat_that_is_empty_sends_to_no_peer() {
    let empty = PeerNetwork::default();
    let error = send(
        None,
        Some(&empty),
        serde_json::json!({"to": "web-2222", "message": "status?"}),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&error), "send_message_no_subagents");
}
