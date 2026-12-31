//! Proxy mode of `grok agent serve`: `--remote <url>`.

use std::fmt::Display;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context as _;
use axum::{
    Router,
    body::Bytes,
    extract::{
        ConnectInfo, Query, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::{Sink, SinkExt, Stream, StreamExt};
use tokio::net::TcpListener;
use tokio::time::{Duration, Instant, MissedTickBehavior};
use tracing::{debug, error, info, warn};
use xai_grok_net::ws::{self, Message as RemoteMessage, WsConnectError, WsError, WsStream};
use xai_grok_net::{Auth, KeyScheme};

use super::proxy;
use super::server::{ServerConfig, WsQueryParams, validate_auth};

/// The path that `grok agent serve` listens on.
const SERVE_PATH: &str = "/ws";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the peer gets to answer a close frame.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// The agent that a proxy forwards to.
#[derive(Clone)]
pub struct RemoteAgent {
    url: url::Url,
    secret: Option<String>,
}

/// The URL can hold a `server-key`, so only the redacted form is printed.
impl std::fmt::Debug for RemoteAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAgent")
            .field("url", &self.display_url())
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl RemoteAgent {
    /// `secret` goes to the remote as a bearer token. A URL without a path gets the path of `grok agent serve`.
    pub fn new(url: &str, secret: Option<String>) -> anyhow::Result<Self> {
        let mut url = url::Url::parse(url.trim())
            .context("--remote is not a URL (expected ws://host:port/ws or wss://host/ws)")?;
        anyhow::ensure!(
            matches!(url.scheme(), "ws" | "wss"),
            "--remote needs a ws:// or wss:// URL, not {}://",
            url.scheme()
        );
        anyhow::ensure!(
            url.host_str().is_some_and(|host| !host.is_empty()),
            "--remote has no host"
        );
        anyhow::ensure!(
            url.username().is_empty() && url.password().is_none(),
            "--remote cannot carry a user name or password; use --remote-secret"
        );
        if let Some(secret) = &secret {
            anyhow::ensure!(!secret.trim().is_empty(), "the remote secret is empty");
            anyhow::ensure!(
                axum::http::HeaderValue::from_str(secret).is_ok(),
                "the remote secret has a character that an HTTP header cannot carry"
            );
        }
        url.set_fragment(None);
        if matches!(url.path(), "" | "/") {
            url.set_path(SERVE_PATH);
        }
        Ok(Self { url, secret })
    }

    /// The bearer token that the remote gets.
    pub fn secret(&self) -> Option<&str> {
        self.secret.as_deref()
    }

    /// Whether the URL itself carries the remote's `server-key`.
    pub fn url_has_key(url: &str) -> bool {
        url::Url::parse(url.trim())
            .is_ok_and(|url| url.query_pairs().any(|(name, _)| name == "server-key"))
    }

    /// The URL without its query, which can hold a secret.
    pub fn display_url(&self) -> String {
        let mut url = self.url.clone();
        url.set_query(None);
        url.to_string()
    }

    /// Whether the URL plainly names the listener itself. Each connection
    /// would then open another without end.
    fn is_listener(&self, listener: SocketAddr) -> bool {
        if self.url.port_or_known_default() != Some(listener.port()) {
            return false;
        }
        let ip = match self.url.host() {
            Some(url::Host::Ipv4(ip)) => std::net::IpAddr::V4(ip),
            Some(url::Host::Ipv6(ip)) => std::net::IpAddr::V6(ip),
            Some(url::Host::Domain("localhost")) => {
                return listener.ip().is_loopback() || listener.ip().is_unspecified();
            }
            _ => return false,
        };
        ip == listener.ip()
            || (listener.ip().is_unspecified() && (ip.is_loopback() || ip.is_unspecified()))
    }

    fn is_loopback(&self) -> bool {
        match self.url.host() {
            Some(url::Host::Domain(host)) => host == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
    }

    async fn connect(&self) -> Result<WsStream, ConnectError> {
        match tokio::time::timeout(CONNECT_TIMEOUT, self.handshake()).await {
            Ok(result) => result,
            Err(_) => Err(ConnectError::TimedOut),
        }
    }

    async fn handshake(&self) -> Result<WsStream, ConnectError> {
        let auth = match &self.secret {
            Some(secret) => Auth::ApiKey {
                key: secret.clone(),
                scheme: KeyScheme::Bearer,
            },
            None => Auth::None,
        };
        let request = ws::WsRequest::new(
            self.url.as_str(),
            auth,
            xai_grok_net::header::HeaderMap::new(),
        )
        .map_err(|e| ConnectError::Failed(e.to_string()))?;
        // The tunnel helper always adds TLS, so a ws:// remote is dialed directly.
        let egress_proxy = (self.url.scheme() == "wss" && !self.is_loopback())
            .then(|| self.url.host_str().and_then(proxy::resolve_proxy_for_host))
            .flatten();
        let connected = match egress_proxy {
            Some(egress_proxy) => {
                let (host, port) = request
                    .host_port()
                    .ok_or_else(|| ConnectError::Failed("the URL has no host".to_owned()))?;
                let tunnel = proxy::connect_via_proxy(&egress_proxy, &host, port)
                    .await
                    .map_err(|e| ConnectError::Failed(format!("{e:#}")))?;
                ws::connect_ws_over(request, tunnel).await
            }
            None => ws::connect_ws(request).await,
        };
        connected
            .map(|(socket, _response)| socket)
            .map_err(ConnectError::from)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ConnectError {
    SecretRejected,
    TimedOut,
    Failed(String),
}

impl From<WsConnectError> for ConnectError {
    fn from(error: WsConnectError) -> Self {
        match &error {
            WsConnectError::Handshake(WsError::Http(response))
                if matches!(response.status().as_u16(), 401 | 403) =>
            {
                Self::SecretRejected
            }
            _ => Self::Failed(error.to_string()),
        }
    }
}

impl Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SecretRejected => f.write_str(
                "the remote agent rejected the proxy's secret; set --remote-secret to the remote's --secret",
            ),
            Self::TimedOut => f.write_str("the remote agent did not answer in time"),
            Self::Failed(reason) => write!(f, "cannot reach the remote agent: {reason}"),
        }
    }
}

impl ConnectError {
    fn status(&self) -> StatusCode {
        match self {
            Self::TimedOut => StatusCode::GATEWAY_TIMEOUT,
            Self::SecretRejected | Self::Failed(_) => StatusCode::BAD_GATEWAY,
        }
    }
}

struct ProxyState {
    secret: String,
    remote: RemoteAgent,
    timing: Timing,
}

/// Run `grok agent serve` as a proxy to `remote`.
pub async fn run_proxy_server(config: ServerConfig, remote: RemoteAgent) -> anyhow::Result<()> {
    let listener = TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("cannot listen on {}", config.bind_addr))?;
    serve(listener, config.secret, remote, Timing::default()).await
}

async fn serve(
    listener: TcpListener,
    secret: String,
    remote: RemoteAgent,
    timing: Timing,
) -> anyhow::Result<()> {
    let local_addr = listener.local_addr()?;
    anyhow::ensure!(
        !remote.is_listener(local_addr),
        "--remote names this proxy's own address ({local_addr}); use another --bind address"
    );
    info!(remote = %remote.display_url(), "Agent proxy listening on ws://{local_addr}{SERVE_PATH}");
    let app = Router::new()
        .route(SERVE_PATH, get(proxy_handler))
        .with_state(Arc::new(ProxyState {
            secret,
            remote,
            timing,
        }));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

async fn proxy_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ProxyState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<WsQueryParams>,
) -> Response {
    if !validate_auth(&headers, &query, &state.secret) {
        warn!("Unauthorized connection attempt from {peer}");
        return (
            StatusCode::UNAUTHORIZED,
            "Invalid or missing authorization token",
        )
            .into_response();
    }
    match state.remote.connect().await {
        Ok(remote) => {
            info!(%peer, "Client connected to the remote agent");
            let timing = state.timing;
            ws.on_upgrade(move |client| async move {
                bridge(client, remote, timing).await;
                info!(%peer, "Proxied connection ended");
            })
        }
        Err(e) => {
            error!(%peer, remote = %state.remote.display_url(), "{e}");
            (e.status(), e.to_string()).into_response()
        }
    }
}

#[derive(Clone, Copy)]
struct Timing {
    /// How often each peer gets a ping.
    keepalive: Duration,
    /// How long the remote can stay silent. It answers every ping, so silence means a dead connection.
    remote_liveness: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(15),
            remote_liveness: Duration::from_secs(60),
        }
    }
}

