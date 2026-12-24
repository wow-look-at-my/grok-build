//! `send_message` — text between a session, the subagents it owns, and the other sessions on this machine.

pub mod template;

use std::sync::Arc;

use xai_grok_peers::ResolveError;

use crate::register_resource;
use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::tool::{ToolKind, ToolNamespace};

use super::peers::{PEER_TEXT_MAX_BYTES, PEERS_TOOL_NAME, PeerNetwork};
use super::task::types::{
    SessionIdResource, SubagentEvent, SubagentEventSender, SubagentListActiveRequest,
    SubagentMessageChildRequest, SubagentMessageOutcome,
};

pub const SEND_MESSAGE_TOOL_NAME: &str = "send_message";

/// Recipient spellings that mean "the session that spawned me".
const PARENT_ALIASES: &[&str] = &["parent", "main", "parent_session", "main_session"];

/// True when `to` names the parent session rather than a subagent id.
pub fn addresses_parent(to: &str) -> bool {
    let normalized = to.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    PARENT_ALIASES.contains(&normalized.as_str())
}

// Parent delivery handle

type ParentDeliverFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

/// Host-injected route from a subagent to the session that spawned it. Only a child session carries this resource.
#[derive(Clone)]
pub struct ParentMessenger(Arc<ParentDeliverFn>);

impl ParentMessenger {
    pub fn new(deliver: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(deliver))
    }

    /// Deliver `text` to the parent session, or report why it could not land.
    pub fn deliver(&self, text: &str) -> Result<(), String> {
        (self.0)(text)
    }
}

impl std::fmt::Debug for ParentMessenger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParentMessenger").finish()
    }
}

register_resource!("grok_build", "ParentMessenger", ParentMessenger);

/// Wrap a subagent's message in the block the parent session reads. The
/// parent takes this as a user message. Without the attribution it reads as
/// the user's own words, from an agent the user never addressed. Every
/// attribute is quoted, so a task description carrying a `"` cannot end the
/// tag early and forge the rest of the block.
pub fn render_subagent_message(
    subagent_id: &str,
    subagent_type: &str,
    task: &str,
    text: &str,
) -> String {
    format!(
        "<message from=\"subagent\" subagent_id=\"{}\" subagent_type=\"{}\" task=\"{}\">\n{text}\n</message>",
        escape_attribute(subagent_id),
        escape_attribute(subagent_type),
        escape_attribute(task),
    )
}

pub(crate) fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// Input / output

/// Recipient spellings that mean "every running subagent of this session".
const ALL_SUBAGENTS_ALIASES: &[&str] = &["subagents", "all_subagents", "children"];

/// True when `to` names every running subagent of this session.
pub fn addresses_all_subagents(to: &str) -> bool {
    let normalized = to.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    ALL_SUBAGENTS_ALIASES.contains(&normalized.as_str())
}

/// `to` as one string or as a list of strings. A list becomes one comma-separated string.
fn one_or_many<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(
        match <OneOrMany as serde::Deserialize>::deserialize(deserializer)? {
            OneOrMany::One(one) => one,
            OneOrMany::Many(many) => many.join(", "),
        },
    )
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SendMessageInput {
    #[schemars(
        description = "Who gets the message. One recipient, or several separated by commas: each gets the same message. A recipient is a subagent id returned by `task`, \"subagents\" for every running subagent you spawned, \"parent\" for the session that spawned you, or the handle of another session from `peers`."
    )]
    #[serde(deserialize_with = "one_or_many")]
    pub to: String,

    #[schemars(
        description = "The message text. The recipient reads it as a user message. With `vars`, each `{{name}}` in it is filled in for each recipient."
    )]
    pub message: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Optional values for `{{name}}` placeholders in `message`, so one message can differ for each recipient. An object keyed by recipient (as written in `to`), each holding an object of name to value. The key \"*\" gives values to every recipient that has none of its own. Example: {\"web-2222\": {\"area\": \"the login page\"}, \"*\": {\"area\": \"your module\"}}."
    )]
    pub vars: Option<template::Vars>,
}

