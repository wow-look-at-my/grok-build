//! The session's seat on the peer network: what a poll delivers, and how the seat follows the setting.

use super::peers::{PEERS_STATUS_METHOD, PeerTaskState, TEST_STORE_ROOT, seat_for_session};
use super::support::create_test_actor;
use super::*;
use crate::extensions::peers::{PeerBoard, PeerBoardOp, PeerBoardResponse, PeerPost};
use chrono::Utc;
use std::path::Path;
use xai_grok_peers::{Membership, Store};
use xai_grok_tools::implementations::grok_build::PeerNetwork;

/// A store in a temp folder. A session spawned on this thread joins it until it is dropped.
struct TestStore {
    dir: tempfile::TempDir,
}

impl TestStore {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp folder");
        TEST_STORE_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
        Self { dir }
    }

    /// Another session on the same store.
    fn other(&self, session_id: &str, cwd: &str) -> Membership {
        Membership::join(
            Store::new(self.dir.path()),
            session_id,
            1,
            cwd,
            None,
            Utc::now(),
        )
        .expect("the other session joins")
    }
}

impl Drop for TestStore {
    fn drop(&mut self) {
        TEST_STORE_ROOT.with(|root| *root.borrow_mut() = None);
    }
}

/// A seat that holds `session_id` on `store`, made without the setting.
fn joined_seat(store: &TestStore, session_id: &str, cwd: &str) -> PeerNetwork {
    let network = PeerNetwork::default();
    network.set_member(Some(store.other(session_id, cwd)));
    network
}

type Gateway = tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>;
type Commands = tokio::sync::mpsc::UnboundedReceiver<SessionCommand>;

/// A test actor that holds `network` and reports the commands it sends itself.
async fn actor_with_seat(network: Option<PeerNetwork>) -> (Arc<SessionActor>, Gateway, Commands) {
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    // The actor writes to it, so it stays open for the test.
    std::mem::forget(persistence_rx);
    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    actor.goal_background.session_cmd_tx = Some(cmd_tx);
    actor.tool_context.peer_network = network;
    (Arc::new(actor), gateway_rx, cmd_rx)
}

/// Every peer status the gateway got, oldest first.
fn peer_statuses(gateway: &mut Gateway) -> Vec<serde_json::Value> {
    let mut statuses = Vec::new();
    while let Ok(message) = gateway.try_recv() {
        if let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message
            && args.request.method.as_ref() == PEERS_STATUS_METHOD
        {
            statuses.push(serde_json::from_str(args.request.params.get()).expect("status is JSON"));
        }
    }
    statuses
}

#[tokio::test]
async fn a_direct_message_goes_to_the_session_as_a_message_that_keeps_its_turn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, mut commands) = actor_with_seat(Some(network.clone())).await;
            let web = store.other("bbbb-2222", "/work/web");
            let me = web
                .resolve("api", Utc::now())
                .expect("the roster reads")
                .expect("the session under test is on the roster");
            web.send(&me, "the schema changed", Utc::now())
                .expect("the message is written");

            let poll = network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the poll reads");
            actor.deliver_peer_poll(&poll);

            let SessionCommand::InterjectWithoutCancel { text } =
                commands.try_recv().expect("one command for the message")
            else {
                panic!("a peer message must not cut the stream of the running turn");
            };
            assert!(
                text.starts_with(
                    "<message from=\"peer\" peer=\"web-2222\" cwd=\"/work/web\" sent=\""
                ),
                "{text}"
            );
            assert!(text.ends_with("\nthe schema changed\n</message>"), "{text}");
            assert!(commands.try_recv().is_err(), "one message, one command");
        })
        .await;
}

#[tokio::test]
async fn a_board_notice_goes_to_the_model_and_starts_no_turn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, mut commands) = actor_with_seat(Some(network.clone())).await;
            network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the first poll reads");
            let web = store.other("bbbb-2222", "/work/web");
            let post = web
                .post("API freeze on Friday", "No breaking changes.", Utc::now())
                .expect("the post is written");

            let poll = network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the poll reads");
            actor.deliver_peer_poll(&poll);

            assert!(
                commands.try_recv().is_err(),
                "a board notice never wakes a session"
            );
            let conversation = format!("{:?}", actor.chat_state_handle.get_conversation().await);
            assert!(
                conversation.contains(&format!(
                    "New post on the peer board: \\\"API freeze on Friday\\\" [{}] by web-2222",
                    post.id
                )),
                "the notice must be in what the model reads next: {conversation}"
            );
        })
        .await;
}

