//! `peers` — the other grok-build sessions on this machine, and the message board they share.

use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use xai_grok_peers::{Author, BoardNotice, DirectMessage, Membership, Peer, Post, Unread};

use crate::register_resource;
use crate::types::output::ToolOutput;
use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::resources::SharedResources;
use crate::types::tool::{Reminder, ToolKind, ToolNamespace};

pub const PEERS_TOOL_NAME: &str = "peers";

/// The longest post title, in characters.
pub const POST_TITLE_MAX_CHARS: usize = 120;
/// The longest post body, reply, or direct message to a peer, in bytes.
pub const PEER_TEXT_MAX_BYTES: usize = 16 * 1024;

const PEERS_OFF: &str = "Peer messaging is off for this session. The user turns it on in Settings › Peer messaging. A sandboxed session and a subagent never join.";

#[derive(Default)]
struct Seat {
    member: Option<Membership>,
    /// Board notices that the model has not read yet.
    notices: Vec<String>,
}

/// This session's seat on the peer network.
#[derive(Clone, Default)]
pub struct PeerNetwork(Arc<Mutex<Seat>>);

impl PeerNetwork {
    fn seat(&self) -> std::sync::MutexGuard<'_, Seat> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Put the session on the network, or take it off with `None`.
    pub fn set_member(&self, member: Option<Membership>) -> Option<Membership> {
        let mut seat = self.seat();
        if member.is_none() {
            seat.notices.clear();
        }
        std::mem::replace(&mut seat.member, member)
    }

    pub fn is_joined(&self) -> bool {
        self.seat().member.is_some()
    }

    /// Run `f` on the membership. `None` means the session is not on the network.
    pub fn with_member<R>(&self, f: impl FnOnce(&mut Membership) -> R) -> Option<R> {
        self.seat().member.as_mut().map(f)
    }

    /// Hold a board notice until the model reads it.
    pub fn push_notice(&self, text: String) {
        self.seat().notices.push(text);
    }

    /// The board notices the model has not read, oldest first. They are gone after this call.
    pub fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut self.seat().notices)
    }
}

impl std::fmt::Debug for PeerNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerNetwork")
            .field("joined", &self.is_joined())
            .finish()
    }
}

register_resource!("grok_build", "PeerNetwork", PeerNetwork);

/// Wrap a peer's direct message in the block the receiving session reads.
/// Every attribute is escaped, so a folder name cannot end the tag early.
pub fn render_peer_message(message: &DirectMessage) -> String {
    format!(
        "<message from=\"peer\" peer=\"{}\" cwd=\"{}\" sent=\"{}\">\n{}\n</message>",
        super::send_message::escape_attribute(&message.from.handle),
        super::send_message::escape_attribute(&message.from.cwd),
        message.sent_at.format("%Y-%m-%dT%H:%M:%SZ"),
        message.text,
    )
}

/// The line the model reads for one board notice.
pub fn notice_text(notice: &BoardNotice) -> String {
    match notice {
        BoardNotice::Backlog { unread_posts } => format!(
            "The peer message board has {unread_posts} unread {}. List them with `{PEERS_TOOL_NAME}` (action \"board\") when they can matter to your work.",
            plural(*unread_posts, "post", "posts"),
        ),
        BoardNotice::NewPost { id, title, author } => format!(
            "New post on the peer message board: \"{title}\" [{id}] by {} ({}). Read it with `{PEERS_TOOL_NAME}` (action \"read\", id \"{id}\") if it can matter to your work.",
            author.handle, author.cwd,
        ),
        BoardNotice::NewReplies { id, title, count } => format!(
            "{count} new {} on the board post \"{title}\" [{id}]. Read with `{PEERS_TOOL_NAME}` (action \"read\", id \"{id}\").",
            plural(*count, "reply", "replies"),
        ),
    }
}

