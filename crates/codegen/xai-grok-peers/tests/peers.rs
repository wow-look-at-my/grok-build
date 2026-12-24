// peers.rs holds unread_for_user.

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
fn writes_a_microsecond_apart_keep_their_order() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let to = alice.resolve("web-2222", at(1)).unwrap().unwrap();
    let post = alice.post("a title", "a body", at(1)).unwrap();
    let wanted: Vec<String> = (0..20).map(|n| format!("text {n:02}")).collect();
    for (n, text) in wanted.iter().enumerate() {
        let when = at(2) + Duration::microseconds(n as i64);
        alice.send(&to, text, when).unwrap();
        alice.reply(&post.id, text, when).unwrap();
    }

    let messages: Vec<String> = bob
        .poll()
        .unwrap()
        .messages
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert_eq!(messages, wanted);
    let replies: Vec<String> = alice
        .store()
        .read_post(&post.id)
        .unwrap()
        .unwrap()
        .replies
        .into_iter()
        .map(|reply| reply.body)
        .collect();
    assert_eq!(replies, wanted);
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
fn a_join_removes_the_roster_file_of_a_session_that_stopped_and_keeps_its_mail() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    alice
        .send(bob.me(), "read this when you are back", at(1))
        .unwrap();
    drop(bob);

    let later = at(0) + STALE_AFTER + Duration::seconds(1);
    let _carol = join(&dir, "cccc-3333", "/work/docs", later);
    let on_roster: Vec<String> = store
        .roster()
        .unwrap()
        .into_iter()
        .map(|peer| peer.session_id)
        .collect();
    assert_eq!(on_roster, ["cccc-3333"], "the stopped sessions are gone");

    let mut bob = join(&dir, "bbbb-2222", "/work/web", later);
    assert_eq!(
        bob.poll().unwrap().messages.len(),
        1,
        "a session that comes back finds the message that waited"
    );
}

#[test]
fn a_name_with_a_path_in_it_reaches_no_file() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let outside = TempDir::new().unwrap();
    let evil_id = format!("../../../{}", outside.path().display());
    let mut evil = join(&dir, &evil_id, "/work/evil", at(0));
    alice.send(evil.me(), "text", at(1)).unwrap();

    assert!(
        std::fs::read_dir(outside.path()).unwrap().next().is_none(),
        "nothing is written outside the store"
    );
    assert_eq!(
        evil.poll().unwrap().messages.len(),
        1,
        "a session with an odd id still gets its mail"
    );
    assert!(
        dir.path()
            .join("roster")
            .read_dir()
            .unwrap()
            .all(|entry| entry.unwrap().path().parent() == Some(&dir.path().join("roster"))),
        "every roster file is in the roster folder"
    );
    assert!(
        alice
            .store()
            .read_post("../roster/aaaa-1111")
            .unwrap()
            .is_none()
    );
}

#[test]
fn two_session_ids_that_differ_only_in_an_odd_character_get_two_files() {
    let dir = TempDir::new().unwrap();
    let mut slash = join(&dir, "a/b", "/work/one", at(0));
    let mut dot = join(&dir, "a.b", "/work/two", at(0));
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    assert_eq!(alice.peers(at(1)).unwrap().len(), 2);
    alice.send(slash.me(), "for the slash", at(1)).unwrap();
    assert_eq!(slash.poll().unwrap().messages.len(), 1);
    assert!(dot.poll().unwrap().messages.is_empty());
}

#[test]
fn two_sessions_that_hold_one_handle_are_told_apart_by_their_ids() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    // Both joined at the same moment, so neither saw the other's handle.
    for session_id in ["bbbb-2222", "cccc-2222"] {
        let mut peer = join(&dir, session_id, "/work/web", at(0)).me().clone();
        peer.handle = "web-2222".into();
        store.announce(&peer).unwrap();
    }

    assert_eq!(
        alice.resolve("web-2222", at(1)).unwrap(),
        Err(ResolveError::Ambiguous(vec![
            "bbbb-2222".into(),
            "cccc-2222".into()
        ]))
    );
    let by_id = alice.resolve("cccc-2222", at(1)).unwrap().expect("by id");
    assert_eq!(by_id.session_id, "cccc-2222");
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

#[test]
fn the_board_stamp_changes_with_each_post_and_each_reply_and_with_nothing_else() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let bob = join(&dir, "bbbb-2222", "/work/web", at(0));

    let empty = store.board_stamp().unwrap();
    let post = alice.post("a title", "a body", at(1)).unwrap();
    let with_post = store.board_stamp().unwrap();
    assert_ne!(empty, with_post);

    alice.send(bob.me(), "a direct message", at(2)).unwrap();
    assert_eq!(store.board_stamp().unwrap(), with_post);

    bob.reply(&post.id, "a reply", at(3)).unwrap();
    assert_ne!(store.board_stamp().unwrap(), with_post);
}

