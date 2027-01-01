// stored_auth_session_path.rs holds the stored auth session path code.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_client_protocol as acp;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use serial_test::serial;
use xai_grok_mcp::credentials::McpCredentialStore;
use xai_grok_mcp::rmcp;
use xai_grok_mcp::servers::{McpOauthDiscovery, McpSpawnCtx, OauthInteractivity, start_mcp_server};

const TOKEN: &str = "at-123";

async fn spawn_counting_gated_server() -> (
    String,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
) {
    let requests = Arc::new(AtomicUsize::new(0));
    let token_grants = Arc::new(AtomicUsize::new(0));
    let request_log = Arc::new(Mutex::new(Vec::new()));
    let handler_requests = Arc::clone(&requests);
    let handler_token_grants = Arc::clone(&token_grants);
    let handler_request_log = Arc::clone(&request_log);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake server");
    let addr = listener.local_addr().expect("fake server addr");
    // rmcp 3.x enforces RFC 8414 issuer validation: the advertised issuer must equal the issuer the client derived from the MCP base URL.
    let issuer = format!("http://{addr}/mcp");
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let requests = Arc::clone(&handler_requests);
        let token_grants = Arc::clone(&handler_token_grants);
        let request_log = Arc::clone(&handler_request_log);
        let issuer = issuer.clone();
        async move {
            requests.fetch_add(1, Ordering::SeqCst);
            let path = req.uri().path().to_string();
            request_log
                .lock()
                .expect("request log lock")
                .push(format!("{} {path}", req.method()));
            if path.contains("oauth-authorization-server") {
                return axum::Json(json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{issuer}/authorize"),
                    "token_endpoint": format!("{issuer}/token"),
                    "response_types_supported": ["code"],
                    "code_challenge_methods_supported": ["S256"],
                }))
                .into_response();
            }
            if path.contains("oauth-protected-resource") {
                return StatusCode::NOT_FOUND.into_response();
            }
            if path.ends_with("/token") {
                token_grants.fetch_add(1, Ordering::SeqCst);
                return axum::Json(json!({
                    "access_token": TOKEN,
                    "token_type": "bearer",
                    "expires_in": 3600,
                    "refresh_token": "rt-fresh",
                }))
                .into_response();
            }
            let authorized = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == format!("Bearer {TOKEN}"));
            if !authorized {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if req.method() == axum::http::Method::GET {
                return (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>()),
                )
                    .into_response();
            }
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap_or_default();
            let msg: Value = serde_json::from_slice(&bytes).unwrap_or_default();
            match msg["method"].as_str() {
                Some("initialize") => {
                    let result = json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {
                            "protocolVersion": msg["params"]["protocolVersion"],
                            "capabilities": {},
                            "serverInfo": {"name": "fake", "version": "0.0.0"},
                        },
                    });
                    ([("mcp-session-id", "fake-session-1")], axum::Json(result)).into_response()
                }
                Some("tools/list") => axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": {"tools": []},
                }))
                .into_response(),
                // Legacy server: reject the SEP-2575 `server/discover` probe so the
                // client falls back to `initialize` without waiting out the probe timeout.
                Some("server/discover") => axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "error": {"code": -32601, "message": "Method not found"},
                }))
                .into_response(),
                _ => StatusCode::ACCEPTED.into_response(),
            }
        }
    });
    xai_spawn::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (
        format!("http://{addr}/mcp"),
        requests,
        token_grants,
        request_log,
    )
}

fn make_http_server(name: &str, url: &str) -> acp::McpServer {
    acp::McpServer::Http(acp::McpServerHttp::new(name, url))
}

fn session_ctx(event_writer: &xai_grok_session_events::EventWriter) -> McpSpawnCtx<'_> {
    xai_grok_mcp::isolate_grok_home_for_tests();
    McpSpawnCtx::for_session(
        "sess",
        event_writer,
        OauthInteractivity::NonInteractive,
        None,
    )
}

fn seed_login_without_token(server_name: &str, url: &url::Url) {
    xai_grok_mcp::isolate_grok_home_for_tests();
    McpCredentialStore::load_default()
        .unwrap_or_default()
        .insert_and_save(
            server_name,
            url,
            rmcp::transport::auth::StoredCredentials::new("c".to_string(), None, Vec::new(), None),
        )
        .expect("seed credential store");
}

