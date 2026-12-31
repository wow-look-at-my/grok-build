//! Drives the real proxy over loopback sockets against a scripted remote.

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::*;

const LOCAL: &str = "local-secret";
const FAR: &str = "far-secret";
const LIMIT: Duration = Duration::from_secs(10);

/// What the scripted remote saw and what it does.
#[derive(Clone)]
struct Remote {
    connections: Arc<AtomicUsize>,
    closes: mpsc::UnboundedSender<Option<(u16, String)>>,
    silent: bool,
}

async fn remote_handler(
    ws: WebSocketUpgrade,
    State(remote): State<Remote>,
    headers: HeaderMap,
    Query(query): Query<WsQueryParams>,
) -> Response {
    if !validate_auth(&headers, &query, FAR) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    remote.connections.fetch_add(1, Ordering::SeqCst);
    ws.on_upgrade(move |mut socket| async move {
        if remote.silent {
            // An unread socket answers no ping.
            std::future::pending::<()>().await;
        }
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                Message::Text(text) if text.as_str() == "hang up" => {
                    let _ = socket
                        .send(Message::Close(Some(CloseFrame {
                            code: 4001,
                            reason: "remote said so".into(),
                        })))
                        .await;
                }
                Message::Text(text) if text.as_str() == "vanish" => return,
                Message::Text(text) => {
                    let _ = socket
                        .send(Message::Text(format!("echo {text}").into()))
                        .await;
                }
                Message::Binary(bytes) => {
                    let _ = socket.send(Message::Binary(bytes)).await;
                }
                Message::Close(frame) => {
                    let _ = remote
                        .closes
                        .send(frame.map(|f| (f.code, f.reason.as_str().to_owned())));
                }
                Message::Ping(_) | Message::Pong(_) => {}
            }
        }
    })
}

struct Fixture {
    proxy: SocketAddr,
    connections: Arc<AtomicUsize>,
    closes: mpsc::UnboundedReceiver<Option<(u16, String)>>,
}

async fn start_proxy(remote: RemoteAgent, timing: Timing) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, LOCAL.to_owned(), remote, timing));
    addr
}