#[tokio::test]
async fn the_seat_follows_the_setting_and_tells_the_pager_each_change() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            crate::util::config::set_peer_messaging_cache(true);
            let network = seat_for_session(false, "test-actor", Path::new("/work/api"))
                .expect("a top-level session gets a seat");
            assert!(
                network.is_joined(),
                "the setting is on, so the session joins at once"
            );
            let (actor, mut gateway, mut commands) = actor_with_seat(Some(network.clone())).await;
            let web = store.other("bbbb-2222", "/work/web");
            let mut state = PeerTaskState::default();

            actor.peer_tick(&network, 0, &mut state).await;
            assert_eq!(
                peer_statuses(&mut gateway),
                [serde_json::json!({
                    "sessionId": "test-actor",
                    "joined": true,
                    "handle": "api-ctor",
                    "peers": 1,
                    "unreadPosts": 0,
                    "boardSize": [0, 0],
                    "directMessages": [],
                    "notices": [],
                })]
            );

            actor.peer_tick(&network, 1, &mut state).await;
            assert!(
                peer_statuses(&mut gateway).is_empty(),
                "a poll that changed nothing sends nothing"
            );

            let me = web.resolve("api-ctor", Utc::now()).unwrap().unwrap();
            web.send(&me, "status?", Utc::now()).unwrap();
            web.post("a title", "a body", Utc::now()).unwrap();
            actor.peer_tick(&network, 2, &mut state).await;
            let statuses = peer_statuses(&mut gateway);
            let [status] = statuses.as_slice() else {
                panic!("one status for the poll that delivered, got {statuses:?}");
            };
            assert_eq!(status["unreadPosts"], 1);
            assert_eq!(status["directMessages"], serde_json::json!(["web-2222"]));
            assert_eq!(
                status["notices"],
                serde_json::json!(["new post: a title (web-2222)"])
            );
            assert!(matches!(
                commands.try_recv(),
                Ok(SessionCommand::InterjectWithoutCancel { .. })
            ));

            crate::util::config::set_peer_messaging_cache(false);
            actor.peer_tick(&network, 3, &mut state).await;
            assert!(
                !network.is_joined(),
                "the setting went off, so the session leaves"
            );
            assert!(
                web.peers(Utc::now()).unwrap().is_empty(),
                "the roster entry is gone at once"
            );
            let left: Vec<serde_json::Value> = peer_statuses(&mut gateway)
                .into_iter()
                .filter(|status| status["joined"] == false)
                .collect();
            assert_eq!(
                left,
                [serde_json::json!({"sessionId": "test-actor", "joined": false})]
            );
            actor.peer_tick(&network, 4, &mut state).await;
            assert!(
                peer_statuses(&mut gateway).is_empty(),
                "a session that stays off says nothing more"
            );

            crate::util::config::set_peer_messaging_cache(true);
            actor.peer_tick(&network, 5, &mut state).await;
            assert!(
                network.is_joined(),
                "the setting came back on, so the session joins again"
            );
            assert_eq!(web.peers(Utc::now()).unwrap().len(), 1);
        })
        .await;
}

#[test]
fn a_subagent_gets_no_seat() {
    let _store = TestStore::new();
    assert!(seat_for_session(true, "child-1", Path::new("/work/api")).is_none());
}

#[tokio::test]
async fn a_session_with_no_seat_starts_no_poll_task() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let (actor, mut gateway, _commands) = actor_with_seat(None).await;
            let seat = super::peers::PeerSeat::start(&actor);
            tokio::task::yield_now().await;
            drop(seat);
            assert!(peer_statuses(&mut gateway).is_empty());
            assert!(
                store
                    .other("bbbb-2222", "/work/web")
                    .peers(Utc::now())
                    .unwrap()
                    .is_empty(),
                "a session with no seat is not on the roster"
            );
        })
        .await;
}

#[tokio::test]
async fn the_end_of_the_run_loop_takes_the_session_off_the_roster() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, _commands) = actor_with_seat(Some(network.clone())).await;
            let web = store.other("bbbb-2222", "/work/web");
            assert_eq!(web.peers(Utc::now()).unwrap().len(), 1);

            let seat = super::peers::PeerSeat::start(&actor);
            drop(seat);

            assert!(!network.is_joined());
            assert!(web.peers(Utc::now()).unwrap().is_empty());
        })
        .await;
}

/// The board of the user as the session of `actor` answers it.
fn board_of(actor: &SessionActor) -> PeerBoard {
    match actor.peer_board(PeerBoardOp::List) {
        Ok(PeerBoardResponse::Board(board)) => board,
        other => panic!("expected the board, got {other:?}"),
    }
}

/// The post the session of `actor` answers `op` with.
fn post_of(actor: &SessionActor, op: PeerBoardOp) -> PeerPost {
    match actor.peer_board(op) {
        Ok(PeerBoardResponse::Post(post)) => post,
        other => panic!("expected a post, got {other:?}"),
    }
}

