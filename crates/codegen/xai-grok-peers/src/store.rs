//! The store directory and the direct-message inboxes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::fsio;
use crate::read_state::ReadState;

/// A message or a post that nobody touched for this long is removed by [`Store::sweep`].
pub const RETENTION: chrono::Duration = chrono::Duration::days(14);

const ROSTER_DIR: &str = "roster";
const INBOX_DIR: &str = "inbox";
const BOARD_DIR: &str = "board";
const REPLIES_DIR: &str = "replies";
const READ_DIR: &str = "read";
const USER_READ_FILE: &str = "user-read.json";

/// Who wrote a message, a post or a reply, and in which session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub session_id: String,
    pub handle: String,
    pub cwd: String,
    /// The user wrote it in the board view of the session. The agent of the session did not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub human: bool,
}

/// One message from a session to another session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectMessage {
    pub from: Author,
    pub text: String,
    pub sent_at: DateTime<Utc>,
}

/// When a directory last changed and how many entries it holds. `None` for a directory that does not exist.
type DirStamp = Option<(std::time::SystemTime, usize)>;

/// See [`Store::board_stamp`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardStamp {
    posts: DirStamp,
    replies: DirStamp,
}

fn dir_stamp(dir: &Path) -> io::Result<DirStamp> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let count = entries.count();
    Ok(Some((fs::metadata(dir)?.modified()?, count)))
}

/// The files of the peer network. Each method reads the directory again, so a
/// `Store` holds no state and a copy is as good as the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The store of this user: `$GROK_HOME/peers`.
    pub fn for_grok_home() -> Self {
        Self::new(Self::default_root())
    }

    pub fn default_root() -> PathBuf {
        xai_dirs::grok_home().join("peers")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn roster_file(&self, session_id: &str) -> PathBuf {
        self.root
            .join(ROSTER_DIR)
            .join(format!("{}.json", fsio::file_key(session_id)))
    }

    pub(crate) fn roster_dir(&self) -> PathBuf {
        self.root.join(ROSTER_DIR)
    }

    fn inbox_dir(&self, session_id: &str) -> PathBuf {
        self.root.join(INBOX_DIR).join(fsio::file_key(session_id))
    }

    pub(crate) fn board_dir(&self) -> PathBuf {
        self.root.join(BOARD_DIR)
    }

    /// Every reply is one file here, named for its post and then for itself.
    pub(crate) fn replies_dir(&self) -> PathBuf {
        self.root.join(REPLIES_DIR)
    }

    /// A value that changes when a post or a reply is added or removed.
    /// A poll compares it with the last one and reads the board only after a change.
    pub fn board_stamp(&self) -> io::Result<BoardStamp> {
        Ok(BoardStamp {
            posts: dir_stamp(&self.board_dir())?,
            replies: dir_stamp(&self.replies_dir())?,
        })
    }

    pub(crate) fn read_file(&self, session_id: &str) -> PathBuf {
        self.root
            .join(READ_DIR)
            .join(format!("{}.json", fsio::file_key(session_id)))
    }

    /// The read marks of the user. One file for every session, because one person reads in all of them.
    fn user_read_file(&self) -> PathBuf {
        self.root.join(USER_READ_FILE)
    }

    pub(crate) fn user_read(&self) -> io::Result<ReadState> {
        Ok(fsio::read_json::<ReadState>(&self.user_read_file())?.unwrap_or_default())
    }

    pub(crate) fn save_user_read(&self, read: &ReadState) -> io::Result<()> {
        fsio::write_json(&self.user_read_file(), read)
    }

    /// Put `message` in the inbox of `to_session_id`. The receiver takes it at its next poll.
    pub fn send(&self, to_session_id: &str, message: &DirectMessage) -> io::Result<()> {
        let name = fsio::time_ordered_name(message.sent_at);
        let path = self.inbox_dir(to_session_id).join(format!("{name}.json"));
        fsio::write_json(&path, message)
    }

    /// Read every message in the inbox of `session_id`, oldest first, and
    /// remove each read.
    pub fn take_inbox(&self, session_id: &str) -> io::Result<Vec<DirectMessage>> {
        let mut messages = Vec::new();
        for path in fsio::json_files(&self.inbox_dir(session_id))? {
            if let Some(message) = fsio::read_json::<DirectMessage>(&path)? {
                messages.push(message);
            }
            fsio::remove(&path)?;
        }
        Ok(messages)
    }

    /// Remove what is older than [`RETENTION`]: a post with no new reply and an
    /// unread direct message. Also remove the roster file of each session that
    /// writes no heartbeat. A session that only paused writes its file again.
    /// Returns how many files it removed.
    pub fn sweep(&self, now: DateTime<Utc>) -> io::Result<usize> {
        let cutoff = now - RETENTION;
        let mut removed = 0;
        let mut kept = Vec::new();
        for post in self.posts()? {
            if post.last_activity() < cutoff {
                removed += self.remove_post(&post.id)?;
            } else {
                kept.push(post);
            }
        }
        let mut user_read = self.user_read()?;
        if user_read.retain_posts(&kept) {
            self.save_user_read(&user_read)?;
        }
        for peer in self.roster()? {
            if !peer.is_live(now) {
                fsio::remove(&self.roster_file(&peer.session_id))?;
                removed += 1;
            }
        }
        let inboxes = match fs::read_dir(self.root.join(INBOX_DIR)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
            Err(e) => return Err(e),
        };
        for inbox in inboxes {
            let inbox = inbox?.path();
            for path in fsio::json_files(&inbox)? {
                let stale = fsio::read_json::<DirectMessage>(&path)?
                    .is_none_or(|message| message.sent_at < cutoff);
                if stale {
                    fsio::remove(&path)?;
                    removed += 1;
                }
            }
            // Succeeds only on an empty directory.
            let _ = fs::remove_dir(&inbox);
        }
        Ok(removed)
    }
}
