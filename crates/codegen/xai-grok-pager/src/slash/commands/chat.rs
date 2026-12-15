//! `/chat`: start a chat session, a conversation with no tools.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct ChatCommand;

impl SlashCommand for ChatCommand {
    slash_meta! {
        name: "chat",
        description: "Start a chat with no tools",
        usage: "/chat",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::NewChatSession)
    }
}
