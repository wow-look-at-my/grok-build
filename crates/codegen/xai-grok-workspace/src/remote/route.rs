//! Which machine runs a tool call.

use std::path::{Path, PathBuf};

use serde_json::Value;
use xai_grok_tools::types::tool::ToolKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Local,
    Remote,
    /// A task id can belong to a subagent here or to a command there.
    LocalThenRemote,
}

/// Whether the server gets a tool of this kind.
pub(crate) fn runs_on_the_remote(kind: ToolKind) -> bool {
    side_of_kind(kind) != Side::Local
}

// Every kind is named, so a new one does not compile until somebody picks its machine.
fn side_of_kind(kind: ToolKind) -> Side {
    match kind {
        ToolKind::Read
        | ToolKind::Edit
        | ToolKind::Delete
        | ToolKind::ListDir
        | ToolKind::Write
        | ToolKind::Move
        | ToolKind::Search
        | ToolKind::Lsp
        | ToolKind::Execute
        | ToolKind::List
        | ToolKind::Monitor
        | ToolKind::Ci
        | ToolKind::Git
        | ToolKind::CodeNav => Side::Remote,
        ToolKind::BackgroundTaskAction | ToolKind::KillTaskAction => Side::LocalThenRemote,
        ToolKind::Plan
        | ToolKind::WebSearch
        | ToolKind::WebFetch
        | ToolKind::Skill
        | ToolKind::MemorySearch
        | ToolKind::MemoryGet
        | ToolKind::Task
        | ToolKind::ActiveAgentMessage
        | ToolKind::EnterPlan
        | ToolKind::ExitPlan
        | ToolKind::AskUser
        | ToolKind::ImageGen
        | ToolKind::VideoGen
        | ToolKind::ImageToVideo
        | ToolKind::ReferenceToVideo
        | ToolKind::DeployApp
        | ToolKind::InitOrUpdateApp
        | ToolKind::SearchTool
        | ToolKind::UseTool
        | ToolKind::Workflow
        | ToolKind::SendMessage
        | ToolKind::Feedback
        | ToolKind::Other => Side::Local,
    }
}

fn takes_a_file(kind: ToolKind) -> bool {
    matches!(
        kind,
        ToolKind::Read
            | ToolKind::Edit
            | ToolKind::Write
            | ToolKind::Move
            | ToolKind::List
            | ToolKind::ListDir
            | ToolKind::Search
    )
}

/// The machine for one call. `home` is the local grok home, and `mirror` the folder that stands for remote files.
///
/// The agent keeps files of its own in `home`: the plan, user skills, long tool results. The model names them in
/// ordinary file calls, so such a call must stay here.
pub(crate) fn side_of(kind: Option<ToolKind>, args: &Value, home: &Path, mirror: &Path) -> Side {
    let Some(kind) = kind else {
        return Side::Local;
    };
    let side = side_of_kind(kind);
    if side == Side::Remote && takes_a_file(kind) && names_an_agent_file(args, home, mirror) {
        return Side::Local;
    }
    side
}

/// Whether `text` names a file that the agent keeps in the local grok home.
pub(crate) fn is_agent_file(text: &str, home: &Path, mirror: &Path) -> bool {
        let path = PathBuf::from(shellexpand::tilde(text).as_ref());
        path.is_absolute()
            && path.starts_with(home)
            && !path.starts_with(mirror)
            // Both machines can have the same home path. The session folder exists only here.
            && (path.starts_with(home.join("sessions")) || path.exists())
}

fn names_an_agent_file(args: &Value, home: &Path, mirror: &Path) -> bool {
    args.as_object().is_some_and(|args| {
        args.values()
            .filter_map(Value::as_str)
            .filter(|text| !text.contains('\n'))
            .any(|text| is_agent_file(text, home, mirror))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_calls_go_to_the_remote_and_agent_state_stays() {
        let home = Path::new("/home/me/.grok");
        let mirror = Path::new("/home/me/.grok/remote-workspaces/box/tree");
        let side = |kind, args| side_of(Some(kind), &args, home, mirror);
        assert_eq!(
            side(ToolKind::Execute, json!({"command": "ls"})),
            Side::Remote
        );
        assert_eq!(
            side(ToolKind::Read, json!({"path": "src/a.rs"})),
            Side::Remote
        );
        assert_eq!(side(ToolKind::Plan, json!({})), Side::Local);
        assert_eq!(side(ToolKind::Task, json!({})), Side::Local);
        assert_eq!(
            side(ToolKind::KillTaskAction, json!({"task_id": "x"})),
            Side::LocalThenRemote
        );
        assert_eq!(side_of(None, &json!({}), home, mirror), Side::Local);
    }

    #[test]
    fn a_file_of_the_agent_stays_here() {
        let home = tempfile::tempdir().unwrap();
        let mirror = home.path().join("remote-workspaces/box/tree");
        std::fs::create_dir_all(home.path().join("skills/a")).unwrap();
        let skill = home.path().join("skills/a/SKILL.md");
        std::fs::write(&skill, "x").unwrap();
        let side =
            |kind, path: &Path| side_of(Some(kind), &json!({"path": path}), home.path(), &mirror);
        assert_eq!(side(ToolKind::Read, &skill), Side::Local);
        let plan = home.path().join("sessions/s/1/plan.md");
        assert_eq!(side(ToolKind::Write, &plan), Side::Local, "a new plan file");
        assert_eq!(
            side(ToolKind::Read, &mirror.join("AGENTS.md")),
            Side::Remote
        );
        assert_eq!(
            side(ToolKind::Read, &home.path().join("skills/only-there.md")),
            Side::Remote
        );
        assert_eq!(side(ToolKind::Execute, &skill), Side::Remote);
    }
}
