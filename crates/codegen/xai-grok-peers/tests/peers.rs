use chrono::{DateTime, Duration, Utc};
use tempfile::TempDir;
use xai_grok_peers::{
    BoardNotice, Membership, RETENTION, ResolveError, STALE_AFTER, Store, handle_for,
};

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("a valid time")
}

fn join(dir: &TempDir, session_id: &str, cwd: &str, now: DateTime<Utc>) -> Membership {
    Membership::join(Store::new(dir.path()), session_id, 1, cwd, None, now).expect("join")
}

#[test]
fn a_direct_message_reaches_the_session_it_names_and_no_other() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let mut carol = join(&dir, "cccc-3333", "/work/docs", at(0));

    assert_eq!(bob.me().handle, "web-2222");
    let to = alice
        .resolve("web-2222", at(1))
        .unwrap()
        .expect("bob is on the roster");
    alice.send(&to, "the schema changed", at(1)).unwrap();

    let poll = bob.poll().unwrap();
    assert_eq!(poll.messages.len(), 1);
    let message = poll.messages.first().unwrap();
    assert_eq!(message.text, "the schema changed");
    assert_eq!(message.from.handle, "api-1111");
    assert_eq!(message.from.cwd, "/work/api");

    assert!(
        bob.poll().unwrap().messages.is_empty(),
        "a message is read one time"
    );
    assert!(carol.poll().unwrap().messages.is_empty());
}

#[test]
fn messages_arrive_in_the_order_they_were_sent() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let to = alice.resolve("web-2222", at(1)).unwrap().unwrap();
    for (second, text) in [(1, "first"), (2, "second"), (3, "third")] {
        alice.send(&to, text, at(second)).unwrap();
    }
    let texts: Vec<String> = bob
        .poll()
        .unwrap()
        .messages
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert_eq!(texts, ["first", "second", "third"]);
}

#[test]
fn a_session_with_no_heartbeat_leaves_the_roster() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));

    let later = at(0) + STALE_AFTER + Duration::seconds(1);
    assert!(alice.peers(later).unwrap().is_empty());
    assert_eq!(
        alice.resolve("web-2222", later).unwrap(),
        Err(ResolveError::NotFound)
    );

    bob.heartbeat(true, Some("fix the login page".into()), later)
        .unwrap();
    let peers = alice.peers(later).unwrap();
    assert_eq!(peers.len(), 1);
    let peer = peers.first().unwrap();
    assert!(peer.busy);
    assert_eq!(peer.title.as_deref(), Some("fix the login page"));
}

#[test]
fn a_session_that_leaves_is_gone_at_once() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    bob.leave().unwrap();
    assert!(alice.peers(at(1)).unwrap().is_empty());
}

#[test]
fn a_name_never_finds_the_session_that_asks() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    assert_eq!(
        alice.resolve("api-1111", at(1)).unwrap(),
        Err(ResolveError::NotFound)
    );
}

#[test]
fn the_start_of_a_handle_finds_one_session_and_refuses_two() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    join(&dir, "bbbb-2222", "/work/web", at(0));
    join(&dir, "cccc-3333", "/work/web", at(0));
    join(&dir, "dddd-4444", "/work/docs", at(0));

    let docs = alice.resolve("docs", at(1)).unwrap().expect("one match");
    assert_eq!(docs.session_id, "dddd-4444");
    assert_eq!(
        alice.resolve("web", at(1)).unwrap(),
        Err(ResolveError::Ambiguous(vec![
            "web-2222".into(),
            "web-3333".into()
        ]))
    );
    let by_id = alice.resolve("CCCC-3333", at(1)).unwrap().expect("by id");
    assert_eq!(by_id.handle, "web-3333");
}

#[test]
fn two_sessions_with_the_same_folder_and_id_tail_get_different_handles() {
    let dir = TempDir::new().unwrap();
    let first = join(&dir, "aaaa-9999", "/work/api", at(0));
    let second = join(&dir, "bbbb-9999", "/work/api", at(0));
    assert_eq!(first.me().handle, "api-9999");
    assert_eq!(second.me().handle, "api-bb9999");
}