#[test]
fn a_poll_that_kept_the_board_still_finds_what_lands_later() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let first = alice.post("first", "body", at(1)).unwrap();

    // Polls with no change between them: the second one uses the kept board.
    assert_eq!(bob.poll().unwrap().unread_posts, 1);
    assert_eq!(bob.poll().unwrap().unread_posts, 1);

    bob.read_post(&first.id).unwrap();
    assert_eq!(
        bob.poll().unwrap().unread_posts,
        0,
        "a read shows at once, with no change on the board"
    );

    alice.reply(&first.id, "more", at(2)).unwrap();
    let second = alice.post("second", "body", at(3)).unwrap();
    let poll = bob.poll().unwrap();
    assert_eq!(poll.unread_posts, 2);
    assert_eq!(
        poll.notices,
        vec![
            BoardNotice::NewReplies {
                id: first.id.clone(),
                title: "first".into(),
                count: 1,
            },
            BoardNotice::NewPost {
                id: second.id,
                title: "second".into(),
                author: alice.me().author(),
            },
        ]
    );
}

#[test]
fn replies_of_two_posts_stay_apart() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let one = alice.post("one", "body", at(1)).unwrap();
    let two = alice.post("two", "body", at(1)).unwrap();
    alice.reply(&one.id, "under one", at(2)).unwrap();
    alice.reply(&two.id, "under two", at(3)).unwrap();
    alice.reply(&one.id, "under one again", at(4)).unwrap();

    let bodies = |id: &str| -> Vec<String> {
        alice
            .store()
            .read_post(id)
            .unwrap()
            .unwrap()
            .replies
            .into_iter()
            .map(|reply| reply.body)
            .collect()
    };
    assert_eq!(bodies(&one.id), ["under one", "under one again"]);
    assert_eq!(bodies(&two.id), ["under two"]);
    let board: Vec<(String, usize)> = alice
        .board()
        .unwrap()
        .into_iter()
        .map(|(post, _)| (post.title, post.replies.len()))
        .collect();
    assert_eq!(board, [("one".to_owned(), 2), ("two".to_owned(), 1)]);
}

/// How many posts hold something the user has not read, as `member` sees the board.
fn unread_for_user(member: &Membership) -> usize {
    member
        .board_for_user()
        .unwrap()
        .into_iter()
        .filter(|(_, unread)| unread.any())
        .count()
}

#[test]
fn the_user_has_read_marks_of_their_own_that_every_session_shows() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    let post = alice.post("API freeze", "from Friday", at(1)).unwrap();
    assert_eq!(unread_for_user(&alice), 1, "the user wrote none of it");
    assert_eq!(unread_for_user(&bob), 1);

    let opened = bob.read_post_as_user(&post.id).unwrap().unwrap();
    assert!(opened.new_post);
    assert_eq!(opened.post.body, "from Friday");
    assert_eq!(unread_for_user(&bob), 0);
    assert_eq!(
        unread_for_user(&alice),
        0,
        "one person reads in every session"
    );

    assert_eq!(
        bob.poll().unwrap().unread_posts,
        1,
        "what the user opened is still unread for the agent"
    );
    bob.read_post(&post.id).unwrap();
    alice.reply(&post.id, "moved to Monday", at(2)).unwrap();
    bob.read_post(&post.id).unwrap();
    let opened = bob.read_post_as_user(&post.id).unwrap().unwrap();
    assert!(!opened.new_post);
    assert_eq!(
        opened.new_replies,
        [true],
        "what the agent read is still new for the user"
    );
    assert_eq!(
        bob.read_post_as_user(&post.id)
            .unwrap()
            .unwrap()
            .new_replies,
        [false]
    );
    assert!(bob.read_post_as_user("nope").unwrap().is_none());
}

#[test]
fn what_the_user_writes_is_news_to_every_agent_and_not_to_the_user() {
    let dir = TempDir::new().unwrap();
    let mut alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let mut bob = join(&dir, "bbbb-2222", "/work/web", at(0));
    alice.poll().unwrap();
    bob.poll().unwrap();

    let post = alice
        .post_as_user("Stop work on the parser", "it moves to another team", at(1))
        .unwrap();
    assert!(post.author.human);
    assert_eq!(post.author.handle, "api-1111");
    assert_eq!(unread_for_user(&bob), 0, "the user wrote it");

    for member in [&mut alice, &mut bob] {
        let notices = member.poll().unwrap().notices;
        assert!(
            matches!(
                notices.as_slice(),
                [BoardNotice::NewPost { author, .. }] if author.human
            ),
            "{} got {notices:?}",
            member.me().handle
        );
    }

    bob.reply(&post.id, "stopped", at(2)).unwrap();
    alice
        .reply_as_user(&post.id, "thanks", at(3))
        .unwrap()
        .expect("the post exists");
    let board = alice.board_for_user().unwrap();
    let (_, unread) = board.first().unwrap();
    assert_eq!(unread.replies, 1, "only the reply of the agent is new");
    assert!(
        alice
            .reply_as_user("nope", "text", at(4))
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_sweep_drops_the_user_s_marks_of_posts_that_are_gone() {
    let dir = TempDir::new().unwrap();
    let alice = join(&dir, "aaaa-1111", "/work/api", at(0));
    let old = alice.post("old", "body", at(1)).unwrap();
    alice.read_post_as_user(&old.id).unwrap();
    let marks = dir.path().join("user-read.json");
    assert!(std::fs::read_to_string(&marks).unwrap().contains(&old.id));

    let later = at(1) + RETENTION + Duration::seconds(1);
    alice.store().sweep(later).unwrap();
    assert!(!std::fs::read_to_string(&marks).unwrap().contains(&old.id));
}
