//! `/chat`: start a chat session, a session that runs from the home directory and belongs to no project.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct ChatCommand;

impl SlashCommand for ChatCommand {
    slash_meta! {
        name: "chat",
        description: "Start a chat that is not tied to this directory",
        usage: "/chat",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::NewChatSession)
    }
}
