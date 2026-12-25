// tests.rs holds seat.

use chrono::{TimeZone, Utc};
use pretty_assertions::assert_eq;
use xai_grok_peers::{Author, BoardNotice, DirectMessage, Membership, Store};

use super::*;
use crate::types::resources::Resources;
use crate::types::tool_metadata::test_ctx;

/// A session on the store in `dir`, as the resource the tools read.
fn seat(dir: &tempfile::TempDir, session_id: &str, cwd: &str) -> PeerNetwork {
    let member = Membership::join(Store::new(dir.path()), session_id, 1, cwd, None, Utc::now())
        .expect("join");
    let network = PeerNetwork::default();
    network.set_member(Some(member));
    network
}

async fn call(
    network: Option<&PeerNetwork>,
    input: serde_json::Value,
) -> Result<String, xai_tool_runtime::ToolError> {
    let mut resources = Resources::new();
    if let Some(network) = network {
        resources.insert(network.clone());
    }
    let input: PeersInput = serde_json::from_value(input).expect("valid input");
    xai_tool_runtime::Tool::run(&PeersTool, test_ctx(resources.into_shared()), input)
        .await
        .map(|output| output.text)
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

#[tokio::test]
async fn a_session_that_is_not_on_the_network_gets_told_how_to_turn_it_on() {
    let no_resource = call(None, serde_json::json!({"action": "list"}))
        .await
        .unwrap_err();
    assert_eq!(code(&no_resource), "peers_off");
    assert!(no_resource.detail.contains("Settings › Peer messaging"));

    let empty_seat = PeerNetwork::default();
    let error = call(Some(&empty_seat), serde_json::json!({"action": "board"}))
        .await
        .unwrap_err();
    assert_eq!(code(&error), "peers_off");
}

#[tokio::test]
async fn list_names_the_other_sessions_and_not_the_one_that_asks() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, "aaaa-1111", "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    web.with_member(|member| member.heartbeat(true, Some("fix the login page".into()), Utc::now()))
        .unwrap()
        .unwrap();

    let text = call(Some(&api), serde_json::json!({"action": "list"}))
        .await
        .unwrap();
    assert!(text.starts_with("You are `api-1111` in /work/api.\n1 other session:\n"));
    assert!(
        text.contains(
            "- `web-2222` working, in /work/web, started just now — fix the login page\n"
        ),
        "{text}"
    );
    assert!(text.ends_with("Message board: 0 unread posts."), "{text}");

    drop(web);
    let alone_dir = tempfile::tempdir().unwrap();
    let alone = seat(&alone_dir, "cccc-3333", "/work/docs");
    let text = call(Some(&alone), serde_json::json!({"action": "list"}))
        .await
        .unwrap();
    assert!(text.contains("No other session runs on this machine now."));
}

#[tokio::test]
async fn a_post_reaches_the_other_session_as_a_notice_then_as_an_unread_row_then_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, "aaaa-1111", "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    web.with_member(|member| member.poll()).unwrap().unwrap();

    let posted = call(
        Some(&api),
        serde_json::json!({
            "action": "post",
            "title": "API freeze on Friday",
            "body": "No breaking changes after 5pm.",
        }),
    )
    .await
    .unwrap();
    assert!(posted.starts_with("Posted ["), "{posted}");
    assert!(posted.contains("1 other session runs now"), "{posted}");

    let poll = web.with_member(|member| member.poll()).unwrap().unwrap();
    let [BoardNotice::NewPost { id, title, author }] = poll.notices.as_slice() else {
        panic!("one new-post notice, got {:?}", poll.notices);
    };
    assert_eq!(title, "API freeze on Friday");
    assert_eq!(author.handle, "api-1111");

    let board = call(Some(&web), serde_json::json!({"action": "board"}))
        .await
        .unwrap();
    assert!(
        board.starts_with("1 post on the message board, 1 unread."),
        "{board}"
    );
    assert!(
        board.contains(&format!(
            "- [{id}] UNREAD \"API freeze on Friday\" by api-1111, just now, 0 replies"
        )),
        "{board}"
    );

    let read = call(Some(&web), serde_json::json!({"action": "read", "id": id}))
        .await
        .unwrap();
    assert!(read.contains("No breaking changes after 5pm."), "{read}");
    assert!(read.contains("by api-1111 (/work/api)"), "{read}");

    let board = call(Some(&web), serde_json::json!({"action": "board"}))
        .await
        .unwrap();
    assert!(board.contains(", 0 unread."), "{board}");
}

