//! Which sessions run now, and how a name finds one of them.

use std::io;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::fsio;
use crate::store::{Author, Store};

/// A session that wrote no heartbeat for this long counts as stopped.
pub const STALE_AFTER: chrono::Duration = chrono::Duration::seconds(30);

const HANDLE_NAME_MAX: usize = 24;
const HANDLE_ID_CHARS: usize = 4;

/// One session on the roster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub session_id: String,
    /// The short name another session addresses this by.
    pub handle: String,
    pub pid: u32,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A turn runs in the session.
    #[serde(default)]
    pub busy: bool,
    pub started_at: DateTime<Utc>,
    /// The last heartbeat.
    pub seen_at: DateTime<Utc>,
}

impl Peer {
    pub fn author(&self) -> Author {
        Author {
            session_id: self.session_id.clone(),
            handle: self.handle.clone(),
            cwd: self.cwd.clone(),
            human: false,
        }
    }

    pub fn is_live(&self, now: DateTime<Utc>) -> bool {
        now - self.seen_at < STALE_AFTER
    }
}

/// Why a name found no session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    NotFound,
    /// A name for each session the name fits: its handle, or its session id when the handles are the same.
    Ambiguous(Vec<String>),
}

/// The handle of a session: the folder name, then the last characters of the session id.
pub fn handle_for(session_id: &str, cwd: &str) -> String {
    handle_with(session_id, cwd, HANDLE_ID_CHARS)
}

fn handle_with(session_id: &str, cwd: &str, id_chars: usize) -> String {
    let folder = Path::new(cwd)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name: String = folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(HANDLE_NAME_MAX)
        .collect();
    name = name.trim_matches('-').to_owned();
    if name.is_empty() {
        name = "session".to_owned();
    }
    let id: Vec<char> = session_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let tail: String = id.iter().skip(id.len().saturating_sub(id_chars)).collect();
    format!("{name}-{tail}")
}

impl Store {
    /// Write the roster file of `peer`. A session calls this at each heartbeat.
    pub fn announce(&self, peer: &Peer) -> io::Result<()> {
        fsio::write_json(&self.roster_file(&peer.session_id), peer)
    }

    /// Remove the roster file of a session that ends.
    pub fn withdraw(&self, session_id: &str) -> io::Result<()> {
        fsio::remove(&self.roster_file(session_id))
    }

    /// Every roster file, live or not.
    pub fn roster(&self) -> io::Result<Vec<Peer>> {
        let mut peers = Vec::new();
        for path in fsio::json_files(&self.roster_dir())? {
            if let Some(peer) = fsio::read_json::<Peer>(&path)? {
                peers.push(peer);
            }
        }
        Ok(peers)
    }

    /// The sessions that run now, oldest first.
    pub fn live_peers(&self, now: DateTime<Utc>) -> io::Result<Vec<Peer>> {
        let mut peers: Vec<Peer> = self
            .roster()?
            .into_iter()
            .filter(|peer| peer.is_live(now))
            .collect();
        peers.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        Ok(peers)
    }

    /// A handle for `session_id` that no other live session has.
    pub fn free_handle(
        &self,
        session_id: &str,
        cwd: &str,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        let taken: Vec<String> = self
            .live_peers(now)?
            .into_iter()
            .filter(|peer| peer.session_id != session_id)
            .map(|peer| peer.handle)
            .collect();
        let id_len = session_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .count();
        let mut id_chars = HANDLE_ID_CHARS;
        loop {
            let handle = handle_with(session_id, cwd, id_chars);
            if !taken.contains(&handle) || id_chars >= id_len {
                return Ok(handle);
            }
            id_chars += 2;
        }
    }

    /// Find one live session by its handle, its session id, or the start of either.
    /// `except` is the session that asks, which a name never finds.
    pub fn resolve(
        &self,
        name: &str,
        except: &str,
        now: DateTime<Utc>,
    ) -> io::Result<Result<Peer, ResolveError>> {
        let name = name.trim().to_ascii_lowercase();
        let peers: Vec<Peer> = self
            .live_peers(now)?
            .into_iter()
            .filter(|peer| peer.session_id != except)
            .collect();
        if name.is_empty() {
            return Ok(Err(ResolveError::NotFound));
        }
        if let Some(peer) = peers
            .iter()
            .find(|peer| peer.session_id.to_ascii_lowercase() == name)
        {
            return Ok(Ok(peer.clone()));
        }
        // Sessions that joined at the same moment can hold one handle. Their ids tell them apart.
        let by_handle: Vec<&Peer> = peers
            .iter()
            .filter(|peer| peer.handle.to_ascii_lowercase() == name)
            .collect();
        match by_handle.as_slice() {
            [] => {}
            [peer] => return Ok(Ok((*peer).clone())),
            many => {
                return Ok(Err(ResolveError::Ambiguous(
                    many.iter().map(|peer| peer.session_id.clone()).collect(),
                )));
            }
        }
        let starts: Vec<&Peer> = peers
            .iter()
            .filter(|peer| {
                peer.handle.to_ascii_lowercase().starts_with(&name)
                    || peer.session_id.to_ascii_lowercase().starts_with(&name)
            })
            .collect();
        Ok(match starts.as_slice() {
            [] => Err(ResolveError::NotFound),
            [peer] => Ok((*peer).clone()),
            many => Err(ResolveError::Ambiguous(
                many.iter().map(|peer| peer.handle.clone()).collect(),
            )),
        })
    }
}
