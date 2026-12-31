//! Who is connected, which session is bound to which tool server, and where
//! each frame goes.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};
use xai_tool_protocol::error_codes::{
    WORKSPACE_UNAVAILABLE_JSONRPC_CODE, WORKSPACE_UNAVAILABLE_MESSAGE, WorkspaceGonePhase,
    WorkspaceGoneReason, workspace_unavailable_wire,
};
use xai_tool_protocol::{
    AttachRoute, ConnectionKind, HelloAckMsg, HelloMsg, HookFrame, Method, PROTOCOL_VERSION,
    SessionId, ToolCallId, ToolId, UserId,
};

pub(crate) type ConnId = u64;

const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
/// The inbox of a harness has room for this many at once.
const MAX_MISSED: usize = 1000;

/// One secret means one user, so every connection gets the same user id.
const USER_ID: &str = "workspace";

#[derive(Default)]
pub(crate) struct Router {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    connections: HashMap<ConnId, Connection>,
    servers: HashMap<String, Server>,
    sessions: HashMap<String, Session>,
    /// Requests that wait for a tool server's response, by the id the hub gave them.
    forwarded: HashMap<String, Forwarded>,
    /// Hooks that wait for a `hook_reply`, by hook id.
    hooks: HashMap<String, Waiting>,
}

struct Connection {
    kind: ConnectionKind,
    out: UnboundedSender<String>,
}

struct Server {
    connection: ConnId,
    description: String,
    metadata: Value,
    connected: Instant,
}

#[derive(Default)]
struct Session {
    harnesses: HashSet<ConnId>,
    server_id: Option<String>,
    tools: Vec<Value>,
    /// Tool events that arrived while no harness held the session.
    missed: Vec<Value>,
    /// Set while no harness holds the session.
    abandoned: Option<Instant>,
}

#[derive(Clone)]
struct Waiting {
    connection: ConnId,
    request_id: Value,
    session: String,
}

struct Forwarded {
    reply_to: Waiting,
    server: ConnId,
    purpose: Purpose,
}

enum Purpose {
    Bind { server_id: String },
    Unbind,
    Call { tool_id: Value, call_id: Value },
}

/// The parts of a frame that routing needs.
struct Request {
    id: Option<Value>,
    session: Option<String>,
    params: Value,
}

