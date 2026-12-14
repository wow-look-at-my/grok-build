use super::*;
use crate::app::{Command, PagerArgs};
use clap::Parser;
use pretty_assertions::assert_eq;
fn agent_args(mode: &[&str]) -> Box<AgentArgs> {
    let parsed =
        PagerArgs::try_parse_from(["grok", "agent"].into_iter().chain(mode.iter().copied()))
            .expect("parse agent arguments");
    let Some(Command::Agent(args)) = parsed.command else {
        panic!("agent subcommand required");
    };
    args
}
/// The TUI default does not reach `grok agent`: a setting has to ask for the leader.
#[test]
fn agent_without_a_leader_setting_runs_in_process() {
    let config = Config::default();
    let empty: toml::Value = toml::Value::Table(Default::default());
    for arguments in [vec!["stdio"], vec!["headless"], vec![]] {
        let args = agent_args(&arguments);
        let runtime = Backend::Shell.resolve(&args, &config, &empty);
        assert!(
            !runtime.leader_mode().use_leader,
            "arguments: {arguments:?}"
        );
        assert_eq!(runtime.leader_mode().policy_disable_reason, None);
    }
    let args = agent_args(&["--leader", "stdio"]);
    assert!(
        Backend::Shell
            .resolve(&args, &config, &empty)
            .leader_mode()
            .use_leader
    );
}
/// `--plugin-dir` belongs to one process, so the config alone does not move that process to the leader.
#[test]
fn agent_with_plugin_dir_runs_in_process_unless_leader_is_forced() {
    let config = Config::default();
    let raw_config: toml::Value = toml::toml! {
        [cli] use_leader = true
    }
    .into();
    let args = agent_args(&["--plugin-dir", "/tmp/plugins", "stdio"]);
    assert!(
        !Backend::Shell
            .resolve(&args, &config, &raw_config)
            .leader_mode()
            .use_leader
    );
    let forced = agent_args(&["--leader", "--plugin-dir", "/tmp/plugins", "stdio"]);
    assert!(
        Backend::Shell
            .resolve(&forced, &config, &raw_config)
            .leader_mode()
            .use_leader
    );
}
#[test]
fn shell_runtime_preserves_leader_resolution() {
    let config = Config::default();
    let raw_config = toml::toml! {
        [cli] use_leader = true
    }
    .into();
    for (arguments, eligible) in [
        (vec!["stdio"], true),
        (vec!["--leader", "stdio"], true),
        (vec!["--no-leader", "stdio"], true),
        (vec!["headless"], true),
        (vec!["serve"], false),
        (vec!["leader"], false),
        (vec![], true),
    ] {
        let args = agent_args(&arguments);
        let runtime = Backend::Shell.resolve(&args, &config, &raw_config);
        let expected = resolve_leader_mode(
            args.leader,
            args.no_leader,
            &raw_config,
            config.remote_settings.as_ref(),
            eligible,
            xai_grok_sandbox::requested_confinement_profile(),
        );
        assert_eq!(
            (Backend::Shell, expected),
            (runtime.backend, runtime.leader_mode()),
            "arguments: {arguments:?}"
        );
    }
}