impl SendMessageInput {
    /// The recipients that `to` names, in order, each time.
    pub fn recipients(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.to.split(',').map(str::trim) {
            if !name.is_empty() && !names.iter().any(|seen| seen == name) {
                names.push(name.to_owned());
            }
        }
        names
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SendMessageOutput {
    pub delivered_to: String,
    pub summary: String,
}

impl xai_tool_runtime::ToolOutput for SendMessageOutput {}

// Tool

#[derive(Debug, Default)]
pub struct SendMessageTool;

impl crate::types::tool_metadata::ToolMetadata for SendMessageTool {
    fn kind(&self) -> ToolKind {
        ToolKind::SendMessage
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        "Send a message to a running subagent you spawned, to the session that spawned you, or \
         to another grok-build session on this machine. Set `to` to a subagent id from `task` to \
         steer that subagent mid-run, to \"parent\" to report progress, ask a question, or hand \
         back a finding without waiting for your run to end, or to a handle from the `peers` \
         tool (when you have that tool) to write to another session. Several recipients, \
         separated by commas, get the same message in one call, and \"subagents\" names every \
         running subagent you spawned. To vary the text for each recipient, write `{{name}}` in \
         `message` and give the values in `vars`: do not send one call for each recipient. The \
         recipient reads the text as a user message at its next step; it is not interrupted \
         mid-stream. An idle peer session wakes and runs a turn for the message."
    }

    fn requires_expr(&self) -> Expr<ToolRequirement> {
        Expr::True
    }
}

/// What became of the message for one recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Delivery {
    Parent,
    Subagent,
    SubagentQueued,
    Peer { handle: String, busy: bool },
}

impl Delivery {
    fn line(&self, name: &str) -> String {
        match self {
            Self::Parent => {
                "Delivered to the parent session. It reads the message at its next step; there \
                 is no reply on this call."
                    .to_owned()
            }
            Self::Subagent => format!(
                "Delivered to `{name}`. The subagent reads the message at its next step; there \
                 is no reply on this call."
            ),
            Self::SubagentQueued => format!(
                "`{name}` has not started yet. The message is held and delivered the moment it \
                 starts."
            ),
            Self::Peer { handle, busy: true } => format!(
                "Sent to the session `{handle}`. It works now and reads the message at its next \
                 step. A reply comes as a message from `{handle}`, not on this call."
            ),
            Self::Peer {
                handle,
                busy: false,
            } => format!(
                "Sent to the session `{handle}`. It was idle and wakes for the message. A reply \
                 comes as a message from `{handle}`, not on this call."
            ),
        }
    }
}

fn custom(code: &'static str, message: impl Into<String>) -> xai_tool_runtime::ToolError {
    xai_tool_runtime::ToolError::custom(code, message.into())
}

/// The way from this session to its subagents, when it has one.
struct SubagentRoute {
    sender: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    parent_session_id: String,
}

/// Why this session has no way to its subagents.
#[derive(Debug, Clone, Copy)]
enum NoSubagentRoute {
    NotEnabled,
    NoSessionId,
}

impl From<NoSubagentRoute> for xai_tool_runtime::ToolError {
    fn from(reason: NoSubagentRoute) -> Self {
        match reason {
            NoSubagentRoute::NotEnabled => custom(
                "send_message_no_subagents",
                "Subagents are not enabled for this session, so there is no subagent to message.",
            ),
            NoSubagentRoute::NoSessionId => custom(
                "send_message_no_session_id",
                "This session has no id registered, so a subagent cannot be addressed safely.",
            ),
        }
    }
}

/// What this session can send through, read from its resources one time for each call.
struct Routes {
    parent: Option<ParentMessenger>,
    subagents: Result<SubagentRoute, NoSubagentRoute>,
    peers: Option<PeerNetwork>,
}

impl Routes {
    async fn load(resources: &crate::types::resources::SharedResources) -> Self {
        let res = resources.lock().await;
        let sender = res.get::<SubagentEventSender>().map(|s| s.0.clone());
        let session_id = res.get::<SessionIdResource>().map(|s| s.0.clone());
        let subagents = match (sender, session_id) {
            (Some(sender), Some(parent_session_id)) => Ok(SubagentRoute {
                sender,
                parent_session_id,
            }),
            (None, _) => Err(NoSubagentRoute::NotEnabled),
            (Some(_), None) => Err(NoSubagentRoute::NoSessionId),
        };
        Self {
            parent: res.get::<ParentMessenger>().cloned(),
            subagents,
            peers: res
                .get::<PeerNetwork>()
                .filter(|network| network.is_joined())
                .cloned(),
        }
    }