/// A WebSocket message without the type of the library that read it.
enum Frame {
    Text(String),
    Binary(Bytes),
    Ping,
    Pong,
    Close(Option<(u16, String)>),
}

fn from_client(message: Message) -> Frame {
    match message {
        Message::Text(text) => Frame::Text(text.as_str().to_owned()),
        Message::Binary(bytes) => Frame::Binary(bytes),
        Message::Ping(_) => Frame::Ping,
        Message::Pong(_) => Frame::Pong,
        Message::Close(frame) => {
            Frame::Close(frame.map(|f| (f.code, f.reason.as_str().to_owned())))
        }
    }
}

fn to_client(frame: Frame) -> Message {
    match frame {
        Frame::Text(text) => Message::Text(text.into()),
        Frame::Binary(bytes) => Message::Binary(bytes),
        Frame::Ping => Message::Ping(Bytes::new()),
        Frame::Pong => Message::Pong(Bytes::new()),
        Frame::Close(frame) => Message::Close(frame.map(|(code, reason)| CloseFrame {
            code,
            reason: reason.into(),
        })),
    }
}

fn from_remote(message: RemoteMessage) -> Frame {
    match message {
        RemoteMessage::Text(text) => Frame::Text(text.as_str().to_owned()),
        RemoteMessage::Binary(bytes) => Frame::Binary(bytes),
        RemoteMessage::Ping(_) => Frame::Ping,
        // A read never returns a raw frame.
        RemoteMessage::Pong(_) | RemoteMessage::Frame(_) => Frame::Pong,
        RemoteMessage::Close(frame) => {
            Frame::Close(frame.map(|f| (f.code.into(), f.reason.as_str().to_owned())))
        }
    }
}