#[test]
fn a_handle_is_the_folder_name_and_the_tail_of_the_id() {
    assert_eq!(
        handle_for("0199f0c3-1a2b-7c3d-9e4f-5a6b7c8d9e0f", "/home/u/My Project"),
        "my-project-9e0f"
    );
    assert_eq!(handle_for("abcd", "/"), "session-abcd");
}

#[test]
fn a_new_post_is_announced_one_time_and_stays_unread_until_read() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    assert!(bob.poll().unwrap().notices.is_empty());

    let post = alice
        .post(
            "API freeze on Friday",
            "No breaking changes after 5pm.",
            at(1),
        )
        .unwrap();

    let poll = bob.poll().unwrap();
    assert_eq!(
        poll.notices,
        vec![BoardNotice::NewPost {
            id: post.id.clone(),
            title: "API freeze on Friday".into(),
            author: alice.me().author(),
        }]
    );
    assert_eq!(poll.unread_posts, 1);

    let again = bob.poll().unwrap();
    assert!(again.notices.is_empty(), "one notice for one post");
    assert_eq!(again.unread_posts, 1, "told is not read");

    let read = bob.read_post(&post.id).unwrap().expect("the post exists");
    assert_eq!(read.body, "No breaking changes after 5pm.");
    assert_eq!(bob.poll().unwrap().unread_posts, 0);
}

#[test]
fn the_author_of_a_post_is_never_told_about_it() {
    let dir = TempDir::new().unwrap();
    let mut alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    alice.poll().unwrap();
    let post = alice.post("a title", "a body", at(1)).unwrap();
    alice.reply(&post.id, "one more thing", at(2)).unwrap();

    let poll = alice.poll().unwrap();
    assert!(poll.notices.is_empty());
    assert_eq!(poll.unread_posts, 0);
}

#[test]
fn a_reply_is_announced_to_the_sessions_that_did_not_write_it() {
    let dir = TempDir::new().unwrap();
    let mut alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    alice.poll().unwrap();
    bob.poll().unwrap();
    let post = alice
        .post("who owns the auth module", "asking", at(1))
        .unwrap();
    bob.poll().unwrap();
    bob.read_post(&post.id).unwrap();

    bob.reply(&post.id, "web does", at(2))
        .unwrap()
        .expect("the post exists");

    assert_eq!(
        alice.poll().unwrap().notices,
        vec![BoardNotice::NewReplies {
            id: post.id.clone(),
            title: "who owns the auth module".into(),
            count: 1,
        }]
    );
    let poll = bob.poll().unwrap();
    assert!(
        poll.notices.is_empty(),
        "the writer of a reply gets no notice"
    );
    assert_eq!(poll.unread_posts, 0);

    let read = alice.read_post(&post.id).unwrap().unwrap();
    assert_eq!(read.replies.len(), 1);
    assert_eq!(read.replies.first().unwrap().body, "web does");
    assert_eq!(alice.poll().unwrap().unread_posts, 0);
}

#[test]
fn a_reply_to_a_post_that_does_not_exist_writes_nothing() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    assert_eq!(alice.reply("nopost", "hello", at(1)).unwrap(), None);
    assert!(alice.board().unwrap().is_empty());
}

#[test]
fn posts_that_waited_before_a_session_joined_come_as_one_notice() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    alice.post("one", "body", at(1)).unwrap();
    alice.post("two", "body", at(2)).unwrap();

    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(3));
    assert_eq!(
        bob.poll().unwrap().notices,
        vec![BoardNotice::Backlog { unread_posts: 2 }]
    );
    assert!(bob.poll().unwrap().notices.is_empty());
}

