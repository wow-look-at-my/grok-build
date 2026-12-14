//! One server process for the sessions that start the same stdio server the same way.

use std::cell::Cell;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Weak};

use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::{ClientState, McpClient, McpClientEvent, McpError, SharedEventTx};
use xai_grok_config::McpServerShare;

/// `0` gives every session its own server processes again.
const SHARE_ENV: &str = "GROK_MCP_SHARE";

/// Variables that name the terminal or the shell a session started from. They say nothing a server acts on, so sessions that differ only here share a process.
const TERMINAL_IDENTITY_VARS: &[&str] = &[
    "_",
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "COLORTERM",
    "COLUMNS",
    "GHOSTTY_BIN_DIR",
    "GHOSTTY_RESOURCES_DIR",
    "GPG_TTY",
    "GROK_SESSION_ID",
    "ITERM_PROFILE",
    "ITERM_SESSION_ID",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_WINDOW_ID",
    "LINES",
    "LaunchInstanceID",
    "OLDPWD",
    "P9K_SSH",
    "P9K_TTY",
    "PWD",
    "SECURITYSESSIONID",
    "SHLVL",
    "SSH_TTY",
    "STARSHIP_SESSION_KEY",
    "STY",
    "TERM",
    "TERMINFO",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "TMUX",
    "TMUX_PANE",
    "TTY",
    "VTE_VERSION",
    "WEZTERM_EXECUTABLE",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WINDOW",
    "WINDOWID",
    "WT_PROFILE_ID",
    "WT_SESSION",
    "ZELLIJ",
    "ZELLIJ_PANE_ID",
    "ZELLIJ_SESSION_NAME",
];

thread_local! {
    static ON_POOL_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether the caller runs on the pool's runtime.
pub(super) fn on_pool_thread() -> bool {
    ON_POOL_THREAD.with(Cell::get)
}

type EventSlot = parking_lot::Mutex<Option<UnboundedSender<McpClientEvent>>>;
type EventSinks = Arc<parking_lot::Mutex<Vec<Weak<EventSlot>>>>;

/// The connection that the clients of one pooled server share.
pub(super) struct PooledCore {
    pub(super) client_id: u64,
    pub(super) state: Arc<tokio::sync::Mutex<ClientState>>,
    pub(super) init_done: Arc<tokio::sync::Notify>,
    pub(super) request_tracker: Arc<crate::elicitation::RequestTracker>,
    /// The runtime that owns the server process and the protocol loop.
    pub(super) home: tokio::runtime::Handle,
    /// The handshake and the protocol loop report here. Each client's own sender gets a copy.
    pub(super) fanout: SharedEventTx,
    sinks: EventSinks,
    /// Whether the handshake offers the server `elicitation`. A request reaches the session whose call raised it.
    pub(super) advertise_elicitation: bool,
}

impl PooledCore {
    /// Call it on the pool's runtime: the event forwarder starts there.
    pub(super) fn new(
        client_id: u64,
        state: Arc<tokio::sync::Mutex<ClientState>>,
        init_done: Arc<tokio::sync::Notify>,
        request_tracker: Arc<crate::elicitation::RequestTracker>,
        advertise_elicitation: bool,
    ) -> Arc<Self> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let sinks = EventSinks::default();
        xai_spawn::spawn(forward_events(rx, Arc::clone(&sinks)));
        Arc::new(Self {
            client_id,
            state,
            init_done,
            request_tracker,
            home: tokio::runtime::Handle::current(),
            fanout: Arc::new(parking_lot::Mutex::new(Some(tx))),
            sinks,
            advertise_elicitation,
        })
    }

    /// Sends every later event of the connection to `slot` too, while its client lives.
    pub(super) fn add_sink(&self, slot: &SharedEventTx) {
        let mut sinks = self.sinks.lock();
        sinks.retain(|sink| sink.strong_count() > 0);
        sinks.push(Arc::downgrade(slot));
    }

    /// Whether a new session can still use this connection. A failed handshake and a closed transport both need a new process.
    async fn is_usable(&self) -> bool {
        match &*self.state.lock().await {
            ClientState::Pending(_) | ClientState::Initializing => true,
            ClientState::Ready { service, .. } => !service.is_transport_closed(),
            ClientState::Empty => false,
        }
    }
}

/// Ends when the connection is dropped, because that drops every sender.
async fn forward_events(mut events: UnboundedReceiver<McpClientEvent>, sinks: EventSinks) {
    while let Some(event) = events.recv().await {
        let targets: Vec<UnboundedSender<McpClientEvent>> = {
            let mut sinks = sinks.lock();
            sinks.retain(|sink| sink.strong_count() > 0);
            sinks
                .iter()
                .filter_map(Weak::upgrade)
                .filter_map(|slot| slot.lock().clone())
                .collect()
        };
        for target in targets {
            let _ = target.send(event.clone());
        }
    }
}

