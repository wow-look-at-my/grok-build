//! Proxy mode on the command line: `grok workspace serve` on one machine, `grok --workspace <url>` on the other.

use anyhow::Context as _;
use xai_grok_workspace::remote::{
    RemoteTarget, RemoteWorkspace, ServeOptions, activate, serve as start_server,
};

use crate::app::cli::{Command, PagerArgs, WorkspaceServeArgs};

/// Connect to the workspace that `--workspace` names, and make its mirror the current folder.
///
/// Runs before anything reads the project, because every later step finds the project through the current folder.
pub async fn enter(args: &mut PagerArgs) -> anyhow::Result<()> {
    let Some(url) = args.workspace.take() else {
        return Ok(());
    };
    anyhow::ensure!(
        matches!(args.command, None | Some(Command::Dashboard)),
        "--workspace works with the TUI and with -p, not with a subcommand"
    );
    if let Some(profile) = xai_grok_sandbox::requested_confinement_profile() {
        anyhow::bail!(
            "sandbox profile '{profile}' confines this machine, but with --workspace the commands run on the \
			 other one; start `grok --sandbox {profile} workspace serve` there and drop the profile here"
        );
    }
    let target = RemoteTarget::new(&url, args.workspace_secret.take())?;
    let remote = RemoteWorkspace::connect(&target).await?;
    std::env::set_current_dir(remote.local_cwd())
        .with_context(|| format!("cannot open {}", remote.local_cwd().display()))?;
    for file in remote.skipped_context() {
        eprintln!(
            "grok: {file} is too large to copy from the remote workspace; the agent does not see it"
        );
    }
    // A leader is a process of its own, and its sessions belong to folders of this machine.
    args.leader = false;
    args.no_leader = true;
    let shown = remote.clone();
    crate::util::set_path_name(Box::new(move |path| shown.shown_path(path)));
    let location = remote.clone();
    crate::util::set_location_name(Box::new(move |path| location.location(path)));
    activate(remote)
}

pub async fn serve(args: WorkspaceServeArgs) -> anyhow::Result<()> {
    let cwd = match args.cwd {
        Some(cwd) => cwd,
        None => std::env::current_dir().context("cannot read the current directory")?,
    };
    let mut serving = start_server(ServeOptions {
        bind: args.bind,
        cwd,
        secret: args.secret,
    })
    .await?;
    println!(
        "{}",
        banner(
            &serving.cwd.display().to_string(),
            serving.addr,
            &serving.secret
        )
    );
    let stopped = tokio::select! {
        error = serving.failed() => Err(error),
        signal = stop_signal() => signal.context("cannot wait for a stop signal"),
    };
    eprintln!("Stopping. Commands that still run end now.");
    serving.stop().await;
    stopped
}

fn banner(cwd: &str, addr: std::net::SocketAddr, secret: &str) -> String {
    let port = addr.port();
    let reach = if addr.ip().is_loopback() {
        format!(
            "Only this machine can connect. From another one, open a tunnel first:\n\n  \
			 ssh -N -L {port}:127.0.0.1:{port} <this machine>\n\n\
			 Then start grok there:\n\n  \
			 GROK_WORKSPACE_SECRET={secret} grok --workspace ws://127.0.0.1:{port}"
        )
    } else {
        let host = if addr.ip().is_unspecified() {
            format!("<this machine>:{port}")
        } else {
            addr.to_string()
        };
        format!(
            "Start grok on the other machine:\n\n  \
			 GROK_WORKSPACE_SECRET={secret} grok --workspace ws://{host}\n\n\
			 ws:// is not encrypted. On a network that others use, listen on 127.0.0.1 and connect through SSH \
			 or a TLS proxy (wss://)."
        )
    };
    format!(
        "Serving {cwd} on {addr}\n\n{reach}\n\n\
		 Whoever has the secret can run commands here as this user. Press Ctrl+C to stop."
    )
}

#[cfg(unix)]
async fn stop_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn stop_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[test]
    fn the_flags_that_name_local_folders_conflict_with_a_remote_workspace() {
        for flag in [
            "--cwd=/x",
            "--worktree=x",
            "--leader",
            "--chat",
            "--restore-code",
        ] {
            let args = PagerArgs::try_parse_from(["grok", "--workspace", "ws://box", flag]);
            assert!(args.is_err(), "{flag} was accepted");
        }
        let args = PagerArgs::try_parse_from(["grok", "--workspace", "ws://box", "-c"]).unwrap();
        assert_eq!(args.workspace.as_deref(), Some("ws://box"));
    }

    #[test]
    fn serve_listens_on_this_machine_alone_by_default() {
        let args = PagerArgs::try_parse_from(["grok", "workspace", "serve"]).unwrap();
        let Some(Command::Workspace(workspace)) = args.command else {
            panic!("not the workspace command");
        };
        let crate::app::cli::WorkspaceMgmtCommand::Serve(serve) = workspace.command else {
            panic!("not the serve command");
        };
        assert!(serve.bind.ip().is_loopback());
    }

    #[test]
    fn the_banner_shows_a_command_that_connects() {
        let local = banner("/work", "127.0.0.1:2420".parse().unwrap(), "s3");
        assert!(local.contains("ssh -N -L 2420:127.0.0.1:2420"), "{local}");
        assert!(local.contains("GROK_WORKSPACE_SECRET=s3 grok --workspace ws://127.0.0.1:2420"));
        let open = banner("/work", "0.0.0.0:2420".parse().unwrap(), "s3");
        assert!(open.contains("ws://<this machine>:2420"), "{open}");
        assert!(open.contains("not encrypted"), "{open}");
    }
}
