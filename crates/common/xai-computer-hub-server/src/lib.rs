//! A self-hosted hub for workspace proxy mode.

#![forbid(unsafe_code)]

mod router;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router as HttpRouter;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::{SinkExt, StreamExt};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use xai_tool_protocol::{ConnectionKind, HelloMsg, PROTOCOL_VERSION};

use router::{ConnId, Router};

/// The path that the hub listens on. The SDK's own clients use the same one.
pub const HUB_PATH: &str = "/v1/tools";

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(15);
/// A live peer answers each ping, so a longer silence means a dead connection.
const LIVENESS: Duration = Duration::from_secs(60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// The bearer secrets that the hub accepts.
#[derive(Clone)]
pub struct HubSecrets {
    pub harness: String,
    pub tool_server: String,
}

impl std::fmt::Debug for HubSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HubSecrets(<redacted>)")
    }
}

impl HubSecrets {
    fn kind_of(&self, headers: &HeaderMap) -> Option<ConnectionKind> {
        let sent = headers
            .get(header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        let matches = |secret: &str| {
            !secret.is_empty() && bool::from(secret.as_bytes().ct_eq(sent.as_bytes()))
        };
        if matches(&self.harness) {
            Some(ConnectionKind::Harness)
        } else if matches(&self.tool_server) {
            Some(ConnectionKind::ToolServer)
        } else {
            None
        }
    }
}

struct Hub {
    secrets: HubSecrets,
    router: Router,
    stop: CancellationToken,
}

/// Serve the hub on `listener` until the task is dropped.
///
/// A session with no harness for `session_retention` is unbound, which ends the processes it runs.
pub async fn serve(
    listener: TcpListener,
    secrets: HubSecrets,
    session_retention: Duration,
) -> std::io::Result<()> {
    let hub = Arc::new(Hub {
        secrets,
        router: Router::default(),
        stop: CancellationToken::new(),
    });
    // Each connection runs in a task of its own, which a dropped server would leave behind.
    let _stop_connections = hub.stop.clone().drop_guard();
    let app = HttpRouter::new()
        .route(HUB_PATH, get(upgrade))
        .with_state(Arc::clone(&hub))
        .into_make_service_with_connect_info::<SocketAddr>();
    let sweep = async {
        let mut tick = tokio::time::interval(SWEEP_INTERVAL.min(session_retention));
        loop {
            tick.tick().await;
            hub.router.unbind_abandoned(session_retention);
        }
    };
    tokio::select! {
        served = axum::serve(listener, app) => served,
        () = sweep => Ok(()),
    }
}

async fn upgrade(
    ws: WebSocketUpgrade,
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Some(kind) = hub.secrets.kind_of(&headers) else {
        warn!(%peer, "refused a connection with a wrong or missing secret");
        return (
            StatusCode::UNAUTHORIZED,
            "wrong or missing workspace secret",
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| async move {
        let stop = hub.stop.clone();
        stop.run_until_cancelled(run_connection(socket, hub, kind, peer))
            .await;
    })
}

async fn close(mut socket: WebSocket, code: u16, reason: &'static str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

async fn read_hello(socket: &mut WebSocket) -> Option<HelloMsg> {
    loop {
        match socket.recv().await?.ok()? {
            Message::Text(text) => return serde_json::from_str(text.as_str()).ok(),
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Binary(_) | Message::Close(_) => return None,
        }
    }
}

async fn run_connection(
    mut socket: WebSocket,
    hub: Arc<Hub>,
    allowed: ConnectionKind,
    peer: SocketAddr,
) {
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, read_hello(&mut socket)).await {
        Ok(Some(hello)) => hello,
        _ => return close(socket, close_code::PROTOCOL, "expected a hello frame").await,
    };
    if hello.protocol_version != PROTOCOL_VERSION {
        return close(socket, close_code::PROTOCOL, "unsupported protocol version").await;
    }
    if hello.kind != allowed {
        return close(socket, close_code::POLICY, "this secret has another role").await;
    }
    let (out, mut outbound) = mpsc::unbounded_channel::<String>();
    let id: ConnId = match hub.router.connect(hello, out) {
        Ok(id) => id,
        Err(reason) => return close(socket, close_code::POLICY, reason).await,
    };
    info!(%peer, ?allowed, "hub connection open");

    let (mut sink, mut stream) = socket.split();
    let write = async {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                biased;
                _ = ping.tick() => Message::Ping(Vec::new().into()),
                text = outbound.recv() => match text {
                    Some(text) => Message::Text(text.into()),
                    None => break,
                },
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
    };
    let read = async {
        let mut deadline = Instant::now() + LIVENESS;
        while let Ok(Some(Ok(message))) = tokio::time::timeout_at(deadline, stream.next()).await {
            deadline = Instant::now() + LIVENESS;
            match message {
                Message::Text(text) => match serde_json::from_str(text.as_str()) {
                    Ok(frame) => hub.router.receive(id, frame),
                    Err(e) => debug!(%peer, "ignored a frame that is not JSON: {e}"),
                },
                Message::Close(_) => break,
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => {}
            }
        }
    };
    tokio::select! {
        () = write => {}
        () = read => {}
    }
    hub.router.disconnect(id);
    info!(%peer, ?allowed, "hub connection closed");
}

#[cfg(test)]
mod tests;