#[test]
fn many_new_posts_in_one_poll_come_as_one_notice() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    bob.poll().unwrap();
    for n in 0..6 {
        alice.post(&format!("post {n}"), "body", at(1 + n)).unwrap();
    }
    assert_eq!(
        bob.poll().unwrap().notices,
        vec![BoardNotice::Backlog { unread_posts: 6 }]
    );
}

#[test]
fn a_session_that_joins_again_keeps_what_it_read() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let read_post = alice.post("read before", "body", at(1)).unwrap();
    alice.post("not read", "body", at(2)).unwrap();
    {
        let mut bob = join(&dir, "bbbb-2222", "/work/web", at(3));
        bob.poll().unwrap();
        bob.read_post(&read_post.id).unwrap();
        bob.leave().unwrap();
    }

    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(10));
    let poll = bob.poll().unwrap();
    assert!(poll.notices.is_empty(), "both posts were announced before");
    assert_eq!(poll.unread_posts, 1);
    let unread: Vec<String> = bob
        .board()
        .unwrap()
        .into_iter()
        .filter(|(_, unread)| unread.any())
        .map(|(post, _)| post.title)
        .collect();
    assert_eq!(unread, ["not read"]);
}

#[test]
fn the_board_lists_the_post_with_the_newest_activity_first() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let old = alice.post("old", "body", at(1)).unwrap();
    alice.post("new", "body", at(2)).unwrap();
    let titles = |m: &Membership| -> Vec<String> {
        m.board()
            .unwrap()
            .into_iter()
            .map(|(post, _)| post.title)
            .collect()
    };
    assert_eq!(titles(&alice), ["new", "old"]);
    alice.reply(&old.id, "bump", at(3)).unwrap();
    assert_eq!(titles(&alice), ["old", "new"]);
}

#[test]
fn the_sweep_removes_what_nobody_touched_for_the_retention_time() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let stale = alice.post("stale", "body", at(1)).unwrap();
    let active = alice.post("active", "body", at(1)).unwrap();
    alice.send(bob.me(), "never read", at(1)).unwrap();

    let late = at(1) + RETENTION + Duration::seconds(1);
    alice.reply(&active.id, "still going", late).unwrap();
    let removed = store.sweep(late).unwrap();

    // The stale post, the direct message, and both roster files.
    assert_eq!(removed, 4);
    assert!(store.read_post(&stale.id).unwrap().is_none());
    assert!(store.read_post(&active.id).unwrap().is_some());
    assert!(store.take_inbox("bbbb-2222").unwrap().is_empty());
}

#[test]
fn a_name_with_a_path_in_it_reaches_no_file() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut evil = alice.me().clone();
    evil.session_id = "../../outside".into();
    let error = alice.send(&evil, "text", at(1)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        alice
            .store()
            .read_post("../roster/aaaa-1111")
            .unwrap()
            .is_none()
    );
    assert!(
        Membership::join(Store::new(dir.path()), "../x", 1, "/work", None, at(0)).is_err(),
        "a session id with a path in it gets no roster file"
    );
}

#[test]
fn a_file_that_does_not_parse_is_skipped() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    alice.post("good", "body", at(1)).unwrap();
    std::fs::write(dir.path().join("board").join("broken.json"), "{not json").unwrap();
    std::fs::write(dir.path().join("roster").join("broken.json"), "").unwrap();
    assert_eq!(alice.board().unwrap().len(), 1);
    assert!(alice.peers(at(1)).unwrap().is_empty());
}

#[test]
fn posts_written_at_the_same_time_from_many_threads_all_land() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    std::thread::scope(|scope| {
        for n in 0..8 {
            let store = store.clone();
            scope.spawn(move || {
                let member =
                    Membership::join(store, &format!("sess-{n}"), 1, "/work", None, at(0)).unwrap();
                for k in 0..5 {
                    member.post(&format!("{n}-{k}"), "body", at(1)).unwrap();
                }
            });
        }
    });
    let posts = store.posts().unwrap();
    assert_eq!(posts.len(), 40);
    let mut ids: Vec<&str> = posts.iter().map(|post| post.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 40, "every post has its own id");
}
