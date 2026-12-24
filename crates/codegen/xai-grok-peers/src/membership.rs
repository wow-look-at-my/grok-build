//! One session's seat on the peer network: its roster entry, inbox and read marks.

use std::io;

use chrono::{DateTime, Utc};

use crate::board::{Post, Reply};
use crate::fsio;
use crate::read_state::{ReadState, Reader, Unread};
use crate::roster::{Peer, ResolveError};
use crate::store::{Author, BoardStamp, DirectMessage, Store};

/// A post as the user opens it, with what was new for the user before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPost {
    pub post: Post,
    /// The user had not opened the post before.
    pub new_post: bool,
    /// For each reply of the post, whether the user had not read it before.
    pub new_replies: Vec<bool>,
}

/// One poll announces at most this many posts by name. More become one [`BoardNotice::Backlog`].
const NOTICES_BY_NAME_MAX: usize = 5;

/// Something on the board that the session was not told about before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardNotice {
    /// Unread posts wait. The session lists the board to see which.
    Backlog { unread_posts: usize },
    NewPost {
        id: String,
        title: String,
        author: Author,
    },
    NewReplies {
        id: String,
        title: String,
        count: usize,
    },
}

/// What one poll found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Poll {
    /// Direct messages, oldest first. They are gone from the inbox.
    pub messages: Vec<DirectMessage>,
    pub notices: Vec<BoardNotice>,
    /// Posts that hold something the session has not read.
    pub unread_posts: usize,
    /// How many posts and how many replies the board holds. A view of the board reads it again when one changes.
    pub board_size: (usize, usize),
}

/// A session on the peer network. The session's poll task and its tools share one.
#[derive(Debug)]
pub struct Membership {
    store: Store,
    me: Peer,
    read: ReadState,
    polled: bool,
    /// The board as the last poll read it, with the stamp it had then.
    board_cache: Option<(BoardStamp, Vec<Post>)>,
}

impl Membership {
    /// Put the session on the roster. A session that joins again keeps its read marks.
    pub fn join(
        store: Store,
        session_id: &str,
        pid: u32,
        cwd: &str,
        title: Option<String>,
        now: DateTime<Utc>,
    ) -> io::Result<Self> {
        if let Err(error) = store.sweep(now) {
            tracing::warn!(%error, "peer store: the sweep of old files failed");
        }
        let me = Peer {
            session_id: session_id.to_owned(),
            handle: store.free_handle(session_id, cwd, now)?,
            pid,
            cwd: cwd.to_owned(),
            title,
            busy: false,
            started_at: now,
            seen_at: now,
        };
        store.announce(&me)?;
        let read = fsio::read_json::<ReadState>(&store.read_file(session_id))?.unwrap_or_default();
        Ok(Self {
            store,
            me,
            read,
            polled: false,
            board_cache: None,
        })
    }

