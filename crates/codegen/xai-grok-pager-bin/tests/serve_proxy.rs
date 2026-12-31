//! Runs real processes: an agent server, and a proxy in front of it.
use futures_util::{SinkExt as _, StreamExt as _};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use xai_grok_net::ws::{Message, WsRequest, connect_ws};
use xai_grok_net::{Auth, KeyScheme, header::HeaderMap};

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn grok(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xai-grok-pager"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("GROK_HOME", home.join(".grok"))
        .env_remove("GROK_AGENT_SECRET")
        .env_remove("GROK_AGENT_REMOTE_SECRET")
        .stdin(Stdio::null());
    command
}

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

fn serve(home: &Path, addr: SocketAddr, args: &[&str]) -> Running {
    let child = grok(home)
        .args(["agent", "serve", "--bind", &addr.to_string()])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn grok agent serve");
    let running = Running(child);
    let deadline = Instant::now() + Duration::from_secs(60);
    while std::net::TcpStream::connect(addr).is_err() {
        assert!(Instant::now() < deadline, "{args:?} never listened");
        std::thread::sleep(Duration::from_millis(50));
    }
    running
}

#[tokio::test]
async fn a_client_of_the_proxy_reaches_the_remote_agent() {
    xai_grok_extra_ca::ensure_default_crypto_provider();
    let home = tempfile::tempdir().unwrap();
    let agent_addr = free_addr();
    let _agent = serve(home.path(), agent_addr, &["--secret", "far"]);
    let remote = format!("ws://{agent_addr}");
    let proxy_addr = free_addr();
    let _proxy = serve(
        home.path(),
        proxy_addr,
        &[
            "--secret",
            "local",
            "--remote",
            &remote,
            "--remote-secret",
            "far",
        ],
    );

    let auth = Auth::ApiKey {
        key: "local".to_owned(),
        scheme: KeyScheme::Bearer,
    };
    let request = WsRequest::new(&format!("ws://{proxy_addr}/ws"), auth, HeaderMap::new()).unwrap();
    let (mut socket, _) = connect_ws(request).await.expect("connect to the proxy");
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "initialize",
        "params": { "protocolVersion": 1, "clientCapabilities": {} },
    });
    socket
        .send(Message::Text(initialize.to_string().into()))
        .await
        .unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let message = socket.next().await.expect("open socket").expect("message");
            let Message::Text(text) = message else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            if value["id"] == 7 {
                return value;
            }
        }
    })
    .await
    .expect("the remote agent answers initialize through the proxy");
    assert_eq!(answer["result"]["protocolVersion"], 1, "{answer}");
}

#[test]
fn an_agent_flag_next_to_remote_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let out = grok(home.path())
        .args(["agent", "--always-approve", "serve", "--remote", "ws://box"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("--always-approve cannot be used with --remote"),
        "{stderr}"
    );
}
