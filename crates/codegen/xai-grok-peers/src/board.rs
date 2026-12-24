//! The message board: posts every session can read, and the replies under each.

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
    /// The part of the file name after the post id. It sorts by time.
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
        let path = self
            .replies_dir()
            .join(format!("{post_id}.{}.json", reply.id));
        fsio::write_json(&path, &reply)?;
        Ok(Some(reply))
    }

    /// Every reply file, as the post id and the reply id in its name, sorted by name.
    fn reply_files(&self) -> io::Result<Vec<(String, String, std::path::PathBuf)>> {
        let mut files = Vec::new();
        for path in fsio::json_files(&self.replies_dir())? {
            let stem = fsio::stem(&path);
            if let Some((post_id, reply_id)) = stem.split_once('.') {
                files.push((post_id.to_owned(), reply_id.to_owned(), path));
            }
        }
        Ok(files)
    }

    fn read_reply(path: &std::path::Path, reply_id: String) -> io::Result<Option<Reply>> {
        Ok(fsio::read_json::<Reply>(path)?.map(|mut reply| {
            reply.id = reply_id;
            reply
        }))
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
        for (of_post, reply_id, path) in self.reply_files()? {
            if of_post == post_id
                && let Some(reply) = Self::read_reply(&path, reply_id)?
            {
                post.replies.push(reply);
            }
        }
        Ok(Some(post))
    }

    /// Every post with its replies. The post with the newest activity is first.
    pub fn posts(&self) -> io::Result<Vec<Post>> {
        let mut posts = Vec::new();
        for path in fsio::json_files(&self.board_dir())? {
            if let Some(mut post) = fsio::read_json::<Post>(&path)? {
                post.id = fsio::stem(&path);
                posts.push(post);
            }
        }
        for (of_post, reply_id, path) in self.reply_files()? {
            if let Some(post) = posts.iter_mut().find(|post| post.id == of_post)
                && let Some(reply) = Self::read_reply(&path, reply_id)?
            {
                post.replies.push(reply);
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
        let mut removed = 0;
        for (of_post, _, path) in self.reply_files()? {
            if of_post == post_id {
                fsio::remove(&path)?;
                removed += 1;
            }
        }
        fsio::remove(&self.board_dir().join(format!("{post_id}.json")))?;
        Ok(removed + 1)
    }
}
