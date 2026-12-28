//! Tests for the board view's dispatch: what `/board` sends, and what each answer of the session shows.

use super::*;
use xai_grok_shell::extensions::peers::{
    PeerAuthor, PeerBoard, PeerBoardOp, PeerBoardResponse, PeerPost, PeerPostRow,
};

const ID: AgentId = AgentId(0);

fn author() -> PeerAuthor {
    PeerAuthor {
        handle: "web-2222".into(),
        cwd: "/work/web".into(),
        user: false,
    }
}

fn row(id: &str, unread: bool) -> PeerPostRow {
    PeerPostRow {
        id: id.into(),
        title: format!("post {id}"),
        author: author(),
        last_activity: 0,
        replies: 0,
        unread,
        unread_replies: 0,
    }
}

fn board(ids: &[&str]) -> PeerBoardResponse {
    PeerBoardResponse::Board(PeerBoard {
        handle: "api-1111".into(),
        sessions: Vec::new(),
        posts: ids.iter().map(|id| row(id, true)).collect(),
    })
}

fn post(id: &str) -> PeerBoardResponse {
    PeerBoardResponse::Post(PeerPost {
        id: id.into(),
        title: format!("post {id}"),
        body: "body".into(),
        author: author(),
        created_at: 0,
        replies: Vec::new(),
    })
}

fn read(id: &str) -> PeerBoardOp {
    PeerBoardOp::Read { id: id.into() }
}

fn write() -> PeerBoardOp {
    PeerBoardOp::Post {
        title: "title".into(),
        body: "body".into(),
    }
}

fn answered(
    app: &mut AppView,
    op: PeerBoardOp,
    result: Result<PeerBoardResponse, String>,
) -> Vec<Effect> {
    dispatch(
        Action::TaskComplete(TaskResult::PeerBoardAnswered {
            agent_id: ID,
            op,
            result,
        }),
        app,
    )
}

/// The board requests in `effects`, in order.
fn asked(effects: &[Effect]) -> Vec<PeerBoardOp> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::PeerBoard {
                agent_id: ID, op, ..
            } => Some(op.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_command_opens_the_view_at_once_and_asks_for_the_list() {
    let mut app = test_app_with_agent();
    let effects = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    assert_eq!(asked(&effects), [PeerBoardOp::List]);
    let view = test_agent(&app, ID).peer_board.as_ref().expect("open");
    assert!(view.loading);

    let effects = answered(&mut app, PeerBoardOp::List, Ok(board(&["a", "b"])));
    assert!(effects.is_empty(), "got {effects:?}");
    let view = test_agent(&app, ID).peer_board.as_ref().expect("open");
    assert!(!view.loading);
    assert_eq!(view.board.posts.len(), 2);
}

#[test]
fn the_dashboard_popup_opens_the_view_on_its_own_agent() {
    let mut app = test_app_with_agent();
    let mut dashboard = crate::views::dashboard::DashboardState::new();
    dashboard.attached_agent = Some(ID);
    app.dashboard = Some(dashboard);
    app.active_view = ActiveView::AgentDashboard;
    let effects = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    assert_eq!(asked(&effects), [PeerBoardOp::List]);
    assert!(test_agent(&app, ID).peer_board.is_some());
}

#[test]
fn a_post_asked_for_by_its_id_also_reads_the_list() {
    let mut app = test_app_with_agent();
    let effects = dispatch(Action::PeerBoard(read("b")), &mut app);
    assert_eq!(asked(&effects), [PeerBoardOp::List, read("b")]);

    answered(&mut app, read("b"), Ok(post("b")));
    answered(&mut app, PeerBoardOp::List, Ok(board(&["a", "b"])));
    let view = test_agent(&app, ID).peer_board.as_ref().expect("open");
    assert_eq!(view.open.as_ref().map(|post| post.id.as_str()), Some("b"));
    assert_eq!(view.selected, 1, "the list follows the open post");
    assert_eq!(
        view.selected_row().map(|row| row.unread),
        Some(false),
        "the open post is read, whatever the list said"
    );

    let effects = dispatch(Action::PeerBoard(read("a")), &mut app);
    assert_eq!(
        asked(&effects),
        [read("a")],
        "an open view has its list already"
    );
}

#[test]
fn a_write_opens_the_view_on_the_post_when_the_answer_comes() {
    let mut app = test_app_with_agent();
    let effects = dispatch(Action::PeerBoard(write()), &mut app);
    assert_eq!(asked(&effects), [write()]);
    assert!(
        test_agent(&app, ID).peer_board.is_none(),
        "no view before the session took the text"
    );

    let effects = answered(&mut app, write(), Ok(post("c")));
    assert_eq!(
        asked(&effects),
        [PeerBoardOp::List],
        "the list has a new row"
    );
    let view = test_agent(&app, ID).peer_board.as_ref().expect("open");
    assert_eq!(view.open.as_ref().map(|post| post.id.as_str()), Some("c"));
}

#[test]
fn a_refused_write_says_why_and_opens_nothing() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(write()), &mut app);
    let effects = answered(
        &mut app,
        write(),
        Ok(PeerBoardResponse::Rejected {
            reason: "A post needs a title.".into(),
        }),
    );
    assert!(effects.is_empty());
    assert!(test_agent(&app, ID).peer_board.is_none());
    assert_eq!(
        last_system_text(&app, ID),
        "Nothing was written. A post needs a title."
    );
}

#[test]
fn a_session_that_is_off_the_network_closes_the_view_and_says_why() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    answered(
        &mut app,
        PeerBoardOp::List,
        Ok(PeerBoardResponse::Off {
            reason: "Peer messaging is off.".into(),
        }),
    );
    assert!(test_agent(&app, ID).peer_board.is_none());
    assert_eq!(last_system_text(&app, ID), "Peer messaging is off.");
}

#[test]
fn a_post_that_is_gone_is_reported_and_the_open_list_is_read_again() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    answered(&mut app, PeerBoardOp::List, Ok(board(&["a"])));
    let effects = answered(
        &mut app,
        read("a"),
        Ok(PeerBoardResponse::UnknownPost { id: "a".into() }),
    );
    assert_eq!(asked(&effects), [PeerBoardOp::List]);
    assert!(test_agent(&app, ID).peer_board.is_some());
    assert_eq!(
        last_system_text(&app, ID),
        "No post on the board has the id `a`."
    );

    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(read("zzz")), &mut app);
    let effects = answered(
        &mut app,
        read("zzz"),
        Ok(PeerBoardResponse::UnknownPost { id: "zzz".into() }),
    );
    assert!(effects.is_empty(), "a view with no list closes");
    assert!(test_agent(&app, ID).peer_board.is_none());
}

#[test]
fn a_failed_request_closes_a_view_that_shows_nothing_and_keeps_one_that_does() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    answered(&mut app, PeerBoardOp::List, Err("the shell is gone".into()));
    assert!(test_agent(&app, ID).peer_board.is_none());
    assert_eq!(last_system_text(&app, ID), "the shell is gone");

    let _ = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    answered(&mut app, PeerBoardOp::List, Ok(board(&["a"])));
    answered(&mut app, read("a"), Err("the shell is gone".into()));
    assert!(test_agent(&app, ID).peer_board.is_some());
}

#[test]
fn an_answer_for_a_view_the_user_closed_opens_nothing() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::PeerBoard(PeerBoardOp::List), &mut app);
    test_agent_mut(&mut app, ID).peer_board = None;
    answered(&mut app, PeerBoardOp::List, Ok(board(&["a"])));
    answered(&mut app, read("a"), Ok(post("a")));
    assert!(test_agent(&app, ID).peer_board.is_none());
}