impl Router {
    pub(crate) fn connect(
        &self,
        hello: HelloMsg,
        out: UnboundedSender<String>,
    ) -> Result<ConnId, &'static str> {
        let mut state = self.state.lock();
        state.next_id += 1;
        let id = state.next_id;
        let user_id = UserId::new(USER_ID).map_err(|_| "internal error")?;
        let connection_id = format!("hub-{}", uuid::Uuid::new_v4())
            .parse()
            .map_err(|_| "internal error")?;
        if hello.kind == ConnectionKind::ToolServer {
            let server_id = hello.server_id.ok_or("a tool server needs a server_id")?;
            // A server that reconnects replaces its old connection. Its sessions keep their binding.
            state.servers.insert(
                server_id.as_str().to_owned(),
                Server {
                    connection: id,
                    description: hello.description.unwrap_or_default(),
                    metadata: hello.metadata.unwrap_or(Value::Null),
                    connected: Instant::now(),
                },
            );
        }
        let ack = HelloAckMsg {
            connection_id,
            user_id,
            computer_hub_version: env!("CARGO_PKG_VERSION").to_owned(),
            supported_protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            capabilities: [Method::SessionDetach, Method::SessionAttachServer]
                .map(|method| method.as_wire_str().to_owned())
                .to_vec(),
        };
        let text = serde_json::to_string(&ack).map_err(|_| "internal error")?;
        let _ = out.send(text);
        state.connections.insert(
            id,
            Connection {
                kind: hello.kind,
                out,
            },
        );
        Ok(id)
    }

    pub(crate) fn disconnect(&self, id: ConnId) {
        let mut state = self.state.lock();
        let Some(connection) = state.connections.remove(&id) else {
            return;
        };
        state.hooks.retain(|_, waiting| waiting.connection != id);
        match connection.kind {
            ConnectionKind::ToolServer => state.server_left(id),
            _ => state.harness_left(id),
        }
    }

    pub(crate) fn receive(&self, from: ConnId, frame: Value) {
        let mut state = self.state.lock();
        let Some(kind) = state.connections.get(&from).map(|c| c.kind) else {
            return;
        };
        let Some(method) = frame
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            if kind == ConnectionKind::ToolServer {
                state.answer_forwarded(from, frame);
            }
            return;
        };
        let request = Request {
            id: frame.get("id").filter(|id| !id.is_null()).cloned(),
            session: frame
                .get("session_id")
                .or_else(|| frame.pointer("/params/session_id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            params: frame.get("params").cloned().unwrap_or(Value::Null),
        };
        if method == "ping" {
            state.send(
                from,
                &json!({"jsonrpc": "2.0", "method": "pong", "params": {}}),
            );
        } else if kind == ConnectionKind::ToolServer {
            state.from_server(from, &method, request);
        } else {
            state.from_harness(from, &method, request);
        }
    }

    /// Unbind each session that no harness held for `retention`.
    pub(crate) fn unbind_abandoned(&self, retention: Duration) {
        let mut state = self.state.lock();
        let expired: Vec<String> = state
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.abandoned
                    .is_some_and(|since| since.elapsed() >= retention)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for session in expired {
            let server = state.server_of(&session);
            state.sessions.remove(&session);
            if let Some(server) = server {
                state.send(server, &unbind_frame(None, &session));
            }
        }
    }
}

/// `session.bind` and `session.unbind` name the session in the params only. The SDK routes a frame with an envelope
/// session to that session's inbox, where nothing handles these methods.
fn unbind_frame(id: Option<&str>, session: &str) -> Value {
    let mut frame = json!({
        "jsonrpc": "2.0",
        "method": Method::SessionUnbind.as_wire_str(),
        "params": {"session_id": session},
    });
    if let (Some(id), Some(object)) = (id, frame.as_object_mut()) {
        object.insert("id".to_owned(), json!(id));
    }
    frame
}

fn unavailable(reason: WorkspaceGoneReason, phase: WorkspaceGonePhase) -> Value {
    json!({
        "code": WORKSPACE_UNAVAILABLE_JSONRPC_CODE,
        "message": WORKSPACE_UNAVAILABLE_MESSAGE,
        "data": serde_json::to_value(workspace_unavailable_wire(reason, phase)).unwrap_or(Value::Null),
    })
}

impl State {
    fn send(&self, to: ConnId, frame: &Value) {
        if let Some(connection) = self.connections.get(&to) {
            let _ = connection.out.send(frame.to_string());
        }
    }

    fn respond(&self, to: &Waiting, outcome: Result<Value, Value>) {
        let (key, value) = match outcome {
            Ok(result) => ("result", result),
            Err(error) => ("error", error),
        };
        self.send(
            to.connection,
            &json!({"jsonrpc": "2.0", "id": to.request_id, key: value}),
        );
    }

    fn reply(&self, to: ConnId, request: &Request, outcome: Result<Value, Value>) {
        if let Some(id) = &request.id {
            let waiting = Waiting {
                connection: to,
                request_id: id.clone(),
                session: String::new(),
            };
            self.respond(&waiting, outcome);
        }
    }

    fn reject(&self, to: ConnId, request: &Request, code: i32, message: &str) {
        self.reply(to, request, Err(json!({"code": code, "message": message})));
    }

    /// The connection of the tool server that `session` is bound to.
    fn server_of(&self, session: &str) -> Option<ConnId> {
        let server_id = self.sessions.get(session)?.server_id.as_ref()?;
        self.servers.get(server_id).map(|server| server.connection)
    }