fn seed_stored_token(server_name: &str, url: &url::Url) {
    xai_grok_mcp::isolate_grok_home_for_tests();
    let creds: rmcp::transport::auth::StoredCredentials = serde_json::from_str(&format!(
        r#"{{"client_id":"c","token_response":{{"access_token":"{TOKEN}","token_type":"bearer","refresh_token":"rt-1"}}}}"#
    ))
    .expect("stored credentials literal");
    McpCredentialStore::load_default()
        .unwrap_or_default()
        .insert_and_save(server_name, url, creds)
        .expect("seed credential store");
}

fn seed_expired_token(server_name: &str, url: &url::Url, refresh_token: Option<&str>) {
    xai_grok_mcp::isolate_grok_home_for_tests();
    let received_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        - 3600;
    let refresh = refresh_token
        .map(|rt| format!(r#","refresh_token":"{rt}""#))
        .unwrap_or_default();
    let creds: rmcp::transport::auth::StoredCredentials = serde_json::from_str(&format!(
        r#"{{"client_id":"c","token_response":{{"access_token":"stale","token_type":"bearer","expires_in":60{refresh}}},"token_received_at":{received_at}}}"#
    ))
    .expect("stored credentials literal");
    McpCredentialStore::load_default()
        .unwrap_or_default()
        .insert_and_save(server_name, url, creds)
        .expect("seed credential store");
}

fn stored_credential_json(server_name: &str, url: &url::Url) -> String {
    let store = McpCredentialStore::load_default().unwrap_or_default();
    match store.get(server_name, url) {
        Some(creds) => serde_json::to_string(creds)
            .unwrap_or_else(|e| format!("unserializable stored entry: {e}")),
        None => "no stored entry".to_string(),
    }
}

/// Replays the network probe's steps against freshly seeded credentials. The
/// rmcp error behind a failed spawn is visible in the test output instead of
/// only in a tracing line the harness does not capture. Runs once with a token
/// that never expires and once with the expired-but-refreshable one, because
/// "hydration refuses this token" and "hydration is broken for every token"
/// need different fixes.
async fn replay_network_probe(url: &str, server_name: &str, expired: bool) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return "unparsable url".to_string();
    };
    if expired {
        seed_expired_token(server_name, &parsed, Some("rt-2"));
    } else {
        seed_stored_token(server_name, &parsed);
    }
    let built = xai_grok_mcp::net_http_client::new_authorization_manager(url).await;
    let mut manager = match built {
        Ok(manager) => manager,
        Err(e) => return format!("manager: {e}"),
    };
    let adapter = xai_grok_mcp::credentials::McpCredentialStoreAdapter::new(
        server_name.to_string(),
        parsed.clone(),
    );
    manager.set_credential_store(adapter);
    let metadata = match manager.resolve_metadata().await {
        Ok(resolution) => resolution.metadata,
        Err(e) => return format!("resolve_metadata: {e}"),
    };
    manager.set_metadata(metadata);
    let hydrated = match manager.initialize_from_store().await {
        Ok(hydrated) => hydrated.to_string(),
        Err(e) => format!("Err({e})"),
    };
    let token = match manager.get_access_token().await {
        Ok(token) => format!("Ok({token})"),
        Err(e) => format!("Err({e})"),
    };
    format!(
        "hydrated={hydrated} get_access_token={token} stored-after={}",
        stored_credential_json(server_name, &parsed)
    )
}

fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn list_dir_brief(dir: &std::path::Path) -> String {
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            let names: Vec<String> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .take(12)
                .collect();
            names.join(", ")
        }
        Err(e) => format!("unreadable ({e})"),
    }
}

/// The deps directories this test binary could have been built into. Its own
/// path is the surest one: `<target>/debug/deps/it-<hash>`.
fn candidate_deps_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(deps) = exe.parent() {
            dirs.push(deps.to_path_buf());
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        dirs.push(std::path::PathBuf::from(target_dir).join("debug/deps"));
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut root = manifest.to_path_buf();
    while root.pop() {
        dirs.push(root.join("target/debug/deps"));
    }
    dirs
}