async fn start(silent: bool, timing: Timing, secret: Option<&str>, query: &str) -> Fixture {
    let connections = Arc::new(AtomicUsize::new(0));
    let (closes_tx, closes) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/ws", get(remote_handler))
        .with_state(Remote {
            connections: connections.clone(),
            closes: closes_tx,
            silent,
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let remote = RemoteAgent::new(
        &format!("ws://{remote_addr}{query}"),
        secret.map(str::to_owned),
    )
    .unwrap();
    Fixture {
        proxy: start_proxy(remote, timing).await,
        connections,
        closes,
    }
}

async fn dial(proxy: SocketAddr, secret: &str) -> Result<WsStream, WsError> {
    let mut request = format!("ws://{proxy}/ws").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {secret}").parse().unwrap());
    let (socket, _) = tokio::time::timeout(LIMIT, tokio_tungstenite::connect_async(request))
        .await
        .expect("the proxy answered the upgrade")?;
    Ok(socket)
}

/// The next message that is not a ping or a pong.
async fn next(socket: &mut WsStream) -> RemoteMessage {
    loop {
        let message = tokio::time::timeout(LIMIT, socket.next())
            .await
            .expect("a message in time")
            .expect("an open socket")
            .expect("a readable message");
        if !matches!(message, RemoteMessage::Ping(_) | RemoteMessage::Pong(_)) {
            return message;
        }
    }
}

fn close_of(message: RemoteMessage) -> (u16, String) {
    let RemoteMessage::Close(Some(frame)) = message else {
        panic!("expected a close frame, got {message:?}");
    };
    (frame.code.into(), frame.reason.as_str().to_owned())
}

fn refusal(result: Result<WsStream, WsError>) -> (u16, String) {
    let Err(WsError::Http(response)) = result else {
        panic!("expected an HTTP refusal");
    };
    let body = response.body().clone().unwrap_or_default();
    (
        response.status().as_u16(),
        String::from_utf8_lossy(&body).into_owned(),
    )
}

#[tokio::test]
async fn forwards_messages_both_ways_in_order() {
    let fixture = start(false, Timing::default(), Some(FAR), "").await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    for n in 0..50 {
        client
            .send(RemoteMessage::Text(format!("m{n}").into()))
            .await
            .unwrap();
    }
    client
        .send(RemoteMessage::Binary(Bytes::from_static(&[0, 159])))
        .await
        .unwrap();
    for n in 0..50 {
        assert_eq!(
            next(&mut client).await,
            RemoteMessage::Text(format!("echo m{n}").into())
        );
    }
    assert_eq!(
        next(&mut client).await,
        RemoteMessage::Binary(Bytes::from_static(&[0, 159]))
    );
}

#[tokio::test]
async fn each_client_gets_its_own_remote_connection() {
    let fixture = start(false, Timing::default(), Some(FAR), "").await;
    let mut first = dial(fixture.proxy, LOCAL).await.unwrap();
    let mut second = dial(fixture.proxy, LOCAL).await.unwrap();
    first.send(RemoteMessage::Text("a".into())).await.unwrap();
    second.send(RemoteMessage::Text("b".into())).await.unwrap();
    assert_eq!(next(&mut first).await, RemoteMessage::Text("echo a".into()));
    assert_eq!(
        next(&mut second).await,
        RemoteMessage::Text("echo b".into())
    );
    assert_eq!(fixture.connections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_wrong_local_secret_never_reaches_the_remote() {
    let fixture = start(false, Timing::default(), Some(FAR), "").await;
    let (status, _) = refusal(dial(fixture.proxy, FAR).await);
    assert_eq!(status, 401);
    assert_eq!(fixture.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_rejected_remote_secret_is_a_bad_gateway_that_names_the_flag() {
    let fixture = start(false, Timing::default(), Some("wrong"), "").await;
    let (status, body) = refusal(dial(fixture.proxy, LOCAL).await);
    assert_eq!(status, 502);
    assert!(body.contains("--remote-secret"), "{body}");
}

#[tokio::test]
async fn an_unreachable_remote_is_a_bad_gateway() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = unused.local_addr().unwrap();
    drop(unused);
    let remote = RemoteAgent::new(&format!("ws://{addr}"), None).unwrap();
    let proxy = start_proxy(remote, Timing::default()).await;
    let (status, body) = refusal(dial(proxy, LOCAL).await);
    assert_eq!(status, 502);
    assert!(body.contains("cannot reach the remote agent"), "{body}");
}

#[tokio::test]
async fn the_key_in_the_url_authenticates_to_the_remote() {
    let query = format!("/ws?server-key={FAR}");
    let fixture = start(false, Timing::default(), None, &query).await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    client.send(RemoteMessage::Text("hi".into())).await.unwrap();
    assert_eq!(
        next(&mut client).await,
        RemoteMessage::Text("echo hi".into())
    );
}

#[tokio::test]
async fn the_close_code_of_the_remote_reaches_the_client() {
    let fixture = start(false, Timing::default(), Some(FAR), "").await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    client
        .send(RemoteMessage::Text("hang up".into()))
        .await
        .unwrap();
    assert_eq!(
        close_of(next(&mut client).await),
        (4001, "remote said so".to_owned())
    );
}

#[tokio::test]
async fn a_remote_that_vanishes_closes_the_client_with_try_again() {
    let fixture = start(false, Timing::default(), Some(FAR), "").await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    client
        .send(RemoteMessage::Text("vanish".into()))
        .await
        .unwrap();
    assert_eq!(close_of(next(&mut client).await).0, close_code::AGAIN);
    let mut again = dial(fixture.proxy, LOCAL)
        .await
        .expect("a client reconnects");
    again
        .send(RemoteMessage::Text("back".into()))
        .await
        .unwrap();
    assert_eq!(
        next(&mut again).await,
        RemoteMessage::Text("echo back".into())
    );
}

#[tokio::test]
async fn a_client_that_leaves_closes_its_remote_connection() {
    let mut fixture = start(false, Timing::default(), Some(FAR), "").await;
    let mut polite = dial(fixture.proxy, LOCAL).await.unwrap();
    polite
        .close(Some(ws::protocol::CloseFrame {
            code: 4002.into(),
            reason: "bye".into(),
        }))
        .await
        .unwrap();
    let seen = tokio::time::timeout(LIMIT, fixture.closes.recv()).await;
    assert_eq!(seen.unwrap().unwrap(), Some((4002, "bye".to_owned())));

    drop(dial(fixture.proxy, LOCAL).await.unwrap());
    let seen = tokio::time::timeout(LIMIT, fixture.closes.recv()).await;
    assert_eq!(seen.unwrap().unwrap().unwrap().0, close_code::AWAY);
}

#[tokio::test]
async fn a_silent_remote_is_treated_as_dead() {
    let timing = Timing {
        keepalive: Duration::from_millis(50),
        remote_liveness: Duration::from_millis(400),
    };
    let fixture = start(true, timing, Some(FAR), "").await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    assert_eq!(close_of(next(&mut client).await).0, close_code::AGAIN);
}

#[tokio::test]
async fn keepalive_holds_an_idle_connection_open() {
    let timing = Timing {
        keepalive: Duration::from_millis(50),
        remote_liveness: Duration::from_millis(1000),
    };
    let fixture = start(false, timing, Some(FAR), "").await;
    let mut client = dial(fixture.proxy, LOCAL).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    client.send(RemoteMessage::Text("up".into())).await.unwrap();
    assert_eq!(
        next(&mut client).await,
        RemoteMessage::Text("echo up".into())
    );
}

#[tokio::test]
async fn a_proxy_to_itself_does_not_start() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let remote = RemoteAgent::new(&format!("ws://localhost:{port}"), None).unwrap();
    let error = serve(listener, LOCAL.to_owned(), remote, Timing::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("own address"), "{error}");
}

#[test]
fn remote_urls_are_checked_and_completed() {
    for (url, shown) in [
        ("ws://box:2419", "ws://box:2419/ws"),
        ("wss://box/", "wss://box/ws"),
        ("wss://box/team/agent", "wss://box/team/agent"),
        ("ws://box/ws?server-key=hidden", "ws://box/ws"),
    ] {
        let remote = RemoteAgent::new(url, None).unwrap();
        assert_eq!(remote.display_url(), shown);
        assert!(!format!("{remote:?}").contains("hidden"));
    }
    for (url, secret) in [
        ("box:2419", None),
        ("http://box", None),
        ("ws://user:pw@box", None),
        ("ws://box", Some("")),
        ("ws://box", Some("line\nbreak")),
    ] {
        let secret = secret.map(str::to_owned);
        assert!(RemoteAgent::new(url, secret).is_err(), "{url}");
    }
}

#[test]
fn a_wildcard_listener_recognizes_its_loopback_address() {
    let remote = |url| RemoteAgent::new(url, None).unwrap();
    let wildcard: SocketAddr = "0.0.0.0:2419".parse().unwrap();
    assert!(remote("ws://127.0.0.1:2419").is_listener(wildcard));
    assert!(remote("ws://localhost:2419").is_listener(wildcard));
    assert!(!remote("ws://127.0.0.1:2420").is_listener(wildcard));
    assert!(!remote("ws://box:2419").is_listener(wildcard));
}
