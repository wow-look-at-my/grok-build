//! Agent commands use one runtime for backend selection and leader resolution.
use crate::app::{AgentArgs, AgentCmd, LeaderMode, resolve_leader_mode};
use anyhow::Result;
use xai_grok_shell::agent::config::Config;
pub struct AgentRuntime {
    backend: Backend,
    leader_mode: LeaderMode<'static>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Shell,
}
impl AgentRuntime {
    pub fn from_args(args: &AgentArgs, config: &Config, raw_config: &toml::Value) -> AgentRuntime {
        Backend::configured().resolve(args, config, raw_config)
    }
    pub fn leader_mode(&self) -> LeaderMode<'static> {
        self.leader_mode
    }
    pub async fn run_stdio(&self, config: &Config) -> Result<()> {
        match self.backend {
            Backend::Shell => {
                xai_grok_shell::agent::app::run_stdio_agent(
                    config,
                    None,
                    config.memory_config.clone(),
                )
                .await
            }
        }
    }
}
impl Backend {
    fn configured() -> Backend {
        Backend::Shell
    }
    fn resolve(self, args: &AgentArgs, config: &Config, raw_config: &toml::Value) -> AgentRuntime {
        let backend = self.for_command(args.mode.as_ref());
        let mode_can_attach = matches!(
            &args.mode,
            None | Some(AgentCmd::Stdio) | Some(AgentCmd::Headless(_))
        );
        let leader_mode = match backend {
            Backend::Shell => resolve_leader_mode(
                args.leader,
                args.no_leader,
                raw_config,
                config.remote_settings.as_ref(),
                mode_can_attach && agent_asks_for_leader(args, config, raw_config),
                xai_grok_shell::leader::confinement_without_leader(),
            ),
        };
        AgentRuntime {
            backend,
            leader_mode,
        }
    }
    fn for_command(self, command: Option<&AgentCmd>) -> Backend {
        match command {
            Some(AgentCmd::Stdio) => self,
            None | Some(AgentCmd::Headless(_) | AgentCmd::Serve(_) | AgentCmd::Leader(_)) => {
                Backend::Shell
            }
        }
    }
}
/// Whether a `grok agent` process attaches to the shared leader.
///
/// The TUI default does not reach this command. Its caller owns the process: an SDK or an editor sets the agent up through `initialize` and per-process flags. The first client of a leader sets those for every later one. So
/// a setting has to ask for the leader, and `--plugin-dir` keeps the agent in this process.
fn agent_asks_for_leader(args: &AgentArgs, config: &Config, raw_config: &toml::Value) -> bool {
    if !args.plugin_dirs.is_empty() {
        return false;
    }
    let remote_names_it = cfg!(feature = "release-dist")
        && config
            .remote_settings
            .as_ref()
            .is_some_and(|s| s.leader_mode.is_some());
    let env_names_it =
        crate::app::use_leader_from_env(std::env::var(crate::app::USE_LEADER_ENV).ok().as_deref())
            .is_some();
    env_names_it
        || xai_grok_shell::util::config::use_leader_from_toml_opt(raw_config).is_some()
        || remote_names_it
}
#[cfg(test)]
#[path = "agent_runtime_tests.rs"]
mod tests;