#[tokio::test]
async fn the_user_reads_the_board_with_marks_that_are_not_the_agent_s() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, _commands) = actor_with_seat(Some(network.clone())).await;
            let web = store.other("bbbb-2222", "/work/web");
            let written = web
                .post("API freeze on Friday", "No breaking changes.", Utc::now())
                .expect("the post is written");

            let board = board_of(&actor);
            assert_eq!(board.handle, "api-ctor");
            let handles: Vec<&str> = board.sessions.iter().map(|s| s.handle.as_str()).collect();
            assert_eq!(handles, ["web-2222"], "the list names the other sessions");
            let row = board.posts.first().expect("one post");
            assert_eq!((row.id.as_str(), row.unread), (written.id.as_str(), true));
            assert_eq!(row.author.handle, "web-2222");
            assert!(!row.author.user);

            let post = post_of(
                &actor,
                PeerBoardOp::Read {
                    id: written.id.clone(),
                },
            );
            assert_eq!(post.body, "No breaking changes.");
            assert!(
                !board_of(&actor).posts.first().expect("one post").unread,
                "the user opened it"
            );
            let poll = network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the poll reads");
            assert_eq!(
                poll.unread_posts, 1,
                "the agent has not read what the user opened"
            );

            assert_eq!(
                actor.peer_board(PeerBoardOp::Read { id: "nope".into() }),
                Ok(PeerBoardResponse::UnknownPost { id: "nope".into() })
            );
        })
        .await;
}

#[tokio::test]
async fn the_user_writes_as_the_user_and_every_agent_is_told() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, _commands) = actor_with_seat(Some(network.clone())).await;
            let mut web = store.other("bbbb-2222", "/work/web");
            network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the first poll reads");
            web.poll().expect("the first poll reads");

            let post = post_of(
                &actor,
                PeerBoardOp::Post {
                    title: "  Stop work on the parser ".into(),
                    body: "It moves to another team.\n".into(),
                },
            );
            assert_eq!(post.title, "Stop work on the parser");
            assert_eq!(post.body, "It moves to another team.");
            assert!(post.author.user);
            assert_eq!(post.author.handle, "api-ctor");
            assert!(
                !board_of(&actor).posts.first().expect("one post").unread,
                "the user wrote it"
            );

            let told_web = web.poll().expect("the poll reads").notices;
            assert!(
                matches!(
                    told_web.as_slice(),
                    [xai_grok_peers::BoardNotice::NewPost { author, .. }] if author.human
                ),
                "the other agent is told: {told_web:?}"
            );
            let poll = network
                .with_member(|member| member.poll())
                .expect("joined")
                .expect("the poll reads");
            assert_eq!(
                poll.notices.len(),
                1,
                "the agent of the same session is told"
            );
            let status = actor.peer_status(&network, &poll, 1);
            assert_eq!(
                status["notices"],
                serde_json::json!([]),
                "the user gets no toast for the user's own post"
            );
            assert_eq!(status["boardSize"], serde_json::json!([1, 0]));

            web.reply(&post.id, "stopped", Utc::now())
                .expect("the reply is written");
            let after = post_of(
                &actor,
                PeerBoardOp::Reply {
                    id: post.id.clone(),
                    body: "thanks".into(),
                },
            );
            let replies: Vec<(&str, bool, bool)> = after
                .replies
                .iter()
                .map(|reply| (reply.body.as_str(), reply.author.user, reply.new))
                .collect();
            assert_eq!(
                replies,
                [("stopped", false, true), ("thanks", true, false)],
                "the reply of the agent was new, and the user's own is not"
            );
        })
        .await;
}

#[tokio::test]
async fn the_board_refuses_a_text_that_does_not_fit_and_writes_nothing() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let store = TestStore::new();
            let network = joined_seat(&store, "test-actor", "/work/api");
            let (actor, _gateway, _commands) = actor_with_seat(Some(network)).await;
            let rejected = |op: PeerBoardOp| match actor.peer_board(op) {
                Ok(PeerBoardResponse::Rejected { reason }) => reason,
                other => panic!("expected a refusal, got {other:?}"),
            };

            let reason = rejected(PeerBoardOp::Post {
                title: "  ".into(),
                body: "body".into(),
            });
            assert_eq!(reason, "A post needs a title.");
            let reason = rejected(PeerBoardOp::Post {
                title: "t".repeat(121),
                body: String::new(),
            });
            assert!(reason.contains("121 characters"), "{reason}");
            let reason = rejected(PeerBoardOp::Post {
                title: "title".into(),
                body: "b".repeat(16 * 1024 + 1),
            });
            assert!(reason.contains("The body is 16385 bytes"), "{reason}");
            assert!(board_of(&actor).posts.is_empty(), "nothing was written");

            let reason = rejected(PeerBoardOp::Reply {
                id: "a1b2c3".into(),
                body: " ".into(),
            });
            assert_eq!(reason, "A reply needs a text.");
            assert_eq!(
                actor.peer_board(PeerBoardOp::Reply {
                    id: "a1b2c3".into(),
                    body: "text".into(),
                }),
                Ok(PeerBoardResponse::UnknownPost {
                    id: "a1b2c3".into()
                })
            );
        })
        .await;
}

#[tokio::test]
async fn a_session_that_is_off_the_network_says_so_and_shows_no_board() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _store = TestStore::new();
            for seat in [None, Some(PeerNetwork::default())] {
                let (actor, _gateway, _commands) = actor_with_seat(seat).await;
                let answer = actor.peer_board(PeerBoardOp::List);
                assert!(
                    matches!(&answer, Ok(PeerBoardResponse::Off { reason }) if !reason.is_empty()),
                    "got {answer:?}"
                );
            }
        })
        .await;
}
