//! `grok workspace serve`: a hub and a workspace in one process, for an agent on another machine.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use xai_computer_hub_server::HubSecrets;

use crate::handle::{LocalWorkspaceConnectOptions, WorkspaceHandle};

/// How long a session keeps its background commands while no agent is connected.
const SESSION_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Fixed, so an agent finds the workspace again after a restart of the server.
const SERVER_ID: &str = "workspace";

pub struct ServeOptions {
    pub bind: SocketAddr,
    pub cwd: PathBuf,
    /// `None` makes a new secret.
    pub secret: Option<String>,
}

/// A running workspace server.
pub struct Serving {
    pub addr: SocketAddr,
    pub cwd: PathBuf,
    pub secret: String,
    handle: WorkspaceHandle,
    hub: tokio::task::JoinHandle<std::io::Result<()>>,
}

pub async fn serve(options: ServeOptions) -> anyhow::Result<Serving> {
    let cwd = dunce::canonicalize(&options.cwd)
        .with_context(|| format!("cannot open {}", options.cwd.display()))?;
    anyhow::ensure!(cwd.is_dir(), "{} is not a directory", cwd.display());
    let secret = match options.secret {
        Some(secret) => {
            anyhow::ensure!(!secret.trim().is_empty(), "the secret is empty");
            secret
        }
        None => new_secret(),
    };
    // A client secret that differs from the server's own keeps a client from posing as the workspace.
    let tool_server = new_secret();
    super::hub_credential(&secret)?;

    let listener = tokio::net::TcpListener::bind(options.bind)
        .await
        .with_context(|| format!("cannot listen on {}", options.bind))?;
    let addr = listener.local_addr()?;
    let hub = xai_spawn::spawn(xai_computer_hub_server::serve(
        listener,
        HubSecrets {
            harness: secret.clone(),
            tool_server: tool_server.clone(),
        },
        SESSION_RETENTION,
    ));

    let mut project_env =
        crate::permission::claude_settings::load_claude_env_with_project(&cwd, true);
    project_env.extend(
        crate::envrc::spawn_envrc_load(cwd.clone(), true)
            .join()
            .await,
    );
    let handle = crate::handle::connect_local_workspace(
        cwd.clone(),
        own_url(addr)?,
        Arc::new(super::hub_credential(&tool_server)?),
        LocalWorkspaceConnectOptions {
            metadata: Some(serde_json::json!({
                "source": "grok-workspace-serve",
                "cwd": cwd.display().to_string(),
                "host_kind": xai_tool_protocol::HOST_KIND_DAEMON,
                "platform": std::env::consts::OS,
            })),
            server_id: Some(SERVER_ID.to_owned()),
            allow_insecure_ws: true,
            status_config: crate::status_config::StatusConfig::from_env(),
            // The user serves this folder, which is the consent that folder trust asks for.
            project_lsp_trusted: true,
            project_env,
            ..Default::default()
        },
    )
    .await
    .inspect_err(|_| hub.abort())?;
    Ok(Serving {
        addr,
        cwd,
        secret,
        handle,
        hub,
    })
}

impl Serving {
    /// Resolves when the hub stops, which is an error: nothing asks it to.
    pub async fn failed(&mut self) -> anyhow::Error {
        match (&mut self.hub).await {
            Ok(Ok(())) => anyhow::anyhow!("the workspace server stopped"),
            Ok(Err(e)) => anyhow::Error::new(e).context("the workspace server stopped"),
            Err(e) => anyhow::Error::new(e).context("the workspace server stopped"),
        }
    }

    /// Let running calls finish for a moment, then stop.
    pub async fn stop(self) {
        let tracker = self.handle.activity_tracker().clone();
        tracker.set_draining();
        if tokio::time::timeout(DRAIN_TIMEOUT, tracker.wait_until_drained())
            .await
            .is_err()
        {
            tracing::warn!(
                active = tracker.total_active(),
                "stopped while calls were running"
            );
        }
        self.handle.shutdown_hub().await;
        self.hub.abort();
    }
}

fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The address that the workspace in this process dials. An unspecified address is not one to dial.
fn own_url(addr: SocketAddr) -> anyhow::Result<url::Url> {
    let ip = match addr.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    let addr = SocketAddr::new(ip, addr.port());
    Ok(format!("ws://{addr}{}", xai_computer_hub_server::HUB_PATH).parse()?)
}