type Entry = Arc<tokio::sync::Mutex<Weak<PooledCore>>>;

struct Pool {
    home: tokio::runtime::Handle,
    entries: parking_lot::Mutex<HashMap<String, Entry>>,
}

static POOL: LazyLock<Option<Pool>> = LazyLock::new(|| {
    let home = start_runtime()?;
    Some(Pool {
        home,
        entries: parking_lot::Mutex::new(HashMap::new()),
    })
});

/// The pool's runtime lives on its own thread for the life of the process. A session's runtime ends with the session, and it would take the server with it.
fn start_runtime() -> Option<tokio::runtime::Handle> {
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("mcp-pool".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "the shared MCP server runtime did not start");
                    return;
                }
            };
            ON_POOL_THREAD.with(|flag| flag.set(true));
            if handle_tx.send(runtime.handle().clone()).is_ok() {
                runtime.block_on(std::future::pending::<()>());
            }
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "the shared MCP server thread did not start");
        return None;
    }
    handle_rx.recv().ok()
}

/// Whether servers are shared in this process. When they are not, every session starts its own.
pub(super) fn enabled() -> bool {
    !std::env::var(SHARE_ENV).is_ok_and(|value| value.trim() == "0") && POOL.is_some()
}

/// The connection for `key`: the live one, or a new one that `spawn` starts on the pool's runtime.
///
/// Sessions that ask for one key at the same time wait for the first one's spawn and then share it.
pub(super) async fn acquire<F, Fut>(
    key: String,
    advertise_elicitation: bool,
    spawn: F,
) -> Result<Arc<PooledCore>, McpError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<McpClient, McpError>> + Send + 'static,
{
    let Some(pool) = POOL.as_ref() else {
        return Err(McpError::ClientError(
            "the shared MCP server runtime is not running".to_owned(),
        ));
    };
    let entry = {
        let mut entries = pool.entries.lock();
        entries.retain(|_, entry| {
            Arc::strong_count(entry) > 1
                || entry.try_lock().is_ok_and(|core| core.strong_count() > 0)
        });
        Arc::clone(entries.entry(key).or_default())
    };
    let mut current = entry.lock().await;
    if let Some(core) = current.upgrade()
        && core.is_usable().await
    {
        return Ok(core);
    }
    let started = pool
        .home
        .spawn(async move {
            let fresh = spawn().await?;
            Ok::<_, McpError>(fresh.into_pooled_core(advertise_elicitation))
        })
        .await
        .map_err(|error| {
            McpError::ClientError(format!(
                "the shared MCP server spawn did not finish: {error}"
            ))
        })??;
    *current = Arc::downgrade(&started);
    Ok(started)
}

/// What decides whether sessions start the same server the same way.
pub(super) struct Launch<'a> {
    pub(super) name: &'a str,
    pub(super) program: &'a str,
    pub(super) args: &'a [String],
    /// The `env` block of the server's config.
    pub(super) configured_env: Vec<(&'a str, &'a str)>,
    /// The environment the process starts from, before `configured_env`.
    pub(super) base_env: HashMap<String, String>,
    pub(super) cwd: Option<std::path::PathBuf>,
    pub(super) share: McpServerShare,
    pub(super) advertise_elicitation: bool,
}

impl Launch<'_> {
    /// Equal keys mean one process can serve both sessions.
    pub(super) fn key(&self) -> String {
        let mut hasher = Sha256::new();
        let mut field = |label: &str, value: &str| {
            hasher.update(label.as_bytes());
            hasher.update([0]);
            hasher.update(value.as_bytes());
            hasher.update([0]);
        };
        field("name", self.name);
        field("program", self.program);
        for arg in self.args {
            field("arg", arg);
        }
        let mut configured = self.configured_env.clone();
        configured.sort_unstable();
        for (name, value) in configured {
            field("configured", name);
            field("=", value);
        }
        let mut base: Vec<(&String, &String)> = self
            .base_env
            .iter()
            .filter(|(name, _)| !is_terminal_identity(name))
            .collect();
        base.sort_unstable();
        for (name, value) in base {
            field("base", name);
            field("=", value);
        }
        if self.share == McpServerShare::Folder {
            let cwd = self.cwd.as_deref().map(std::path::Path::to_string_lossy);
            field("cwd", cwd.as_deref().unwrap_or(""));
        }
        field(
            "elicitation",
            if self.advertise_elicitation { "1" } else { "0" },
        );
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

fn is_terminal_identity(name: &str) -> bool {
    TERMINAL_IDENTITY_VARS.contains(&name)
        || name.starts_with("VSCODE_")
        || name.starts_with("WARP_")
}

#[cfg(test)]
#[path = "stdio_pool_tests.rs"]
mod tests;
