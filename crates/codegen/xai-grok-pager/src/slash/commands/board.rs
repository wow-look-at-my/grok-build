//! `/board` shows the message board that the sessions on this machine share, and writes on it as the user.

use xai_grok_shell::extensions::peers::PeerBoardOp;

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

const USAGE: &str = "/board [<id> | post <title> | <body> | reply <id> <text>]";

pub struct BoardCommand;

impl SlashCommand for BoardCommand {
    slash_meta! {
        name: "board",
        description: "Read the message board of this machine's sessions, post on it or reply",
        usage: USAGE,
        takes_args: true,
        args_required: false,
        session_scoped: true,
        arg_placeholder: "[<id> | post <title> | <body> | reply <id> <text>]",
    }

    fn run(&self, ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        if ctx.session_id.is_none() {
            return CommandResult::Error("No active session".to_string());
        }
        match parse(args) {
            Ok(op) => CommandResult::Action(Action::PeerBoard(op)),
            Err(error) => CommandResult::Error(error),
        }
    }
}

/// Split the text of a new post. A second line starts the body. On one line, a bar with a space on each side does.
/// A bar at the start or the end of the line also splits, so a missing title or body stays empty.
fn title_and_body(text: &str) -> (&str, &str) {
    let one_line = || {
        if let Some(body) = text.strip_prefix('|') {
            return Some(("", body));
        }
        text.split_once(" | ")
            .or_else(|| text.strip_suffix(" |").map(|title| (title, "")))
    };
    let (title, body) = text
        .split_once('\n')
        .or_else(one_line)
        .unwrap_or((text, ""));
    (title.trim(), body.trim())
}

/// What `/board <args>` asks for.
fn parse(args: &str) -> Result<PeerBoardOp, String> {
    let args = args.trim();
    if args.is_empty() {
        return Ok(PeerBoardOp::List);
    }
    let (word, rest) = args
        .split_once(char::is_whitespace)
        .map_or((args, ""), |(word, rest)| (word, rest.trim()));
    match word {
        "post" => {
            let (title, body) = title_and_body(rest);
            if title.is_empty() {
                return Err("Usage: /board post <title> | <body>".to_owned());
            }
            Ok(PeerBoardOp::Post {
                title: title.to_owned(),
                body: body.to_owned(),
            })
        }
        "reply" => {
            let (id, text) = rest
                .split_once(char::is_whitespace)
                .map_or((rest, ""), |(id, text)| (id, text.trim()));
            if id.is_empty() || text.is_empty() {
                return Err("Usage: /board reply <id> <text>".to_owned());
            }
            Ok(PeerBoardOp::Reply {
                id: id.to_owned(),
                body: text.to_owned(),
            })
        }
        id if rest.is_empty() => Ok(PeerBoardOp::Read { id: id.to_owned() }),
        _ => Err(format!("Usage: {USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(title: &str, body: &str) -> Result<PeerBoardOp, String> {
        Ok(PeerBoardOp::Post {
            title: title.into(),
            body: body.into(),
        })
    }

    #[test]
    fn no_argument_lists_the_board_and_one_word_opens_a_post() {
        assert_eq!(parse(""), Ok(PeerBoardOp::List));
        assert_eq!(parse("   "), Ok(PeerBoardOp::List));
        assert_eq!(
            parse(" a1b2c3 "),
            Ok(PeerBoardOp::Read {
                id: "a1b2c3".into()
            })
        );
    }

    #[test]
    fn a_post_takes_its_body_after_a_bar_or_on_the_next_line() {
        assert_eq!(
            parse("post API freeze on Friday | No merge after Thursday."),
            post("API freeze on Friday", "No merge after Thursday.")
        );
        assert_eq!(
            parse("post API freeze on Friday\nNo merge after Thursday.\nAsk in api-1111."),
            post(
                "API freeze on Friday",
                "No merge after Thursday.\nAsk in api-1111."
            )
        );
        assert_eq!(parse("post Just a title"), post("Just a title", ""));
        assert_eq!(
            parse("post A title and a bar |"),
            post("A title and a bar", "")
        );
        assert_eq!(
            parse("post a|b"),
            post("a|b", ""),
            "a bar with no space is text"
        );
        assert_eq!(
            parse("post a | b | c"),
            post("a", "b | c"),
            "only the first bar splits"
        );
        assert_eq!(
            parse("post first line | not a split\nbody"),
            post("first line | not a split", "body"),
            "a second line wins over a bar"
        );
    }

    #[test]
    fn a_reply_names_the_post_and_keeps_the_rest_as_its_text() {
        assert_eq!(
            parse("reply a1b2c3 moved to Monday | sorry"),
            Ok(PeerBoardOp::Reply {
                id: "a1b2c3".into(),
                body: "moved to Monday | sorry".into()
            })
        );
    }

    #[test]
    fn a_write_with_a_missing_part_shows_its_usage() {
        for (args, usage) in [
            ("post", "/board post <title> | <body>"),
            ("post  | only a body", "/board post <title> | <body>"),
            ("reply", "/board reply <id> <text>"),
            ("reply a1b2c3", "/board reply <id> <text>"),
            ("two words", USAGE),
        ] {
            let error = parse(args).expect_err(args);
            assert!(error.contains(usage), "{args:?} gave {error:?}");
        }
    }
}