    fn to_harnesses(&self, session: &str, method: &str, params: &Value) {
        let Some(bound) = self.sessions.get(session) else {
            return;
        };
        let frame = json!({
            "jsonrpc": "2.0",
            "session_id": session,
            "method": method,
            "params": params,
        });
        for harness in &bound.harnesses {
            self.send(*harness, &frame);
        }
    }

    fn hold(&mut self, harness: ConnId, session: &str) -> &mut Session {
        let held = self.sessions.entry(session.to_owned()).or_default();
        held.harnesses.insert(harness);
        held.abandoned = None;
        held
    }

    /// Send a tool event, or keep it for the next bind. A finished task must still wake an agent that was away.
    fn notify_or_hold(&mut self, session: &str, params: &Value) {
        let Some(bound) = self.sessions.get_mut(session) else {
            return;
        };
        if bound.harnesses.is_empty() || !bound.missed.is_empty() {
            if bound.missed.len() >= MAX_MISSED {
                warn!(
                    session,
                    "too many tool events for a session with no harness; dropped the oldest"
                );
                bound.missed.remove(0);
            }
            bound.missed.push(params.clone());
        } else {
            self.to_harnesses(session, Method::SystemNotify.as_wire_str(), params);
        }
    }

    fn send_missed(&mut self, session: &str) {
        let missed = self
            .sessions
            .get_mut(session)
            .map(|bound| std::mem::take(&mut bound.missed));
        for params in missed.unwrap_or_default() {
            self.to_harnesses(session, Method::SystemNotify.as_wire_str(), &params);
        }
    }

    fn release(&mut self, harness: ConnId, session: &str) {
        if let Some(held) = self.sessions.get_mut(session)
            && held.harnesses.remove(&harness)
            && held.harnesses.is_empty()
        {
            held.abandoned = Some(Instant::now());
        }
    }

    /// Send a request of the hub to `server`. The response goes to `reply_to`.
    fn forward(
        &mut self,
        server: ConnId,
        reply_to: Waiting,
        purpose: Purpose,
        frame: impl FnOnce(&str) -> Value,
    ) {
        let id = uuid::Uuid::new_v4().to_string();
        self.send(server, &frame(&id));
        self.forwarded.insert(
            id,
            Forwarded {
                reply_to,
                server,
                purpose,
            },
        );
    }