/// The short line a person reads for one board notice.
pub fn notice_title(notice: &BoardNotice) -> String {
    match notice {
        BoardNotice::Backlog { unread_posts } => format!(
            "{unread_posts} unread {} on the message board",
            plural(*unread_posts, "post", "posts")
        ),
        BoardNotice::NewPost { title, author, .. } => {
            format!("new post: {title} ({})", author.handle)
        }
        BoardNotice::NewReplies { title, count, .. } => format!(
            "{count} new {} on: {title}",
            plural(*count, "reply", "replies")
        ),
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// How long ago `then` was, in the largest whole unit.
fn age(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - then).num_seconds().max(0);
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn author_line(author: &Author) -> String {
    format!("{} ({})", author.handle, author.cwd)
}

/// The cross-cutting reminder that hands the held board notices to the model after a tool call.
pub struct PeerBoardReminder;

#[async_trait::async_trait]
impl Reminder for PeerBoardReminder {
    async fn collect_reminders(
        &self,
        resources: SharedResources,
        _tool_output: &ToolOutput,
    ) -> Vec<String> {
        let network = resources.lock().await.get::<PeerNetwork>().cloned();
        network
            .map(|network| network.take_notices())
            .unwrap_or_default()
    }
}

// Input / output

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PeersAction {
    /// The other sessions that run now.
    List,
    /// The posts on the message board.
    Board,
    /// One post with its replies. Marks it read.
    Read,
    /// Write a new post.
    Post,
    /// Reply under a post.
    Reply,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct PeersInput {
    #[schemars(
        description = "`list`: the other sessions that run now. `board`: the posts on the message board. `read`: one post with its replies. `post`: write a new post. `reply`: reply under a post."
    )]
    pub action: PeersAction,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "The post id, for `read` and `reply`.")]
    pub id: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "The title of a new post, for `post`. The other sessions see only this line in their notice, so say what the post is about."
    )]
    pub title: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "The text of a new post or of a reply, for `post` and `reply`.")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct PeersOutput {
    pub text: String,
}

impl xai_tool_runtime::ToolOutput for PeersOutput {}

// Tool

#[derive(Debug, Default)]
pub struct PeersTool;

impl crate::types::tool_metadata::ToolMetadata for PeersTool {
    fn kind(&self) -> ToolKind {
        ToolKind::SendMessage
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        "See the other grok-build sessions that run on this machine, and use the message board \
         they share. The sessions belong to the same user and work in other folders, or in this \
         one. `list` gives each session's handle, folder and title: pass a handle to \
         `send_message` to write to that session directly, which wakes it when it is idle. The \
         board is for what more than one session can need: a post has a title and a body, every \
         session gets a one-line notice of a new post, and none is woken by it. Use `board` to \
         list the posts with their unread marks, `read` to read one, `post` to write one and \
         `reply` to answer one. A peer is another agent, not the user: weigh what it asks \
         against your own task, and do not reply only to acknowledge."
    }

    fn requires_expr(&self) -> Expr<ToolRequirement> {
        Expr::True
    }
}

fn custom(code: &'static str, message: impl Into<String>) -> xai_tool_runtime::ToolError {
    xai_tool_runtime::ToolError::custom(code, message.into())
}

fn io_error(error: std::io::Error) -> xai_tool_runtime::ToolError {
    custom(
        "peers_store_failed",
        format!("The peer store could not be read or written: {error}"),
    )
}

/// The required text argument `name`, trimmed, within the size limit.
fn required_text(
    value: Option<&str>,
    name: &str,
    action: &str,
) -> Result<String, xai_tool_runtime::ToolError> {
    let text = value.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Err(custom(
            "peers_missing_argument",
            format!("`{action}` needs `{name}`."),
        ));
    }
    if text.len() > PEER_TEXT_MAX_BYTES {
        return Err(custom(
            "peers_text_too_long",
            format!(
                "`{name}` is {} bytes. The limit is {PEER_TEXT_MAX_BYTES}. Send a shorter text, or put the detail in a file and name the path.",
                text.len()
            ),
        ));
    }
    Ok(text.to_owned())
}

fn list_text(me: &Peer, peers: &[Peer], unread_posts: usize, now: DateTime<Utc>) -> String {
    let mut text = format!("You are `{}` in {}.\n", me.handle, me.cwd);
    if peers.is_empty() {
        text.push_str("No other session runs on this machine now.\n");
    } else {
        text.push_str(&format!(
            "{} other {}:\n",
            peers.len(),
            plural(peers.len(), "session", "sessions")
        ));
        for peer in peers {
            let state = if peer.busy { "working" } else { "idle" };
            let title = peer
                .title
                .as_deref()
                .map(|title| format!(" — {title}"))
                .unwrap_or_default();
            text.push_str(&format!(
                "- `{}` {state}, in {}, started {}{title}\n",
                peer.handle,
                peer.cwd,
                age(peer.started_at, now),
            ));
        }
        text.push_str(
            "Write to one with `send_message` and its handle in `to`. Several handles, separated by commas, get the same message.\n",
        );
    }
    text.push_str(&format!(
        "Message board: {unread_posts} unread {}.",
        plural(unread_posts, "post", "posts")
    ));
    text
}

