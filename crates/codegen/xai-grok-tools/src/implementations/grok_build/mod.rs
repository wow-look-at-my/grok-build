//! New-architecture tool implementations (NewTool trait).
//!
//! Each sub-module here contains a tool that implements `NewTool` instead
//! of the old `Tool` trait. During migration, old implementations live in
//! `implementations/<tool>/` and new implementations live in
//! `implementations/grok_build/<tool>/`.
//!
//! The [`register_all()`] function is the single entry-point for wiring up
//! the standard toolset. It inserts shared resources (`Terminal`,
//! `AvailableSkills`, `BashParams`) and registers every built-in tool.

/// Refuse a model request to an endpoint missing from `[endpoints] allowed_endpoints`.
pub(crate) fn allow_endpoint(url: &str, tool: &str) -> Result<(), xai_tool_runtime::ToolError> {
    xai_grok_extra_ca::endpoint_allowlist::check(url).map_err(|refusal| {
        xai_tool_runtime::ToolError::execution(
            xai_tool_protocol::ToolId::new(tool).expect("valid tool id"),
            refusal.to_string(),
        )
    })
}

#[path = "app_builder_stub.rs"]
pub mod app_builder;
pub mod ask_user_question;
pub mod bash;
/// One tail truncation in this module walks to a char boundary by hand instead of calling `util::tail_bytes`.
#[allow(clippy::string_slice)]
pub mod ci;
pub mod code_nav;
pub mod copy_move;
#[path = "deploy_app_stub.rs"]
pub mod deploy_app;
pub mod enter_plan_mode;
pub mod exit_plan_mode;
pub mod git;
pub mod grep;
pub mod image_edit;
pub mod image_gen;
#[path = "init_or_update_app_stub.rs"]
pub mod init_or_update_app;
pub mod kill_task;
pub mod list_dir;
pub mod lsp;
pub mod media_bearer;
pub(crate) mod media_client;
pub mod monitor;
pub mod peers;
pub mod read_file;
pub mod scheduler;
pub mod search_replace;
pub mod send_feedback;
pub mod send_message;
pub mod send_subagent_message;
pub(crate) mod storage;
pub mod task;
pub mod task_output;
pub mod todo;
pub mod video_gen;
pub mod web_fetch;
pub mod web_search;
pub mod workflow;
pub use app_builder::AppBuilderDeployerConfig;
pub use ask_user_question::AskUserQuestionTool;
pub use bash::BashTool;
pub use ci::{CI_TOOL_NAME, CiTool};
pub use code_nav::{CODE_NAV_TOOL_NAME, CodeNavTool};
pub use copy_move::{CopyFileTool, MoveFileTool};
pub use deploy_app::DEPLOY_APP_TOOL_NAME;
pub use enter_plan_mode::EnterPlanModeTool;
pub use exit_plan_mode::ExitPlanModeTool;
pub use git::{GIT_TOOL_NAME, GitTool};
pub use grep::GrepTool;
pub use image_edit::{IMAGE_EDIT_TOOL_NAME, ImageEditTool};
pub use image_gen::{
    IMAGE_GEN_TOOL_NAME, IMAGINE_COMMAND_NAME, ImageGenTool, imagine_instruction,
    imagine_usage_message,
};
pub use init_or_update_app::INIT_OR_UPDATE_APP_TOOL_NAME;
pub use kill_task::{KillTaskTool, KillTerminalCommandTool};
pub use list_dir::ListDirTool;
pub use lsp::LspTool;
pub use monitor::tool::MonitorTool;
pub use peers::{
    PEER_TEXT_MAX_BYTES, PEERS_TOOL_NAME, POST_TITLE_MAX_CHARS, PeerNetwork, PeersTool,
    author_name, notice_text, notice_title, render_peer_message,
};
pub use read_file::ReadFileTool;
pub use scheduler::create::{
    SCHEDULER_CREATE_TOOL_NAME, SchedulerCreateTool, loop_schedule_instruction, loop_usage_message,
};
pub use scheduler::delete::{SCHEDULER_DELETE_TOOL_NAME, SchedulerDeleteTool};
pub use scheduler::list::SchedulerListTool;
pub use search_replace::SearchReplaceTool;
pub use send_feedback::{SEND_FEEDBACK_TOOL_NAME, SendFeedbackTool};
pub use send_message::{
    ParentMessenger, SEND_MESSAGE_TOOL_NAME, SendMessageTool, render_subagent_message,
};
pub use send_subagent_message::{
    SEND_SUBAGENT_MESSAGE_TOOL_NAME, SendSubagentMessageDisposition, SendSubagentMessageTool,
};
pub use task::{TaskTool, is_task_tool_id};
pub use task_output::{GetTerminalCommandOutputTool, TaskOutputTool};
pub use todo::TodoWriteTool;
pub use video_gen::{
    IMAGE_TO_VIDEO_TOOL_NAME, IMAGINE_VIDEO_COMMAND_NAME, ImageToVideoTool,
    REFERENCE_TO_VIDEO_TOOL_NAME, ReferenceToVideoTool, imagine_video_instruction,
    imagine_video_usage_message,
};
pub use web_fetch::{WebFetchClient, WebFetchConfig, WebFetchParams, WebFetchTool};
pub use web_search::WebSearchTool;
pub use workflow::{
    WORKFLOW_TOOL_NAME, WorkflowTool, is_workflow_tool, is_workflow_tool_id,
    workflow_tool_short_name,
};