    /// The ids of the subagents of this session that run now.
    async fn running_subagents(&self) -> Result<Vec<String>, xai_tool_runtime::ToolError> {
        let route = self.subagents.as_ref().map_err(|reason| *reason)?;
        let (respond_to, summaries) = tokio::sync::oneshot::channel();
        route
            .sender
            .send(SubagentEvent::ListActive(SubagentListActiveRequest {
                parent_session_id: route.parent_session_id.clone(),
                respond_to,
            }))
            .map_err(|_| coordinator_closed())?;
        let summaries = summaries.await.map_err(|_| no_ack())?;
        Ok(summaries
            .into_iter()
            .map(|summary| summary.subagent_id)
            .collect())
    }

    async fn to_parent(&self, text: &str) -> Result<Delivery, xai_tool_runtime::ToolError> {
        let messenger = self.parent.as_ref().ok_or_else(|| {
            custom(
                "send_message_no_parent",
                "This session has no parent to message — it was not spawned by another \
                 agent. Reply to the user instead.",
            )
        })?;
        messenger.deliver(text).map_err(|reason| {
            custom(
                "send_message_parent_unreachable",
                format!("Could not deliver to the parent session: {reason}"),
            )
        })?;
        Ok(Delivery::Parent)
    }

    /// `None` means no subagent has that id, under any session.
    async fn to_subagent(
        &self,
        route: &SubagentRoute,
        to: &str,
        text: &str,
    ) -> Result<Option<Delivery>, xai_tool_runtime::ToolError> {
        let (respond_to, outcome_rx) = tokio::sync::oneshot::channel();
        route
            .sender
            .send(SubagentEvent::MessageChild(SubagentMessageChildRequest {
                parent_session_id: route.parent_session_id.clone(),
                subagent_id: to.to_owned(),
                text: text.to_owned(),
                respond_to,
            }))
            .map_err(|_| coordinator_closed())?;
        match outcome_rx.await.map_err(|_| no_ack())? {
            SubagentMessageOutcome::Delivered => Ok(Some(Delivery::Subagent)),
            SubagentMessageOutcome::Queued => Ok(Some(Delivery::SubagentQueued)),
            SubagentMessageOutcome::NotOwned => Err(custom(
                "send_message_not_owned",
                format!(
                    "Subagent `{to}` belongs to another session. You can only message the \
                     subagents you spawned."
                ),
            )),
            SubagentMessageOutcome::NotFound => Ok(None),
        }
    }

    /// `None` means no live session has that name.
    fn to_peer(
        &self,
        network: &PeerNetwork,
        to: &str,
        text: &str,
    ) -> Result<Option<Delivery>, xai_tool_runtime::ToolError> {
        if text.len() > PEER_TEXT_MAX_BYTES {
            return Err(custom(
                "send_message_too_long",
                format!(
                    "The message is {} bytes. The limit for a message to another session is {PEER_TEXT_MAX_BYTES}. Send a shorter text, or put the detail in a file and name the path.",
                    text.len()
                ),
            ));
        }
        let now = chrono::Utc::now();
        let sent = network.with_member(|member| {
            let peer = match member.resolve(to, now)? {
                Ok(peer) => peer,
                Err(error) => return Ok(Err(error)),
            };
            member.send(&peer, text, now)?;
            std::io::Result::Ok(Ok(peer))
        });
        let Some(sent) = sent else {
            return Ok(None);
        };
        match sent.map_err(|error| {
            custom(
                "send_message_peer_store_failed",
                format!("The peer store could not be read or written: {error}"),
            )
        })? {
            Ok(peer) => Ok(Some(Delivery::Peer {
                handle: peer.handle,
                busy: peer.busy,
            })),
            Err(ResolveError::NotFound) => Ok(None),
            Err(ResolveError::Ambiguous(handles)) => Err(custom(
                "send_message_ambiguous_peer",
                format!(
                    "`{to}` fits more than one session: {}. Use one of these names in full.",
                    handles.join(", ")
                ),
            )),
        }
    }