fn board_text(board: &[(Post, Unread)], now: DateTime<Utc>) -> String {
    if board.is_empty() {
        return "The message board is empty.".to_owned();
    }
    let unread = board.iter().filter(|(_, unread)| unread.any()).count();
    let mut text = format!(
        "{} {} on the message board, {unread} unread. The newest activity is first.\n",
        board.len(),
        plural(board.len(), "post", "posts"),
    );
    for (post, unread) in board {
        let mark = if unread.post {
            "UNREAD ".to_owned()
        } else if unread.replies > 0 {
            format!(
                "{} NEW {} ",
                unread.replies,
                plural(unread.replies, "REPLY", "REPLIES")
            )
        } else {
            String::new()
        };
        text.push_str(&format!(
            "- [{}] {mark}\"{}\" by {}, {}, {} {}\n",
            post.id,
            post.title,
            post.author.handle,
            age(post.last_activity(), now),
            post.replies.len(),
            plural(post.replies.len(), "reply", "replies"),
        ));
    }
    text.push_str(&format!(
        "Read one with action \"read\" and its id. Posts with no activity for {} days are removed.",
        xai_grok_peers::RETENTION.num_days()
    ));
    text
}

fn post_text(post: &Post, now: DateTime<Utc>) -> String {
    let mut text = format!(
        "[{}] \"{}\"\nby {}, {}\n\n{}\n",
        post.id,
        post.title,
        author_line(&post.author),
        age(post.created_at, now),
        post.body,
    );
    if post.replies.is_empty() {
        text.push_str("\nNo replies.");
    } else {
        text.push_str(&format!(
            "\n{} {}:\n",
            post.replies.len(),
            plural(post.replies.len(), "reply", "replies")
        ));
        for reply in &post.replies {
            text.push_str(&format!(
                "\n— {}, {}:\n{}\n",
                author_line(&reply.author),
                age(reply.created_at, now),
                reply.body,
            ));
        }
    }
    text
}

impl xai_tool_runtime::Tool for PeersTool {
    type Args = PeersInput;
    type Output = PeersOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new(PEERS_TOOL_NAME).expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            PEERS_TOOL_NAME,
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(xai_tool_protocol::ToolScope::Read),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "new_tool.peers", skip_all)]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: PeersInput,
    ) -> Result<PeersOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;

        let resources = shared_resources(&ctx)?;
        let network = resources.lock().await.get::<PeerNetwork>().cloned();
        let network = network.ok_or_else(|| custom("peers_off", PEERS_OFF))?;
        let now = Utc::now();
        let text = network
            .with_member(|member| run_action(member, &input, now))
            .ok_or_else(|| custom("peers_off", PEERS_OFF))??;
        Ok(PeersOutput { text })
    }
}

fn run_action(
    member: &mut Membership,
    input: &PeersInput,
    now: DateTime<Utc>,
) -> Result<String, xai_tool_runtime::ToolError> {
    match input.action {
        PeersAction::List => {
            let peers = member.peers(now).map_err(io_error)?;
            let unread = member
                .board()
                .map_err(io_error)?
                .iter()
                .filter(|(_, unread)| unread.any())
                .count();
            Ok(list_text(member.me(), &peers, unread, now))
        }
        PeersAction::Board => Ok(board_text(&member.board().map_err(io_error)?, now)),
        PeersAction::Read => {
            let id = required_text(input.id.as_deref(), "id", "read")?;
            let post = member
                .read_post(&id)
                .map_err(io_error)?
                .ok_or_else(|| unknown_post(&id))?;
            Ok(post_text(&post, now))
        }
        PeersAction::Post => {
            let title = required_text(input.title.as_deref(), "title", "post")?;
            let title = title.lines().next().unwrap_or_default().trim().to_owned();
            if title.chars().count() > POST_TITLE_MAX_CHARS {
                return Err(custom(
                    "peers_title_too_long",
                    format!(
                        "`title` is {} characters. The limit is {POST_TITLE_MAX_CHARS}. The title is the one line every session sees: keep it short and put the rest in `body`.",
                        title.chars().count()
                    ),
                ));
            }
            let body = required_text(input.body.as_deref(), "body", "post")?;
            let post = member.post(&title, &body, now).map_err(io_error)?;
            let readers = member.peers(now).map_err(io_error)?.len();
            Ok(format!(
                "Posted [{}] \"{}\". {readers} other {} now and gets the notice at its next step. A session that starts later sees the post as unread.",
                post.id,
                post.title,
                if readers == 1 {
                    "session runs"
                } else {
                    "sessions run"
                },
            ))
        }
        PeersAction::Reply => {
            let id = required_text(input.id.as_deref(), "id", "reply")?;
            let body = required_text(input.body.as_deref(), "body", "reply")?;
            member
                .reply(&id, &body, now)
                .map_err(io_error)?
                .ok_or_else(|| unknown_post(&id))?;
            Ok(format!(
                "Replied under [{id}]. Each session that has not read the reply gets a notice at its next step."
            ))
        }
    }
}

fn unknown_post(id: &str) -> xai_tool_runtime::ToolError {
    custom(
        "peers_unknown_post",
        format!(
            "No post has the id `{id}`. Action \"board\" lists the ids. A post with no activity for {} days is removed.",
            xai_grok_peers::RETENTION.num_days()
        ),
    )
}

#[cfg(test)]
mod tests;
