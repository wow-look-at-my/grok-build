//! The message board: posts every session can read, and the replies under each.

use std::fs;
use std::io;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::fsio;
use crate::store::{Author, Store};

const POST_ID_CHARS: usize = 6;
const POST_ID_TRIES: usize = 16;

/// One reply under a post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The file name of the reply. It sorts by time.
    #[serde(skip)]
    pub id: String,
    pub author: Author,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// One post with its replies, oldest reply first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    #[serde(skip)]
    pub id: String,
    pub title: String,
    pub body: String,
    pub author: Author,
    pub created_at: DateTime<Utc>,
    #[serde(skip)]
    pub replies: Vec<Reply>,
}

impl Post {
    /// When the post or its newest reply was written.
    pub fn last_activity(&self) -> DateTime<Utc> {
        self.replies
            .last()
            .map_or(self.created_at, |reply| reply.created_at)
    }
}

impl Store {
    /// Write a new post and return it with its id.
    pub fn post(
        &self,
        author: &Author,
        title: &str,
        body: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Post> {
        let mut post = Post {
            id: String::new(),
            title: title.to_owned(),
            body: body.to_owned(),
            author: author.clone(),
            created_at: now,
            replies: Vec::new(),
        };
        for _ in 0..POST_ID_TRIES {
            let random = uuid::Uuid::new_v4().simple().to_string();
            let id = random.get(..POST_ID_CHARS).unwrap_or(&random).to_owned();
            let path = self.board_dir().join(format!("{id}.json"));
            if fsio::write_json_new(&path, &post)? {
                post.id = id;
                return Ok(post);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free post id after several tries",
        ))
    }

    /// Write a reply under `post_id`. `None` means no post has that id.
    pub fn reply(
        &self,
        post_id: &str,
        author: &Author,
        body: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Option<Reply>> {
        if self.read_post(post_id)?.is_none() {
            return Ok(None);
        }
        let mut reply = Reply {
            id: fsio::time_ordered_name(now),
            author: author.clone(),
            body: body.to_owned(),
            created_at: now,
        };
        let path = self.replies_dir(post_id).join(format!("{}.json", reply.id));
        fsio::write_json(&path, &reply)?;
        reply.id = fsio::stem(&path);
        Ok(Some(reply))
    }

    /// One post with its replies. `None` means no post has that id.
    pub fn read_post(&self, post_id: &str) -> io::Result<Option<Post>> {
        if !fsio::is_safe_name(post_id) {
            return Ok(None);
        }
        let path = self.board_dir().join(format!("{post_id}.json"));
        let Some(mut post) = fsio::read_json::<Post>(&path)? else {
            return Ok(None);
        };
        post.id = post_id.to_owned();
        for path in fsio::json_files(&self.replies_dir(post_id))? {
            if let Some(mut reply) = fsio::read_json::<Reply>(&path)? {
                reply.id = fsio::stem(&path);
                post.replies.push(reply);
            }
        }
        Ok(Some(post))
    }

    /// Every post with its replies. The post with the newest activity is first.
    pub fn posts(&self) -> io::Result<Vec<Post>> {
        let mut posts = Vec::new();
        for path in fsio::json_files(&self.board_dir())? {
            if let Some(post) = self.read_post(&fsio::stem(&path))? {
                posts.push(post);
            }
        }
        posts.sort_by(|a, b| {
            b.last_activity()
                .cmp(&a.last_activity())
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(posts)
    }

    /// Remove a post and its replies. Returns how many files it removed.
    pub(crate) fn remove_post(&self, post_id: &str) -> io::Result<usize> {
        let replies = self.replies_dir(post_id);
        let mut removed = 0;
        for path in fsio::json_files(&replies)? {
            fsio::remove(&path)?;
            removed += 1;
        }
        let _ = fs::remove_dir(&replies);
        fsio::remove(&self.board_dir().join(format!("{post_id}.json")))?;
        Ok(removed + 1)
    }
}