    /// Deliver `text` to a recipient that is a subagent id or the name of a peer session.
    async fn to_subagent_or_peer(
        &self,
        to: &str,
        text: &str,
    ) -> Result<Delivery, xai_tool_runtime::ToolError> {
        if let Ok(route) = &self.subagents
            && let Some(delivery) = self.to_subagent(route, to, text).await?
        {
            return Ok(delivery);
        }
        if let Some(network) = &self.peers {
            if let Some(delivery) = self.to_peer(network, to, text)? {
                return Ok(delivery);
            }
            return Err(custom(
                "send_message_unknown_recipient",
                format!(
                    "`{to}` is no running subagent of yours and no session on this machine. \
                     `task` returns a subagent id, and `{PEERS_TOOL_NAME}` (action \"list\") gives \
                     the handles of the sessions that run now."
                ),
            ));
        }
        match &self.subagents {
            Ok(_) => Err(custom(
                "send_message_unknown_subagent",
                format!(
                    "No running subagent with id `{to}`. It has already finished, or the id \
                     is wrong — `task` returns the id to use."
                ),
            )),
            Err(reason) => Err((*reason).into()),
        }
    }
}

fn coordinator_closed() -> xai_tool_runtime::ToolError {
    custom(
        "send_message_coordinator_closed",
        "The subagent coordinator is gone — the session may be shutting down.",
    )
}

fn no_ack() -> xai_tool_runtime::ToolError {
    custom(
        "send_message_no_ack",
        "The subagent coordinator dropped the response channel without answering. The \
         message may not have been delivered.",
    )
}

impl xai_tool_runtime::Tool for SendMessageTool {
    type Args = SendMessageInput;
    type Output = SendMessageOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new(SEND_MESSAGE_TOOL_NAME).expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            SEND_MESSAGE_TOOL_NAME,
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

    #[tracing::instrument(name = "new_tool.send_message", skip_all)]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: SendMessageInput,
    ) -> Result<SendMessageOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;

        let text = input.message.trim().to_owned();
        if text.is_empty() {
            return Err(custom(
                "send_message_empty",
                "`message` is empty. Send the text you want the recipient to read.",
            ));
        }
        let named = input.recipients();
        if named.is_empty() {
            return Err(custom(
                "send_message_no_recipient",
                "`to` is empty. Name a subagent id from `task`, or \"parent\".",
            ));
        }

        let resources = shared_resources(&ctx)?;
        let routes = Routes::load(&resources).await;

        // A group name becomes its members, so `vars` can name each.
        let mut recipients: Vec<String> = Vec::new();
        for name in named {
            let members = if addresses_all_subagents(&name) {
                let running = routes.running_subagents().await?;
                if running.is_empty() {
                    return Err(custom(
                        "send_message_no_running_subagents",
                        "\"subagents\" names every running subagent you spawned, and none runs now.",
                    ));
                }
                running
            } else {
                vec![name]
            };
            for member in members {
                if !recipients.contains(&member) {
                    recipients.push(member);
                }
            }
        }

        // Every text is rendered before the first one goes out.
        let texts = template::render_for_each(&text, &recipients, input.vars.as_ref())
            .map_err(|error| custom("send_message_template", error.to_string()))?;

        let mut outcomes = Vec::with_capacity(recipients.len());
        for (to, text) in recipients.iter().zip(&texts) {
            let outcome = if addresses_parent(to) {
                routes.to_parent(text).await
            } else {
                routes.to_subagent_or_peer(to, text).await
            };
            outcomes.push(outcome);
        }