fn rmcp_source_dir_from_depfile(dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    for deps in dirs {
        let Ok(entries) = std::fs::read_dir(deps) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("rmcp-") || !name.ends_with(".d") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            for token in text.split_whitespace() {
                if token.contains("/rmcp-3.17.1/") && token.ends_with("/lib.rs") {
                    if let Some(dir) = std::path::Path::new(token).parent() {
                        return Some(dir.to_path_buf());
                    }
                }
            }
        }
    }
    None
}

/// What the dep files under one deps directory are called, and the first line
/// of the rmcp one. A failed lookup still says where the sources live.
fn dep_dirs_brief(dirs: &[std::path::PathBuf]) -> String {
    let mut out = String::new();
    for deps in dirs {
        out.push_str(&format!("\n{}", deps.display()));
        let Ok(entries) = std::fs::read_dir(deps) else {
            out.push_str(": unreadable");
            continue;
        };
        let mut names: Vec<String> = Vec::new();
        let mut head = String::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("rmcp") {
                continue;
            }
            if head.is_empty() && name.ends_with(".d") {
                let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
                head = text.lines().next().unwrap_or_default().to_string();
            }
            names.push(name);
        }
        out.push_str(&format!(": {names:?}"));
        if !head.is_empty() {
            out.push_str(&format!("\n  first dep line: {head}"));
        }
    }
    out
}