    pub fn me(&self) -> &Peer {
        &self.me
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Write the roster entry again, so the other sessions see this as live.
    pub fn heartbeat(
        &mut self,
        busy: bool,
        title: Option<String>,
        now: DateTime<Utc>,
    ) -> io::Result<()> {
        self.me.busy = busy;
        if title.is_some() {
            self.me.title = title;
        }
        self.me.seen_at = now;
        self.store.announce(&self.me)
    }

    /// Take the session off the roster. Its inbox and read marks stay.
    pub fn leave(&self) -> io::Result<()> {
        self.store.withdraw(&self.me.session_id)
    }

    /// The other live sessions.
    pub fn peers(&self, now: DateTime<Utc>) -> io::Result<Vec<Peer>> {
        Ok(self
            .store
            .live_peers(now)?
            .into_iter()
            .filter(|peer| peer.session_id != self.me.session_id)
            .collect())
    }

    /// Find one other live session by name.
    pub fn resolve(
        &self,
        name: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Result<Peer, ResolveError>> {
        self.store.resolve(name, &self.me.session_id, now)
    }

    /// Send `text` to `to` as a direct message.
    pub fn send(&self, to: &Peer, text: &str, now: DateTime<Utc>) -> io::Result<()> {
        self.store.send(
            &to.session_id,
            &DirectMessage {
                from: self.me.author(),
                text: text.to_owned(),
                sent_at: now,
            },
        )
    }

    /// Every post, with what this session has not read in it.
    pub fn board(&self) -> io::Result<Vec<(Post, Unread)>> {
        Ok(self
            .store
            .posts()?
            .into_iter()
            .map(|post| {
                let unread = self
                    .read
                    .unread(&post, Reader::Session(&self.me.session_id));
                (post, unread)
            })
            .collect())
    }

    /// Every post, with what the user has not opened in it.
    pub fn board_for_user(&self) -> io::Result<Vec<(Post, Unread)>> {
        let read = self.store.user_read()?;
        Ok(self
            .store
            .posts()?
            .into_iter()
            .map(|post| {
                let unread = read.unread(&post, Reader::User);
                (post, unread)
            })
            .collect())
    }

    /// Open one post for the user and mark it read for the user. The marks of
    /// the agent stay. `None` means no post has that id.
    pub fn read_post_as_user(&self, post_id: &str) -> io::Result<Option<OpenedPost>> {
        let Some(post) = self.store.read_post(post_id)? else {
            return Ok(None);
        };
        let mut read = self.store.user_read()?;
        let new_post = read.unread(&post, Reader::User).post;
        let new_replies = post
            .replies
            .iter()
            .map(|reply| read.reply_is_unread(&post, reply, Reader::User))
            .collect();
        read.mark_read(&post);
        self.store.save_user_read(&read)?;
        Ok(Some(OpenedPost {
            post,
            new_post,
            new_replies,
        }))
    }

    /// The user as the author of what the user writes in this session.
    fn user(&self) -> Author {
        Author {
            human: true,
            ..self.me.author()
        }
    }

    /// Write a post that the user typed in this session.
    pub fn post_as_user(&self, title: &str, body: &str, now: DateTime<Utc>) -> io::Result<Post> {
        self.store.post(&self.user(), title, body, now)
    }

    /// Write a reply that the user typed in this session. `None` means no post has that id.
    pub fn reply_as_user(
        &self,
        post_id: &str,
        body: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Option<Reply>> {
        self.store.reply(post_id, &self.user(), body, now)
    }

    /// Read one post and mark it read. `None` means no post has that id.
    pub fn read_post(&mut self, post_id: &str) -> io::Result<Option<Post>> {
        let Some(post) = self.store.read_post(post_id)? else {
            return Ok(None);
        };
        self.read.mark_read(&post);
        self.save_read()?;
        Ok(Some(post))
    }

    pub fn post(&self, title: &str, body: &str, now: DateTime<Utc>) -> io::Result<Post> {
        self.store.post(&self.me.author(), title, body, now)
    }

    /// Reply under a post. `None` means no post has that id.
    pub fn reply(
        &self,
        post_id: &str,
        body: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Option<Reply>> {
        self.store.reply(post_id, &self.me.author(), body, now)
    }

    /// Take the inbox and find what is new on the board.
    pub fn poll(&mut self) -> io::Result<Poll> {
        let messages = self.store.take_inbox(&self.me.session_id)?;
        // The stamp is read first. A post that lands after it changes the next stamp, so no poll keeps a stale board.
        let stamp = self.store.board_stamp()?;
        let posts = match self.board_cache.take() {
            Some((seen, posts)) if seen == stamp => posts,
            _ => self.store.posts()?,
        };
        let me = self.me.session_id.clone();
        let me = Reader::Session(&me);
        let mut fresh: Vec<(&Post, Unread)> = posts
            .iter()
            .map(|post| (post, self.read.unannounced(post, me)))
            .filter(|(_, unread)| unread.any())
            .collect();
        // Oldest first, so the notices read in the order the posts were written.
        fresh.reverse();
        let unread_posts = posts
            .iter()
            .filter(|post| self.read.unread(post, me).any())
            .count();
        let notices = if fresh.is_empty() {
            Vec::new()
        } else if !self.polled || fresh.len() > NOTICES_BY_NAME_MAX {
            vec![BoardNotice::Backlog { unread_posts }]
        } else {
            fresh
                .iter()
                .map(|(post, unread)| {
                    if unread.post {
                        BoardNotice::NewPost {
                            id: post.id.clone(),
                            title: post.title.clone(),
                            author: post.author.clone(),
                        }
                    } else {
                        BoardNotice::NewReplies {
                            id: post.id.clone(),
                            title: post.title.clone(),
                            count: unread.replies,
                        }
                    }
                })
                .collect()
        };
        let changed = !fresh.is_empty();
        let fresh_ids: Vec<String> = fresh.iter().map(|(post, _)| post.id.clone()).collect();
        for post in posts.iter().filter(|post| fresh_ids.contains(&post.id)) {
            self.read.mark_notified(post);
        }
        self.polled = true;
        if changed {
            self.read.retain_posts(&posts);
            self.save_read()?;
        }
        let board_size = (
            posts.len(),
            posts.iter().map(|post| post.replies.len()).sum(),
        );
        self.board_cache = Some((stamp, posts));
        Ok(Poll {
            messages,
            notices,
            unread_posts,
            board_size,
        })
    }

    fn save_read(&self) -> io::Result<()> {
        fsio::write_json(&self.store.read_file(&self.me.session_id), &self.read)
    }
}