fn to_remote(frame: Frame) -> RemoteMessage {
    match frame {
        Frame::Text(text) => RemoteMessage::Text(text.into()),
        Frame::Binary(bytes) => RemoteMessage::Binary(bytes),
        Frame::Ping => RemoteMessage::Ping(Bytes::new()),
        Frame::Pong => RemoteMessage::Pong(Bytes::new()),
        Frame::Close(frame) => {
            RemoteMessage::Close(frame.map(|(code, reason)| ws::protocol::CloseFrame {
                code: code.into(),
                reason: reason.into(),
            }))
        }
    }
}

/// Forward messages both ways until one side ends, then close the other side.
async fn bridge(client: WebSocket, remote: WsStream, timing: Timing) {
    let (client_sink, client_stream) = client.split();
    let (remote_sink, remote_stream) = remote.split();
    let to_remote_agent = pump(
        client_stream.map(|read| read.map(from_client)),
        remote_sink,
        to_remote,
        timing.keepalive,
        None,
        (close_code::AWAY, "client disconnected"),
    );
    let to_local_client = pump(
        remote_stream.map(|read| read.map(from_remote)),
        client_sink,
        to_client,
        timing.keepalive,
        Some(timing.remote_liveness),
        (close_code::AGAIN, "remote agent connection lost"),
    );
    tokio::pin!(to_remote_agent, to_local_client);
    // The second pump reads the answer to the close frame that the first one forwarded.
    tokio::select! {
        () = &mut to_remote_agent => {
            let _ = tokio::time::timeout(CLOSE_GRACE, to_local_client).await;
        }
        () = &mut to_local_client => {
            let _ = tokio::time::timeout(CLOSE_GRACE, to_remote_agent).await;
        }
    }
}

/// Copy text and binary messages from `from` to `to`. Pings stay on their own leg.
///
/// A close frame from `from` goes to `to` as it is. A connection that ends without one becomes a `lost` close.
async fn pump<S, E, K, M>(
    mut from: S,
    mut to: K,
    encode: fn(Frame) -> M,
    keepalive: Duration,
    liveness: Option<Duration>,
    lost: (u16, &'static str),
) where
    S: Stream<Item = Result<Frame, E>> + Unpin,
    E: Display,
    K: Sink<M> + Unpin,
{
    let mut ping = tokio::time::interval(keepalive);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_read = Instant::now();
    let close = loop {
        let silent_too_long = async {
            match liveness {
                Some(limit) => tokio::time::sleep_until(last_read + limit).await,
                None => std::future::pending().await,
            }
        };
        // The order matters: a busy stream must not starve the ping, and a frame that is ready proves the peer is alive.
        let forward = tokio::select! {
            biased;
            _ = ping.tick() => Frame::Ping,
            read = from.next() => {
                last_read = Instant::now();
                match read {
                    Some(Ok(Frame::Ping | Frame::Pong)) => continue,
                    Some(Ok(Frame::Close(frame))) => break frame,
                    Some(Ok(frame)) => frame,
                    Some(Err(e)) => {
                        debug!("{}: {e}", lost.1);
                        break Some((lost.0, lost.1.to_owned()));
                    }
                    None => break Some((lost.0, lost.1.to_owned())),
                }
            }
            () = silent_too_long => {
                warn!("{}: no traffic within the liveness window", lost.1);
                break Some((lost.0, lost.1.to_owned()));
            }
        };
        if to.send(encode(forward)).await.is_err() {
            return;
        }
    };
    let _ = to.send(encode(Frame::Close(close))).await;
    // One more read flushes the library's answer to a close frame.
    let _ = tokio::time::timeout(CLOSE_GRACE, from.next()).await;
}

#[cfg(test)]
#[path = "serve_proxy_tests.rs"]
mod tests;