    fn answer_forwarded(&mut self, from: ConnId, mut frame: Value) {
        let Some(id) = frame.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return;
        };
        if self.forwarded.get(&id).is_none_or(|f| f.server != from) {
            debug!("ignored a response that no request waits for");
            return;
        }
        let Some(forwarded) = self.forwarded.remove(&id) else {
            return;
        };
        let session = forwarded.reply_to.session.clone();
        let outcome = match frame.get_mut("error").map(Value::take) {
            Some(error) => Err(error),
            None => Ok(frame
                .get_mut("result")
                .map(Value::take)
                .unwrap_or(Value::Null)),
        };
        match (&forwarded.purpose, &outcome) {
            (Purpose::Bind { server_id }, Ok(result)) => {
                if let Some(bound) = self.sessions.get_mut(&session) {
                    bound.server_id = Some(server_id.clone());
                    bound.tools = result
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                }
            }
            (Purpose::Unbind, _) => {
                if let Some(bound) = self.sessions.get_mut(&session) {
                    bound.server_id = None;
                    bound.tools.clear();
                }
            }
            _ => {}
        }
        let bound = matches!(forwarded.purpose, Purpose::Bind { .. }) && outcome.is_ok();
        self.respond(&forwarded.reply_to, outcome);
        if bound {
            self.send_missed(&session);
        }
    }

    fn from_harness(&mut self, from: ConnId, method: &str, request: Request) {
        if method == Method::ServersList.as_wire_str() {
            let servers = self.server_list();
            return self.reply(from, &request, Ok(json!({"servers": servers})));
        }
        let Some(session) = request.session.clone() else {
            return self.reject(from, &request, INVALID_PARAMS, "the frame names no session");
        };
        let waiting = request.id.clone().map(|request_id| Waiting {
            connection: from,
            request_id,
            session: session.clone(),
        });
        match method {
            "session_open" => {
                self.hold(from, &session);
                self.reply(from, &request, Ok(json!({})));
            }
            "session_detach" => {
                self.release(from, &session);
                self.reply(from, &request, Ok(json!({})));
            }
            "session_bind_server" => self.bind(from, &session, &request, waiting),
            "session_attach_server" => {
                let outcome = match self.server_of(&session) {
                    Some(_) => {
                        let held = self.hold(from, &session);
                        Ok(json!({"tools": held.tools, "route": AttachRoute::Local}))
                    }
                    None => Err(unavailable(
                        WorkspaceGoneReason::NotBound,
                        WorkspaceGonePhase::Attach,
                    )),
                };
                self.reply(from, &request, outcome);
            }
            "session_unbind_server" | "session_close" => {
                match (self.server_of(&session), waiting) {
                    (Some(server), Some(waiting)) => {
                        self.forward(server, waiting, Purpose::Unbind, |id| {
                            unbind_frame(Some(id), &session)
                        });
                    }
                    _ => self.reply(from, &request, Ok(json!({}))),
                }
            }
            "tools.list" => {
                let bound = self.server_of(&session).is_some();
                let tools = self.sessions.get(&session).map(|s| s.tools.clone());
                self.reply(
                    from,
                    &request,
                    Ok(json!({"tools": tools.unwrap_or_default(), "workspace_bound": bound})),
                );
            }
            "tool.call" => match (self.server_of(&session), waiting) {
                (Some(server), Some(waiting)) => {
                    let field = |name| request.params.get(name).cloned().unwrap_or(Value::Null);
                    let purpose = Purpose::Call {
                        tool_id: field("tool_id"),
                        call_id: field("tool_call_id"),
                    };
                    self.forward(server, waiting, purpose, |id| {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "session_id": session,
                            "method": Method::ToolCallRequest.as_wire_str(),
                            "params": request.params,
                        })
                    });
                }
                _ => {
                    let reason = match self.sessions.get(&session).map(|s| &s.server_id) {
                        Some(Some(_)) => WorkspaceGoneReason::Disconnect,
                        _ => WorkspaceGoneReason::NotBound,
                    };
                    let error = unavailable(reason, WorkspaceGonePhase::RouteMissing);
                    self.reply(from, &request, Err(error));
                }
            },
            "subscribe_notifications" => self.reply(
                from,
                &request,
                Ok(json!({"outcome": "subscribed", "subscription_id": "default"})),
            ),
            "unsubscribe_notifications" => self.reply(
                from,
                &request,
                Ok(json!({"outcome": "unsubscribed", "subscription_id": "default"})),
            ),
            "hook" => match self.server_of(&session) {
                Some(server) => self.pass_hook(vec![server], &session, &request, waiting),
                None => self.reply(
                    from,
                    &request,
                    Err(unavailable(
                        WorkspaceGoneReason::NotBound,
                        WorkspaceGonePhase::RouteMissing,
                    )),
                ),
            },
            "hook_reply" => self.answer_hook(&request.params),
            "tool.notify" => {
                if let Some(server) = self.server_of(&session) {
                    self.send(
                        server,
                        &json!({
                            "jsonrpc": "2.0",
                            "session_id": session,
                            "method": Method::ToolNotification.as_wire_str(),
                            "params": request.params,
                        }),
                    );
                }
            }
            _ => self.unknown(from, &request, method),
        }
    }

    fn from_server(&mut self, from: ConnId, method: &str, request: Request) {
        let session = request.session.clone().unwrap_or_default();
        match method {
            "tool_call_progress" => {
                self.to_harnesses(&session, method, &request.params);
            }
            "tool.notify" => self.to_harnesses(
                &session,
                Method::ToolNotification.as_wire_str(),
                &request.params,
            ),
            "system.notify" => {
                self.notify_or_hold(&session, &request.params);
                self.reply(from, &request, Ok(json!({})));
            }
            "serve" => {
                let outcome = self.replace_tools(&session, &request.params);
                self.reply(from, &request, Ok(outcome));
            }
            "tool_server.status" => {
                let status = json!({
                    "tool_id": "__tool_server_status",
                    "notification": {
                        "shape": "custom",
                        "value": {"kind": "status_changed", "payload": request.params},
                    },
                });
                self.to_harnesses(&session, Method::ToolNotification.as_wire_str(), &status);
                self.reply(from, &request, Ok(json!({})));
            }
            "hook" => {
                let harnesses = self
                    .sessions
                    .get(&session)
                    .map(|s| s.harnesses.iter().copied().collect())
                    .unwrap_or_default();
                let waiting = request.id.clone().map(|request_id| Waiting {
                    connection: from,
                    request_id,
                    session: session.clone(),
                });
                self.pass_hook(harnesses, &session, &request, waiting);
            }
            "hook_reply" => self.answer_hook(&request.params),
            _ => self.unknown(from, &request, method),
        }
    }

    fn unknown(&self, from: ConnId, request: &Request, method: &str) {
        debug!(method, "the hub does not serve this method");
        self.reject(
            from,
            request,
            METHOD_NOT_FOUND,
            &format!("unknown method `{method}`"),
        );
    }

    fn bind(&mut self, from: ConnId, session: &str, request: &Request, waiting: Option<Waiting>) {
        let Some(waiting) = waiting else {
            return;
        };
        let Some(server_id) = request.params.get("server_id").and_then(Value::as_str) else {
            return self.reject(from, request, INVALID_PARAMS, "the bind names no server_id");
        };
        let Some(server) = self.servers.get(server_id).map(|s| s.connection) else {
            let error = unavailable(WorkspaceGoneReason::Disconnect, WorkspaceGonePhase::Attach);
            return self.respond(&waiting, Err(error));
        };
        self.hold(from, session);
        let mut params = request.params.clone();
        if let Some(params) = params.as_object_mut() {
            params.insert("session_id".to_owned(), json!(session));
        }
        let purpose = Purpose::Bind {
            server_id: server_id.to_owned(),
        };
        self.forward(server, waiting, purpose, |id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": Method::SessionBind.as_wire_str(),
                "params": params,
            })
        });
    }

    /// Replace the tools of `session` and tell its harnesses what changed.
    fn replace_tools(&mut self, session: &str, params: &Value) -> Value {
        // `serve` wraps each description with its schema. `tools.list` answers with the description alone.
        let tools: Vec<Value> = params
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tool| tool.get("description").cloned())
            .collect();
        let names = |tools: &[Value]| -> HashSet<String> {
            tools
                .iter()
                .filter_map(|tool| tool.get("name")?.as_str().map(str::to_owned))
                .collect()
        };
        let accepted = tools.len();
        let after = names(&tools);
        let Some(bound) = self.sessions.get_mut(session) else {
            return json!({"accepted": accepted});
        };
        let before = names(&bound.tools);
        bound.tools = tools;
        let added: Vec<&String> = after.difference(&before).collect();
        let removed: Vec<&String> = before.difference(&after).collect();
        if !added.is_empty() || !removed.is_empty() {
            self.to_harnesses(
                session,
                Method::ToolsChanged.as_wire_str(),
                &json!({"session_id": session, "added": added, "removed": removed}),
            );
        }
        json!({"accepted": accepted, "added": added, "removed": removed})
    }

    /// Pass a hook to the other side. A hook with a request id keeps its sender waiting for `hook_reply`.
    fn pass_hook(
        &mut self,
        to: Vec<ConnId>,
        session: &str,
        request: &Request,
        waiting: Option<Waiting>,
    ) {
        let mut frame = json!({
            "jsonrpc": "2.0",
            "session_id": session,
            "method": Method::Hook.as_wire_str(),
            "params": request.params,
        });
        let hook_id = request.params.get("hook_id").and_then(Value::as_str);
        let to_harness = to
            .first()
            .and_then(|id| self.connections.get(id))
            .is_some_and(|c| c.kind != ConnectionKind::ToolServer);
        match (hook_id, waiting) {
            (Some(hook_id), Some(waiting)) => {
                if to_harness && let Some(object) = frame.as_object_mut() {
                    // The harness answers only a hook that arrives as a request.
                    object.insert("id".to_owned(), json!(hook_id));
                }
                self.hooks.insert(hook_id.to_owned(), waiting);
            }
            (None, Some(waiting)) => self.respond(&waiting, Ok(json!({}))),
            _ => {}
        }
        for id in to {
            self.send(id, &frame);
        }
    }

    fn answer_hook(&mut self, params: &Value) {
        let waiting = params
            .get("hook_id")
            .and_then(Value::as_str)
            .and_then(|hook_id| self.hooks.remove(hook_id));
        if let Some(waiting) = waiting {
            let result = params.get("result").cloned().unwrap_or(Value::Null);
            self.respond(&waiting, Ok(result));
        }
    }

    fn server_list(&self) -> Vec<Value> {
        self.servers
            .iter()
            .map(|(server_id, server)| {
                json!({
                    "server_id": server_id,
                    "description": server.description,
                    "metadata": server.metadata,
                    "status": "ready",
                    "last_seen_ms": 0,
                    "connected_since": format!("{}s ago", server.connected.elapsed().as_secs()),
                })
            })
            .collect()
    }

    /// Fail every call that `server` still owed, so no harness waits for a dead server.
    fn server_left(&mut self, server: ConnId) {
        self.servers.retain(|_, s| s.connection != server);
        let (owed, rest) = std::mem::take(&mut self.forwarded)
            .into_iter()
            .partition(|(_, forwarded)| forwarded.server == server);
        self.forwarded = rest;
        let owed: HashMap<String, Forwarded> = owed;
        for forwarded in owed.into_values() {
            let error = unavailable(
                WorkspaceGoneReason::Disconnect,
                WorkspaceGonePhase::InFlightCancelled,
            );
            self.respond(&forwarded.reply_to, Err(error));
        }
    }

    /// Cancel the calls of a harness that left. Its sessions stay bound, so it can reconnect to them.
    fn harness_left(&mut self, harness: ConnId) {
        let (orphans, rest): (HashMap<_, _>, HashMap<_, _>) = std::mem::take(&mut self.forwarded)
            .into_iter()
            .partition(|(_, forwarded)| forwarded.reply_to.connection == harness);
        self.forwarded = rest;
        for orphan in orphans.into_values() {
            if let Purpose::Call { tool_id, call_id } = &orphan.purpose
                && let Some(frame) = cancel_frame(&orphan.reply_to.session, tool_id, call_id)
            {
                self.send(orphan.server, &frame);
            }
        }
        let held: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.harnesses.contains(&harness))
            .map(|(id, _)| id.clone())
            .collect();
        for session in held {
            self.release(harness, &session);
        }
    }
}

fn cancel_frame(session: &str, tool_id: &Value, call_id: &Value) -> Option<Value> {
    let hook = HookFrame::cancel(
        SessionId::new(session).ok()?,
        ToolId::new(tool_id.as_str()?).ok()?,
        ToolCallId::new(call_id.as_str()?).ok()?,
    );
    Some(json!({
        "jsonrpc": "2.0",
        "session_id": session,
        "method": Method::Hook.as_wire_str(),
        "params": serde_json::to_value(hook).ok()?,
    }))
}
