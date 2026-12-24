//! What one session has read on the board, and what it was told about.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board::Post;

/// How far one session got in one post. The empty string means the post and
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

/// What a post holds past `through`, without what `session_id` wrote itself.
fn past(post: &Post, through: Option<&str>, session_id: &str) -> Unread {
    let replies = post
        .replies
        .iter()
        .filter(|reply| reply.author.session_id != session_id)
        .filter(|reply| through.is_none_or(|through| reply.id.as_str() > through))
        .count();
    Unread {
        post: through.is_none() && post.author.session_id != session_id,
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
    /// What `session_id` has not read in `post`.
    pub fn unread(&self, post: &Post, session_id: &str) -> Unread {
        let mark = self.posts.get(&post.id);
        past(post, mark.and_then(|mark| mark.read.as_deref()), session_id)
    }

    /// What `session_id` has neither read nor been told about in `post`.
    pub fn unannounced(&self, post: &Post, session_id: &str) -> Unread {
        let mark = self.posts.get(&post.id);
        let read = mark.and_then(|mark| mark.read.as_deref());
        let notified = mark.and_then(|mark| mark.notified.as_deref());
        // The later of the marks. `None` sorts before every string.
        past(post, read.max(notified), session_id)
    }

    /// Record that the session read `post` and every reply it holds now.
    pub fn mark_read(&mut self, post: &Post) {
        self.posts.entry(post.id.clone()).or_default().read = Some(newest(post));
    }

    /// Record that the session was told about `post` and every reply it holds now.
    pub fn mark_notified(&mut self, post: &Post) {
        self.posts.entry(post.id.clone()).or_default().notified = Some(newest(post));
    }

    /// Drop the marks of posts that are gone.
    pub fn retain_posts(&mut self, posts: &[Post]) {
        self.posts
            .retain(|id, _| posts.iter().any(|post| &post.id == id));
    }
}
