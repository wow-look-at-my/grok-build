//! PTY: `/board` lists the post of another session, opens it, and writes a reply as the user.
#[allow(unused_imports)]
use super::common::*;
use xai_grok_peers::{Membership, Store};

const TIMEOUT: Duration = Duration::from_secs(20);
/// The mark the list puts before a post that the user has not opened.
const UNREAD_MARK: char = '\u{25cf}';

/// The store the pager's session uses: `peers` under the child's grok home.
fn store(content: &ContentController) -> Store {
    Store::new(content.home().join(".grok").join("peers"))
}

/// The list row of the board view that names `post_id`. The row lies between the borders of the view.
/// A toast and a transcript row can name the same post, and neither has a border.
fn row_of(screen: &str, post_id: &str) -> String {
    screen
        .lines()
        .find(|line| line.contains(post_id) && line.contains('\u{2502}'))
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; requires a rebuilt pager binary"]
async fn the_board_view_reads_a_peers_post_and_replies_as_the_user() {
    let content = ContentController::start().await.expect("start content");
    content.set_response(format!("{MOCK_RESPONSE_SENTINEL} ready."));
    let binary = pager_binary().expect("resolve pager binary");
    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &[])
            .expect("spawn pager with content");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");
    // The first turn makes the session, and the session takes its seat on the network.
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("mock response on screen");

    // Another session of the same user writes a post.
    let mut other = Membership::join(
        store(&content),
        "other-session-9f3a",
        1,
        "/work/web",
        None,
        chrono::Utc::now(),
    )
    .expect("the other session joins");
    let post = other
        .post(
            "API freeze on Friday",
            "No merge to the API after Thursday.",
            chrono::Utc::now(),
        )
        .expect("the post is written");

    harness.inject_keys(b"/board\r").expect("open the board");
    // The toast for the new post shows the title too, so the wait is for the list row.
    harness
        .wait_until("the list shows the post", TIMEOUT, |harness| {
            row_of(&harness.screen_contents(), &post.id).contains("API freeze on Friday")
        })
        .unwrap_or_else(|_| panic!("the list shows the post\n{}", harness.screen_contents()));
    let screen = harness.screen_contents();
    for expected in ["Peer board", "web-9f3a", "Other sessions: web-9f3a"] {
        assert!(screen.contains(expected), "no {expected:?} in:\n{screen}");
    }
    let row = row_of(&screen, &post.id);
    assert!(
        row.contains(UNREAD_MARK),
        "a post the user has not opened carries the mark: {row:?}"
    );
    write_screen_dump_if_requested(&harness, "peer_board_list");

    harness.inject_keys(b"\r").expect("open the post");
    harness
        .wait_for_text("No merge to the API after Thursday.", TIMEOUT)
        .unwrap_or_else(|_| panic!("the post opens\n{}", harness.screen_contents()));
    write_screen_dump_if_requested(&harness, "peer_board_post");

    harness.inject_keys(keys::ESC).expect("back to the list");
    harness
        .wait_for_text("Enter open", TIMEOUT)
        .unwrap_or_else(|_| panic!("the list is back\n{}", harness.screen_contents()));
    let row = row_of(&harness.screen_contents(), &post.id);
    assert!(
        row.contains("API freeze on Friday") && !row.contains(UNREAD_MARK),
        "an opened post has no mark: {row:?}"
    );
    harness.inject_keys(keys::ESC).expect("close the view");
    harness
        .wait_for_text_absent("Peer board", TIMEOUT)
        .expect("the view closed");

    let reply = format!("/board reply {} Moved to Monday.\r", post.id);
    harness.inject_keys(reply.as_bytes()).expect("reply");
    // Only the open post names the user as an author. The typed line does not.
    harness
        .wait_for_text("you, in ", TIMEOUT)
        .unwrap_or_else(|_| panic!("the reply shows\n{}", harness.screen_contents()));
    let screen = harness.screen_contents();
    assert!(
        screen.contains("Moved to Monday."),
        "no reply in:\n{screen}"
    );
    assert!(screen.contains("1 reply"), "no reply count in:\n{screen}");

    let stored = store(&content)
        .read_post(&post.id)
        .expect("the store reads")
        .expect("the post is in the store");
    let written = stored.replies.last().expect("the reply is in the store");
    assert_eq!(written.body, "Moved to Monday.");
    assert!(written.author.human, "the reply is the user's: {written:?}");
    assert_eq!(
        other.poll().expect("the poll reads").unread_posts,
        1,
        "the agent of the other session has the reply of the user to read"
    );

    harness.inject_keys(keys::ESC).expect("back to the list");
    harness.inject_keys(keys::ESC).expect("close the view");
    harness.quit().expect("clean quit");
}