#[tokio::test]
async fn a_reply_shows_as_new_under_the_post_for_the_session_that_did_not_write_it() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, "aaaa-1111", "/work/api");
    let web = seat(&dir, "bbbb-2222", "/work/web");
    let post = api
        .with_member(|member| member.post("who owns auth", "asking", Utc::now()))
        .unwrap()
        .unwrap();
    api.with_member(|member| member.poll()).unwrap().unwrap();

    let replied = call(
        Some(&web),
        serde_json::json!({"action": "reply", "id": post.id, "body": "web does"}),
    )
    .await
    .unwrap();
    assert!(replied.starts_with(&format!("Replied under [{}].", post.id)));

    let board = call(Some(&api), serde_json::json!({"action": "board"}))
        .await
        .unwrap();
    assert!(
        board.contains(&format!("- [{}] 1 NEW REPLY \"who owns auth\"", post.id)),
        "{board}"
    );
    let read = call(
        Some(&api),
        serde_json::json!({"action": "read", "id": post.id}),
    )
    .await
    .unwrap();
    assert!(
        read.contains("1 reply:\n\n— web-2222 (/work/web), just now:\nweb does\n"),
        "{read}"
    );
}

#[tokio::test]
async fn an_action_with_a_missing_or_oversized_argument_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let api = seat(&dir, "aaaa-1111", "/work/api");
    for (input, want) in [
        (
            serde_json::json!({"action": "read"}),
            "peers_missing_argument",
        ),
        (
            serde_json::json!({"action": "post", "title": "t"}),
            "peers_missing_argument",
        ),
        (
            serde_json::json!({"action": "post", "body": "b"}),
            "peers_missing_argument",
        ),
        (
            serde_json::json!({"action": "reply", "id": "nopost", "body": "b"}),
            "peers_unknown_post",
        ),
        (
            serde_json::json!({"action": "read", "id": "nopost"}),
            "peers_unknown_post",
        ),
        (
            serde_json::json!({"action": "post", "title": "x".repeat(POST_TITLE_MAX_CHARS + 1), "body": "b"}),
            "peers_title_too_long",
        ),
        (
            serde_json::json!({"action": "post", "title": "t", "body": "x".repeat(PEER_TEXT_MAX_BYTES + 1)}),
            "peers_text_too_long",
        ),
    ] {
        let error = call(Some(&api), input.clone()).await.unwrap_err();
        assert_eq!(code(&error), want, "{input}");
    }
    let board = call(Some(&api), serde_json::json!({"action": "board"}))
        .await
        .unwrap();
    assert_eq!(board, "The message board is empty.");
}

#[test]
fn a_seat_gives_back_the_membership_it_held() {
    let dir = tempfile::tempdir().unwrap();
    let network = seat(&dir, "aaaa-1111", "/work/api");
    assert!(network.is_joined());
    let member = network.set_member(None).expect("the membership");
    assert_eq!(member.me().handle, "api-1111");
    assert!(!network.is_joined());
    assert!(network.with_member(|_| ()).is_none());
}

#[test]
fn a_peer_message_names_its_sender_and_cannot_forge_the_tag() {
    let message = DirectMessage {
        from: Author {
            session_id: "aaaa-1111".into(),
            handle: "api-1111".into(),
            cwd: "/work/\"quoted\" <dir>".into(),
            human: false,
        },
        text: "the schema changed".into(),
        sent_at: Utc.with_ymd_and_hms(2026, 12, 24, 15, 2, 3).unwrap(),
    };
    assert_eq!(
        render_peer_message(&message),
        "<message from=\"peer\" peer=\"api-1111\" cwd=\"/work/&quot;quoted&quot; &lt;dir&gt;\" \
         sent=\"2026-12-24T15:02:03Z\">\nthe schema changed\n</message>"
    );
}

#[test]
fn each_notice_names_the_post_by_its_title_and_its_id() {
    let author = Author {
        session_id: "aaaa-1111".into(),
        handle: "api-1111".into(),
        cwd: "/work/api".into(),
        human: false,
    };
    let new_post = BoardNotice::NewPost {
        id: "a1b2c3".into(),
        title: "API freeze on Friday".into(),
        author,
    };
    assert_eq!(
        notice_text(&new_post),
        "New post on the peer board: \"API freeze on Friday\" [a1b2c3] by api-1111"
    );
    assert_eq!(
        notice_title(&new_post),
        "new post: API freeze on Friday (api-1111)"
    );
    assert_eq!(
        notice_text(&BoardNotice::NewReplies {
            id: "a1b2c3".into(),
            title: "API freeze on Friday".into(),
            count: 2,
        }),
        "2 new replies on the peer board post \"API freeze on Friday\" [a1b2c3]"
    );
    assert_eq!(
        notice_text(&BoardNotice::Backlog { unread_posts: 3 }),
        "The peer board has 3 unread posts."
    );
    assert_eq!(
        notice_title(&BoardNotice::Backlog { unread_posts: 1 }),
        "1 unread post on the message board"
    );
}

#[test]
fn a_post_by_the_user_is_named_as_the_user_s() {
    let by_user = BoardNotice::NewPost {
        id: "a1b2c3".into(),
        title: "Stop work on the parser".into(),
        author: Author {
            session_id: "aaaa-1111".into(),
            handle: "api-1111".into(),
            cwd: "/work/api".into(),
            human: true,
        },
    };
    assert_eq!(
        notice_text(&by_user),
        "New post on the peer board: \"Stop work on the parser\" [a1b2c3] by the user, in api-1111"
    );
}