/// Quotes the rmcp functions this test has to reason about from the sources
/// cargo unpacked for this build. The failure carries the real behaviour
/// instead of a guess about it.
fn rmcp_source_excerpts() -> String {
    let deps_dirs = candidate_deps_dirs();
    let mut homes: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(cargo_home) = std::env::var("CARGO_HOME") {
        homes.push(std::path::PathBuf::from(cargo_home));
    }
    if let Ok(home) = std::env::var("HOME") {
        homes.push(std::path::Path::new(&home).join(".cargo"));
    }
    for fixed in ["/usr/local/cargo", "/opt/cargo", "/root/.cargo"] {
        homes.push(std::path::PathBuf::from(fixed));
    }
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = rmcp_source_dir_from_depfile(&deps_dirs) {
        roots.push(dir);
    }
    for home in &homes {
        let registry = home.join("registry/src");
        let Ok(entries) = std::fs::read_dir(&registry) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join("rmcp-3.17.1/src");
            if candidate.is_dir() {
                roots.push(candidate);
            }
        }
    }
    if roots.is_empty() {
        let mut seen = String::new();
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        seen.push_str(&format!("\nmanifest: {}", manifest.display()));
        seen.push_str(&format!("\ndeps dirs:{}", dep_dirs_brief(&deps_dirs)));
        for home in &homes {
            seen.push_str(&format!("\n{}: {}", home.display(), list_dir_brief(home)));
        }
        return format!("no rmcp 3.17.1 source found:{seen}");
    }
    let mut files = Vec::new();
    for root in roots {
        collect_rs_files(&root, &mut files);
    }
    let wanted = [
        "fn initialize_from_store",
        "fn get_access_token",
        "fn refresh_token",
        "fn clear",
        "pub struct StoredCredentials",
        "trait CredentialStore",
    ];
    let mut out = String::new();
    for needle in wanted {
        for file in &files {
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            let Some(at) = text.find(needle) else {
                continue;
            };
            out.push_str(&format!("== {} :: {needle}\n", file.display()));
            for line in text[at..].lines().take(45) {
                out.push_str(line);
                out.push('\n');
            }
            break;
        }
    }
    if out.is_empty() {
        "the rmcp sources have none of the wanted functions".to_string()
    } else {
        out
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn stored_token_lifecycle_across_spawns() {
    let (url, requests, token_grants, request_log) = spawn_counting_gated_server().await;
    seed_stored_token("seeded", &url::Url::parse(&url).unwrap());

    let event_writer = xai_grok_session_events::EventWriter::noop();

    let requests_before = requests.load(Ordering::SeqCst);
    let client = start_mcp_server(
        make_http_server("seeded", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer),
    )
    .await
    .expect("stored credentials classify to a client");
    assert!(
        client.has_auth(),
        "stored token must yield an auth-managed client"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst) - requests_before,
        0,
        "the stored-credentials spawn branch must perform zero network requests"
    );

    let requests_before = requests.load(Ordering::SeqCst);
    let network_client = start_mcp_server(
        make_http_server("seeded", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer).with_oauth_discovery(McpOauthDiscovery::Network),
    )
    .await
    .expect("stored credentials classify to a client on the network path");
    assert!(
        network_client.has_auth(),
        "network-path spawn must reuse the stored token"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst) - requests_before,
        0,
        "disk-first: the network path spends zero requests on discovery"
    );

    seed_expired_token("expired", &url::Url::parse(&url).unwrap(), Some("rt-2"));
    let grants_before = token_grants.load(Ordering::SeqCst);
    let requests_before = requests.load(Ordering::SeqCst);
    request_log.lock().expect("request log lock").clear();
    let refreshed = start_mcp_server(
        make_http_server("expired", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer).with_oauth_discovery(McpOauthDiscovery::Network),
    )
    .await;
    let refreshed_client = match refreshed {
        Ok(client) => client,
        Err(err) => {
            let valid_replay = replay_network_probe(&url, "valid-replay", false).await;
            let expired_replay = replay_network_probe(&url, "expired-replay", true).await;
            let source = rmcp_source_excerpts();
            panic!(
                "an expired-but-refreshable token must classify to a client: {err}\n  \
                 refresh grants spent: {}\n  requests made: {}\n  request log: {:?}\n  \
                 stored entry after the failed spawn: {}\n  \
                 replay with a token that never expires: {valid_replay}\n  \
                 replay with the expired refreshable token: {expired_replay}\n  \
                 rmcp sources:\n{source}",
                token_grants.load(Ordering::SeqCst) - grants_before,
                requests.load(Ordering::SeqCst) - requests_before,
                request_log.lock().expect("request log lock"),
                stored_credential_json("expired", &url::Url::parse(&url).unwrap()),
            );
        }
    };
    assert!(
        refreshed_client.has_auth(),
        "the probe must refresh, not fail closed as NeedsInteractiveLogin"
    );
    assert_eq!(
        token_grants.load(Ordering::SeqCst) - grants_before,
        1,
        "recovery went through exactly one refresh grant"
    );

    seed_expired_token("expired-norefresh", &url::Url::parse(&url).unwrap(), None);
    let grants_before = token_grants.load(Ordering::SeqCst);
    let Err(err) = start_mcp_server(
        make_http_server("expired-norefresh", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer).with_oauth_discovery(McpOauthDiscovery::Network),
    )
    .await
    else {
        panic!("a genuinely-unusable token must fail the spawn closed");
    };
    assert!(
        err.is_auth_rejection(),
        "post-hydration unusable tokens fail closed as auth-required: {err}"
    );
    assert_eq!(
        token_grants.load(Ordering::SeqCst) - grants_before,
        0,
        "no refresh grant is attempted without a refresh token"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn entry_without_token_fail_fasts_until_out_of_band_login() {
    let (url, requests, _token_grants, _request_log) = spawn_counting_gated_server().await;
    let parsed_url = url::Url::parse(&url).unwrap();
    let event_writer = xai_grok_session_events::EventWriter::noop();

    seed_login_without_token("gated", &parsed_url);

    let Err(err) = start_mcp_server(
        make_http_server("gated", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer),
    )
    .await
    else {
        panic!("an entry without a token must fail the spawn closed");
    };
    assert!(err.is_auth_rejection());
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the fail-fast is decided from disk, zero requests"
    );

    seed_stored_token("gated", &parsed_url);

    let client = start_mcp_server(
        make_http_server("gated", &url),
        None,
        None,
        None,
        &session_ctx(&event_writer),
    )
    .await
    .expect("stored token must classify to an auth-managed client");
    assert!(client.has_auth(), "rebuild must be auth-managed");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the rebuild itself is network-free"
    );
    client
        .ensure_initialized()
        .await
        .expect("handshake with the stored token, no discovery");
}
