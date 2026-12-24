//! `example.invalid/peers/board`: the message board as the user reads it and writes on it.

use agent_client_protocol as acp;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::{ExtResult, parse_params, to_raw_response};
use crate::agent::MvpAgent;
use crate::session::SessionCommand;

pub const PEER_BOARD_METHOD: &str = "example.invalid/peers/board";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerBoardRequest {
    pub session_id: String,
    pub op: PeerBoardOp,
}

/// What the user does on the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerBoardOp {
    /// List the posts and the other sessions.
    List,
    /// Open one post. Marks it read for the user.
    Read { id: String },
    /// Write a post as the user.
    Post { title: String, body: String },
    /// Write a reply as the user.
    Reply { id: String, body: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PeerBoardResponse {
    /// The session is not on the network. `reason` is a sentence for the user.
    Off {
        reason: String,
    },
    /// The answer to [`PeerBoardOp::List`].
    Board(PeerBoard),
    /// The post after a read, a new post or a reply.
    Post(PeerPost),
    UnknownPost {
        id: String,
    },
    /// The text does not fit the board. `reason` is a sentence for the user.
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerBoard {
    /// The handle of the session that answers.
    pub handle: String,
    /// The other sessions that run now.
    pub sessions: Vec<PeerSession>,
    /// The post with the newest activity is first.
    pub posts: Vec<PeerPostRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSession {
    pub handle: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerAuthor {
    /// The handle of the session it was written in.
    pub handle: String,
    pub cwd: String,
    /// The user wrote it. The agent of the session did not.
    pub user: bool,
}

/// One post in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerPostRow {
    pub id: String,
    pub title: String,
    pub author: PeerAuthor,
    /// Unix seconds of the post or of its newest reply.
    pub last_activity: i64,
    pub replies: usize,
    /// The user has not opened the post.
    pub unread: bool,
    /// Replies the user has not read.
    pub unread_replies: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerPost {
    pub id: String,
    pub title: String,
    pub body: String,
    pub author: PeerAuthor,
    /// Unix seconds.
    pub created_at: i64,
    /// The oldest reply is first.
    pub replies: Vec<PeerReply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerReply {
    pub author: PeerAuthor,
    pub body: String,
    /// Unix seconds.
    pub created_at: i64,
    /// The user had not read it before this answer.
    pub new: bool,
}

pub async fn handle(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    let req: PeerBoardRequest = parse_params(args)?;
    let session = agent
        .resident_handle(&acp::SessionId::new(req.session_id.clone()))
        .ok_or_else(|| {
            acp::Error::invalid_params().data(format!("session not found: {}", req.session_id))
        })?;
    let (tx, rx) = oneshot::channel();
    let _ = session.cmd_tx.send(SessionCommand::PeerBoard {
        op: req.op,
        respond_to: tx,
    });
    let response = rx
        .await
        .map_err(|_| acp::Error::internal_error().data("session failed to respond"))?
        .map_err(|e| acp::Error::internal_error().data(e))?;
    to_raw_response(&response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_and_each_answer_keep_their_wire_shape() {
        let request = PeerBoardRequest {
            session_id: "s1".into(),
            op: PeerBoardOp::Reply {
                id: "a1b2c3".into(),
                body: "done".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "sessionId": "s1",
                "op": {"kind": "reply", "id": "a1b2c3", "body": "done"},
            })
        );
        assert_eq!(
            serde_json::to_value(&PeerBoardOp::List).unwrap(),
            serde_json::json!({"kind": "list"})
        );

        let board = PeerBoardResponse::Board(PeerBoard {
            handle: "api-1111".into(),
            sessions: Vec::new(),
            posts: Vec::new(),
        });
        let wire = serde_json::to_value(&board).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "outcome": "board",
                "handle": "api-1111",
                "sessions": [],
                "posts": [],
            })
        );
        assert_eq!(
            serde_json::from_value::<PeerBoardResponse>(wire).unwrap(),
            board
        );
        let off = PeerBoardResponse::Off {
            reason: "off".into(),
        };
        assert_eq!(
            serde_json::to_value(&off).unwrap(),
            serde_json::json!({"outcome": "off", "reason": "off"})
        );
    }
}