        if let [outcome] = outcomes.as_mut_slice() {
            let to = recipients.first().cloned().unwrap_or_default();
            let delivery = std::mem::replace(outcome, Ok(Delivery::Parent))?;
            return Ok(SendMessageOutput {
                delivered_to: match &delivery {
                    Delivery::Parent => "parent".to_owned(),
                    Delivery::Peer { handle, .. } => handle.clone(),
                    Delivery::Subagent | Delivery::SubagentQueued => to.clone(),
                },
                summary: match &delivery {
                    Delivery::Subagent => "Delivered. The subagent reads the message at its \
                                           next step; there is no reply on this call."
                        .to_owned(),
                    Delivery::SubagentQueued => "The subagent has not started yet. The message \
                                                 is held and delivered the moment it starts."
                        .to_owned(),
                    other => other.line(&to),
                },
            });
        }

        let delivered: Vec<&String> = recipients
            .iter()
            .zip(&outcomes)
            .filter(|(_, outcome)| outcome.is_ok())
            .map(|(to, _)| to)
            .collect();
        let lines: Vec<String> = recipients
            .iter()
            .zip(&outcomes)
            .map(|(to, outcome)| match outcome {
                Ok(delivery) => format!("- {}", delivery.line(to)),
                Err(error) => format!("- NOT DELIVERED to `{to}`: {}", error.detail),
            })
            .collect();
        if delivered.is_empty() {
            return Err(custom(
                "send_message_none_delivered",
                format!("No recipient got the message.\n{}", lines.join("\n")),
            ));
        }
        Ok(SendMessageOutput {
            delivered_to: delivered
                .iter()
                .map(|to| to.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            summary: format!(
                "{} of {} recipients got the message.\n{}",
                delivered.len(),
                recipients.len(),
                lines.join("\n")
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_aliases_are_recognized_in_any_case_or_spelling() {
        for spelling in ["parent", "PARENT", " Parent ", "main", "parent-session"] {
            assert!(
                addresses_parent(spelling),
                "{spelling} should address parent"
            );
        }
    }

    #[test]
    fn a_subagent_id_never_reads_as_the_parent() {
        for id in [
            "0199f0c3-1a2b-7c3d-9e4f-5a6b7c8d9e0f",
            "parental",
            "my-parent-task",
        ] {
            assert!(!addresses_parent(id), "{id} should address a subagent");
        }
    }

    #[test]
    fn a_messenger_reports_the_hosts_failure_verbatim() {
        let messenger = ParentMessenger::new(|_| Err("parent session ended".to_string()));
        assert_eq!(
            messenger.deliver("hello"),
            Err("parent session ended".to_string())
        );
    }

    #[test]
    fn a_rendered_message_names_the_subagent_that_sent_it() {
        let rendered = render_subagent_message("abc-123", "explore", "map the jail", "found it");
        assert_eq!(
            rendered,
            "<message from=\"subagent\" subagent_id=\"abc-123\" subagent_type=\"explore\" \
             task=\"map the jail\">\nfound it\n</message>"
        );
    }

    #[test]
    fn a_quote_in_a_task_cannot_close_the_tag_early() {
        let rendered = render_subagent_message(
            "abc-123",
            "explore",
            "check \"quoted\" <thing>",
            "body stays raw",
        );
        assert!(
            rendered.contains("task=\"check &quot;quoted&quot; &lt;thing&gt;\""),
            "attribute must be escaped: {rendered}"
        );
        // The body is the subagent's own words. It is data, not markup, so it is delivered as written.
        assert!(rendered.contains("\n body stays raw\n".trim_start()));
    }

    #[test]
    fn a_messenger_hands_the_text_to_the_host_unchanged() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let messenger = ParentMessenger::new(move |text| {
            sink.lock().expect("lock").push(text.to_owned());
            Ok(())
        });
        messenger.deliver("the build is red").expect("delivered");
        assert_eq!(*seen.lock().expect("lock"), vec!["the build is red"]);
    }
}

#[cfg(test)]
mod routing_tests;
