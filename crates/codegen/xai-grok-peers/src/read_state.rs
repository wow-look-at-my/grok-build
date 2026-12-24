//! What one session has read on the board, and what it was told about.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board::{Post, Reply};
use crate::store::Author;

/// How far one reader got in one post. The empty string means the post and
/// none of its replies. A reply id means that reply and every older one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notified: Option<String>,
}

/// The read marks of one session, keyed by post id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadState {
    #[serde(default)]
    posts: BTreeMap<String, Mark>,
}

/// What a session has not read in one post.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unread {
    /// The session has not read the post itself.
    pub post: bool,
    /// Replies from other sessions that it has not read.
    pub replies: usize,
}

impl Unread {
    pub fn any(self) -> bool {
        self.post || self.replies > 0
    }
}

/// Who reads the board. Nothing a reader wrote itself is unread for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader<'a> {
    /// The agent of the session with this id.
    Session(&'a str),
    /// The user, in the board view of any session.
    User,
}

impl Reader<'_> {
    fn wrote(self, author: &Author) -> bool {
        match self {
            // What the user wrote in a session is news to the agent of that session too.
            Reader::Session(session_id) => !author.human && author.session_id == session_id,
            Reader::User => author.human,
        }
    }
}

fn is_past(reply: &Reply, through: Option<&str>, reader: Reader<'_>) -> bool {
    !reader.wrote(&reply.author) && through.is_none_or(|through| reply.id.as_str() > through)
}

/// What a post holds past `through`, without what `reader` wrote itself.
fn past(post: &Post, through: Option<&str>, reader: Reader<'_>) -> Unread {
    let replies = post
        .replies
        .iter()
        .filter(|reply| is_past(reply, through, reader))
        .count();
    Unread {
        post: through.is_none() && !reader.wrote(&post.author),
        replies,
    }
}

/// The newest reply id of `post`, or the empty string for a post with no reply.
fn newest(post: &Post) -> String {
    post.replies
        .last()
        .map(|reply| reply.id.clone())
        .unwrap_or_default()
}

impl ReadState {
    fn read_through(&self, post: &Post) -> Option<&str> {
        self.posts
            .get(&post.id)
            .and_then(|mark| mark.read.as_deref())
    }

    /// What `reader` has not read in `post`.
    pub fn unread(&self, post: &Post, reader: Reader<'_>) -> Unread {
        past(post, self.read_through(post), reader)
    }

    /// Whether `reader` has not read `reply` of `post`.
    pub fn reply_is_unread(&self, post: &Post, reply: &Reply, reader: Reader<'_>) -> bool {
        is_past(reply, self.read_through(post), reader)
    }

    /// What `reader` has neither read nor been told about in `post`.
    pub fn unannounced(&self, post: &Post, reader: Reader<'_>) -> Unread {
        let mark = self.posts.get(&post.id);
        let read = mark.and_then(|mark| mark.read.as_deref());
        let notified = mark.and_then(|mark| mark.notified.as_deref());
        // The later of the marks. `None` sorts before every string.
        past(post, read.max(notified), reader)
    }

    /// Record that the session read `post` and every reply it holds now.
    pub fn mark_read(&mut self, post: &Post) {
        self.posts.entry(post.id.clone()).or_default().read = Some(newest(post));
    }

    /// Record that the session was told about `post` and every reply it holds now.
    pub fn mark_notified(&mut self, post: &Post) {
        self.posts.entry(post.id.clone()).or_default().notified = Some(newest(post));
    }

    /// Drop the marks of posts that are gone. Returns whether a mark went.
    pub fn retain_posts(&mut self, posts: &[Post]) -> bool {
        let before = self.posts.len();
        self.posts
            .retain(|id, _| posts.iter().any(|post| &post.id == id));
        self.posts.len() != before
    }
}
