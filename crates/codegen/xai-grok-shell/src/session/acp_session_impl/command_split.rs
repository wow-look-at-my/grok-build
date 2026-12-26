//! Experimental split-and-tee.

use std::sync::Arc;

use agent_client_protocol as acp;
use xai_grok_sampling_types::ConversationItem;
use xai_grok_sampling_types::conversation::ToolCall;
use xai_grok_tools::implementations::grok_build::bash::command_plan::split_command_list;

use super::SessionActor;

/// One tool call of a split chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChainMember {
    pub(super) id: String,
    pub(super) only_if_previous_succeeded: bool,
}

/// The tool calls one model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SplitChain {
    pub(super) members: Vec<ChainMember>,
}

/// How a finished tool call ended, as the next member of its chain reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CallOutcome {
    Succeeded,
    Failed,
    /// The command still runs in the background. A later command would run beside it, not after it.
    Backgrounded,
}

/// What the next member of a chain does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ChainStep {
    Run,
    /// Report `reason` as the call's result and carry `outcome` to the next
    /// member.
    Skip {
        reason: String,
        outcome: CallOutcome,
    },
}

pub(super) fn chain_step(
    previous: Option<CallOutcome>,
    only_if_previous_succeeded: bool,
) -> ChainStep {
    match previous {
        Some(CallOutcome::Backgrounded) => ChainStep::Skip {
            reason: "Not run: the command before it in the same call moved to the background and \
			         can still be running, so this one would not run after it. Run it again once \
			         that task finishes."
                .to_string(),
            outcome: CallOutcome::Backgrounded,
        },
        Some(CallOutcome::Succeeded) => ChainStep::Run,
        Some(CallOutcome::Failed) | None if only_if_previous_succeeded => ChainStep::Skip {
            reason:
                "Not run: it was joined with && to the command before it, which did not succeed."
                    .to_string(),
            outcome: CallOutcome::Failed,
        },
        Some(CallOutcome::Failed) | None => ChainStep::Run,
    }
}

/// The model wrote one command and reads one result for each command of it.
/// Without this note it reads the extra calls as its own error and runs the command again.
const SPLIT_NOTE: &str = "\n\n[The harness ran your one command as separate calls, one for each \
     command of its `;`/`&&` chain, in order. `;` and `&&` kept their meaning, and each call has \
     its own result and exit code. This is call 2 of that command. Do not run the command again \
     as one call.]";

/// The id suffix of the second call of a split chain.
const SECOND_CALL_SUFFIX: &str = "_split2";

/// Add the split note to the result of the second call of a chain. Every chain
/// has a second call, and its id alone names it.
pub(super) fn with_split_note(call_id: &str, mut result: String) -> String {
    if call_id.ends_with(SECOND_CALL_SUFFIX) {
        result.push_str(SPLIT_NOTE);
    }
    result
}

/// The argument keys of the bash tool, as this session's model sees them.
pub(super) struct BashKeys<'a> {
    pub(super) command: &'a str,
    pub(super) is_background: &'a str,
}

/// Replace each splittable bash call in `items` with one call per command.
/// The first call keeps the model's id, so it takes over the row the pager
/// drew while the model wrote it. The provider fields ride on that first call
/// only, since they belong to the call the model made.
pub(super) fn split_bash_calls(
    items: &mut [ConversationItem],
    is_bash: impl Fn(&str) -> bool,
    keys: &BashKeys<'_>,
) -> Vec<SplitChain> {
    let mut chains = Vec::new();
    for item in items {
        let ConversationItem::Assistant(assistant) = item else {
            continue;
        };
        if !assistant.tool_calls.iter().any(|c| is_bash(&c.name)) {
            continue;
        }
        let mut calls = Vec::with_capacity(assistant.tool_calls.len());
        for call in std::mem::take(&mut assistant.tool_calls) {
            match split_call(&call, &is_bash, keys) {
                Some((split, chain)) => {
                    calls.extend(split);
                    chains.push(chain);
                }
                None => calls.push(call),
            }
        }
        assistant.tool_calls = calls;
    }
    chains
}

fn split_call(
    call: &ToolCall,
    is_bash: &impl Fn(&str) -> bool,
    keys: &BashKeys<'_>,
) -> Option<(Vec<ToolCall>, SplitChain)> {
    if !is_bash(&call.name) {
        return None;
    }
    let serde_json::Value::Object(args) = serde_json::from_str(&call.arguments).ok()? else {
        return None;
    };
    let background = args
        .get(keys.is_background)
        .and_then(xai_tool_types::serde_lenient::lenient_bool_from_json)
        .unwrap_or(false);
    if background {
        return None;
    }
    let segments = split_command_list(args.get(keys.command)?.as_str()?)?;
    let mut calls = Vec::with_capacity(segments.len());
    let mut members = Vec::with_capacity(segments.len());
    for (idx, segment) in segments.into_iter().enumerate() {
        let id = if idx == 0 {
            call.id.to_string()
        } else {
            format!("{}_split{}", call.id, idx + 1)
        };
        let mut args = args.clone();
        args.insert(
            keys.command.to_string(),
            serde_json::Value::String(segment.command),
        );
        calls.push(ToolCall {
            id: Arc::from(id.as_str()),
            name: call.name.clone(),
            arguments: Arc::from(serde_json::Value::Object(args).to_string()),
            vendor: if idx == 0 {
                call.vendor.clone()
            } else {
                Default::default()
            },
        });
        members.push(ChainMember {
            id,
            only_if_previous_succeeded: segment.only_if_previous_succeeded,
        });
    }
    Some((calls, SplitChain { members }))
}

/// A native tool of this session: its name and its argument keys, as the model sees them.
pub(super) struct NativeTool {
    pub(super) name: String,
    /// The client-facing name of a canonical argument.
    pub(super) key: Box<dyn Fn(&'static str) -> String>,
}

/// The native tools a shell command can become. `None` when the session has no such tool.
pub(super) struct NativeTools {
    /// The code index, for a search command.
    pub(super) nav: Option<NativeTool>,
    /// The file read tool, for a command that only prints a file.
    pub(super) read: Option<NativeTool>,
}

/// The call that answers `command` with no shell: the tool name and its arguments.
fn native_call(command: &str, tools: &NativeTools) -> Option<(String, serde_json::Value)> {
    use xai_grok_tools::implementations::grok_build::bash::command_plan::{
        native_read, native_search,
    };
    let mut args = serde_json::Map::new();
    if let (Some(nav), Some(search)) = (&tools.nav, native_search(command)) {
        let mut set = |key: &'static str, value: serde_json::Value| {
            args.insert((nav.key)(key), value);
        };
        set("action", search.action.into());
        set("query", search.query.into());
        if let Some(scope) = search.scope {
            set("scope", scope.into());
        }
        if let Some(glob) = search.glob {
            set("glob", glob.into());
        }
        if search.ignore_case {
            set("ignore_case", true.into());
        }
        if let Some(context) = search.context {
            set("context", context.into());
        }
        if let Some(output) = search.output {
            set("output", output.into());
        }
        if let Some(limit) = search.limit {
            set("limit", limit.into());
        }
        set("from_command", command.into());
        return Some((nav.name.clone(), args.into()));
    }
    let (read_tool, read) = (tools.read.as_ref()?, native_read(command)?);
    let mut set = |key: &'static str, value: serde_json::Value| {
        args.insert((read_tool.key)(key), value);
    };
    set("target_file", read.path.into());
    if let Some(offset) = read.offset {
        set("offset", offset.into());
    }
    if let Some(limit) = read.limit {
        set("limit", limit.into());
    }
    Some((read_tool.name.clone(), args.into()))
}

/// Turn each bash call that a native tool answers into a call of that tool.
/// A member of a chain whose exit status the next member waits for stays a shell command:
/// `rg x && echo found` asks the shell whether `rg` matched.
/// Returns how many calls changed.
pub(super) fn convert_native_calls(
    items: &mut [ConversationItem],
    is_bash: impl Fn(&str) -> bool,
    keys: &BashKeys<'_>,
    chains: &[SplitChain],
    tools: &NativeTools,
) -> usize {
    let gates_next = |id: &str| {
        chains.iter().any(|chain| {
            chain
                .members
                .windows(2)
                .any(|pair| matches!(pair, [this, next] if this.id == id && next.only_if_previous_succeeded))
        })
    };
    let mut converted = 0;
    for item in items {
        let ConversationItem::Assistant(assistant) = item else {
            continue;
        };
        for call in &mut assistant.tool_calls {
            if !is_bash(&call.name) || gates_next(&call.id) {
                continue;
            }
            let Ok(serde_json::Value::Object(args)) =
                serde_json::from_str::<serde_json::Value>(&call.arguments)
            else {
                continue;
            };
            let background = args
                .get(keys.is_background)
                .and_then(xai_tool_types::serde_lenient::lenient_bool_from_json)
                .unwrap_or(false);
            let Some(command) = args.get(keys.command).and_then(|c| c.as_str()) else {
                continue;
            };
            if background {
                continue;
            }
            let Some((name, native_args)) = native_call(command, tools) else {
                continue;
            };
            call.name = name;
            call.arguments = Arc::from(native_args.to_string());
            converted += 1;
        }
    }
    converted
}

impl SessionActor {
    /// Split the joined bash calls of a model response, when the session runs
    /// split-and-tee. Returns the chains to run in order.
    pub(super) async fn split_joined_bash_calls(
        &self,
        items: &mut [ConversationItem],
    ) -> Vec<SplitChain> {
        use xai_grok_tools::types::tool::{ToolKind, ToolNamespace};
        if !self.agent.borrow().reminder_policy().split_joined_commands
            || xai_grok_config::shell::ampersand_semantics()
                != xai_grok_config::shell::AmpersandSemantics::PosixBackground
        {
            return Vec::new();
        }
        let bridge = self.agent.borrow().tool_bridge().clone();
        let renderer = bridge.template_renderer_snapshot().await;
        let param = |name: &'static str| {
            renderer
                .as_ref()
                .and_then(|r| r.param_for_kind(ToolKind::Execute, name))
                .unwrap_or(name)
                .to_string()
        };
        let (command, is_background) = (param("command"), param("is_background"));
        let keys = BashKeys {
            command: &command,
            is_background: &is_background,
        };
        // Only the grok_build bash tool: the split is made for its shell.
        let is_bash = |name: &str| {
            bridge.tool_kind(name) == Some(ToolKind::Execute)
                && bridge.tool_namespace(name) == Some(ToolNamespace::GrokBuild)
        };
        let chains = split_bash_calls(items, is_bash, &keys);
        // A search or a plain file print becomes a call of the native tool, when this
        // session has that tool. Only a grok_build tool: the arguments are its own.
        let native = |kind: ToolKind| {
            let name = renderer.as_ref()?.tool_for_kind(kind)?.to_owned();
            if bridge.tool_namespace(&name) != Some(ToolNamespace::GrokBuild) {
                return None;
            }
            let renderer = renderer.clone();
            Some(NativeTool {
                name,
                key: Box::new(move |canonical| {
                    renderer
                        .as_ref()
                        .and_then(|r| r.param_for_kind(kind, canonical))
                        .unwrap_or(canonical)
                        .to_string()
                }),
            })
        };
        let tools = NativeTools {
            nav: native(ToolKind::CodeNav),
            read: native(ToolKind::Read),
        };
        let converted = convert_native_calls(items, is_bash, &keys, &chains, &tools);
        if converted > 0 {
            tracing::debug!(converted, "shell commands ran as native tool calls");
        }
        chains
    }

    /// Report a chain member that did not run, with its own row and result.
    pub(super) async fn skip_chain_call(
        &self,
        call: crate::sampling::types::ToolCallResponse,
        reason: String,
    ) -> Result<(), acp::Error> {
        // A skipped call has no gate, so its hooks must not run again.
        self.pre_tool_use_prefetch.borrow_mut().remove(&call.id);
        let tool_call_id = acp::ToolCallId::new(Arc::from(call.id.clone()));
        let raw_input = serde_json::from_str::<serde_json::Value>(&call.function.arguments).ok();
        self.send_update(
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(tool_call_id.clone(), call.function.name.clone())
                    .kind(acp::ToolKind::Execute)
                    .status(acp::ToolCallStatus::Pending)
                    .raw_input(raw_input)
                    .meta(self.stamp_tool_meta(None, &call.function.name, None)),
            ),
            None,
        )
        .await;
        self.handle_tool_not_executed(&call.id, &tool_call_id, reason)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_sampling_types::conversation::AssistantItem;

    const KEYS: BashKeys<'static> = BashKeys {
        command: "command",
        is_background: "is_background",
    };

    fn assistant(calls: Vec<ToolCall>) -> ConversationItem {
        ConversationItem::Assistant(AssistantItem {
            content: Arc::from(""),
            tool_calls: calls,
            model_id: None,
            model_fingerprint: None,
            reasoning_effort: None,
        })
    }

    fn call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: Arc::from(id),
            name: name.to_string(),
            arguments: Arc::from(args.to_string()),
            vendor: [("sig".to_string(), serde_json::json!("abc"))]
                .into_iter()
                .collect(),
        }
    }

    fn commands(item: &ConversationItem) -> Vec<(String, String)> {
        let ConversationItem::Assistant(a) = item else {
            panic!()
        };
        a.tool_calls
            .iter()
            .map(|c| {
                let args: serde_json::Value = serde_json::from_str(&c.arguments).unwrap();
                (
                    c.id.to_string(),
                    args["command"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn one_result_of_every_chain_says_that_the_harness_split_the_command() {
        let mut items = vec![assistant(vec![call(
            "b1",
            "run_terminal_cmd",
            serde_json::json!({"command": "date; make && make test"}),
        )])];
        let chains = split_bash_calls(&mut items, |n| n == "run_terminal_cmd", &KEYS);
        let noted: Vec<bool> = chains[0]
            .members
            .iter()
            .map(|m| with_split_note(&m.id, "exit: 0".into()).ends_with(SPLIT_NOTE))
            .collect();
        assert_eq!(noted, [false, true, false]);
        assert_eq!(with_split_note("b1", "exit: 0".into()), "exit: 0");
    }

    #[test]
    fn a_joined_bash_call_becomes_one_call_per_command() {
        let mut items = vec![assistant(vec![
            call("r1", "read_file", serde_json::json!({"path": "a"})),
            call(
                "b1",
                "run_terminal_cmd",
                serde_json::json!({"command": "date; make && make test", "description": "build"}),
            ),
        ])];
        let chains = split_bash_calls(&mut items, |n| n == "run_terminal_cmd", &KEYS);
        assert_eq!(
            commands(&items[0]),
            vec![
                ("r1".into(), String::new()),
                ("b1".into(), "date".into()),
                ("b1_split2".into(), "make".into()),
                ("b1_split3".into(), "make test".into()),
            ]
        );
        assert_eq!(
            chains,
            vec![SplitChain {
                members: vec![
                    ChainMember {
                        id: "b1".into(),
                        only_if_previous_succeeded: false
                    },
                    ChainMember {
                        id: "b1_split2".into(),
                        only_if_previous_succeeded: false
                    },
                    ChainMember {
                        id: "b1_split3".into(),
                        only_if_previous_succeeded: true
                    },
                ]
            }]
        );
        let ConversationItem::Assistant(a) = &items[0] else {
            panic!()
        };
        // The description rides on every call; the provider fields only on the first.
        let second: serde_json::Value = serde_json::from_str(&a.tool_calls[2].arguments).unwrap();
        assert_eq!(second["description"], "build");
        assert!(!a.tool_calls[1].vendor.is_empty());
        assert!(a.tool_calls[2].vendor.is_empty());
    }

    #[test]
    fn background_single_and_unsplittable_calls_stay_whole() {
        for args in [
            serde_json::json!({"command": "a; b", "is_background": true}),
            serde_json::json!({"command": "a; b", "is_background": "true"}),
            serde_json::json!({"command": "cargo test | tail -5"}),
            serde_json::json!({"command": "X=1; echo $X"}),
            serde_json::json!({"cmd": "a; b"}),
        ] {
            let mut items = vec![assistant(vec![call(
                "b1",
                "run_terminal_cmd",
                args.clone(),
            )])];
            assert!(
                split_bash_calls(&mut items, |_| true, &KEYS).is_empty(),
                "{args}"
            );
            let ConversationItem::Assistant(a) = &items[0] else {
                panic!()
            };
            assert_eq!(a.tool_calls.len(), 1);
        }
        // Another tool's `command` argument is not a shell command.
        let mut items = vec![assistant(vec![call(
            "m1",
            "mcp__x",
            serde_json::json!({"command": "a; b"}),
        )])];
        assert!(split_bash_calls(&mut items, |n| n == "run_terminal_cmd", &KEYS).is_empty());
    }

    #[test]
    fn renamed_argument_keys_are_honoured() {
        let keys = BashKeys {
            command: "cmd_x",
            is_background: "bg_x",
        };
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"cmd_x": "a; b"}),
        )])];
        assert_eq!(split_bash_calls(&mut items, |_| true, &keys).len(), 1);
    }

    fn tool(name: &str) -> Option<NativeTool> {
        Some(NativeTool {
            name: name.to_string(),
            key: Box::new(|canonical| canonical.to_string()),
        })
    }

    fn tools() -> NativeTools {
        NativeTools {
            nav: tool("code_nav"),
            read: tool("read_file"),
        }
    }

    #[test]
    fn a_shell_command_that_only_prints_a_file_becomes_a_read() {
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"command": "cd crates; sed -n '590,820p' a/mod.rs; echo ----; cat b.rs; wc -l b.rs"}),
        )])];
        let is_bash = |name: &str| name == "shell";
        let chains = split_bash_calls(&mut items, is_bash, &KEYS);
        assert_eq!(
            convert_native_calls(&mut items, is_bash, &KEYS, &chains, &tools()),
            2
        );
        assert_eq!(
            calls(&items[0]),
            vec![
                (
                    "read_file".to_string(),
                    serde_json::json!({"target_file": "crates/a/mod.rs", "offset": 590, "limit": 231})
                ),
                (
                    "read_file".to_string(),
                    serde_json::json!({"target_file": "crates/b.rs"})
                ),
                (
                    "shell".to_string(),
                    serde_json::json!({"command": "cd crates; wc -l b.rs"})
                ),
            ]
        );
        // A session with no read tool of its own leaves the command in the shell.
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"command": "cat b.rs"}),
        )])];
        let no_read = NativeTools {
            nav: tool("code_nav"),
            read: None,
        };
        assert_eq!(
            convert_native_calls(&mut items, is_bash, &KEYS, &[], &no_read),
            0
        );
    }

    /// Each call as its tool name and its arguments.
    fn calls(item: &ConversationItem) -> Vec<(String, serde_json::Value)> {
        let ConversationItem::Assistant(a) = item else {
            panic!()
        };
        a.tool_calls
            .iter()
            .map(|c| (c.name.clone(), serde_json::from_str(&c.arguments).unwrap()))
            .collect()
    }

    #[test]
    fn a_shell_search_becomes_a_code_index_call() {
        let mut items = vec![assistant(vec![
            call(
                "b1",
                "shell",
                serde_json::json!({"command": "rg -n 'fn main' src | head -5"}),
            ),
            call("b2", "shell", serde_json::json!({"command": "cargo build"})),
            call("b3", "read_file", serde_json::json!({"command": "rg x"})),
        ])];
        let is_bash = |name: &str| name == "shell";
        let chains = split_bash_calls(&mut items, is_bash, &KEYS);
        assert_eq!(
            convert_native_calls(&mut items, is_bash, &KEYS, &chains, &tools()),
            1
        );
        let calls = calls(&items[0]);
        assert_eq!(calls[0].0, "code_nav");
        assert_eq!(
            calls[0].1,
            serde_json::json!({
                "action": "search",
                "query": "fn main",
                "scope": "src",
                "limit": 5,
                "from_command": "rg -n 'fn main' src | head -5",
            })
        );
        // The call keeps its id, so the row the pager drew for it takes the result.
        let ConversationItem::Assistant(a) = &items[0] else {
            panic!()
        };
        assert_eq!(a.tool_calls[0].id.as_ref(), "b1");
        assert_eq!(calls[1].0, "shell");
        // A tool that is not the shell is never read, whatever its arguments hold.
        assert_eq!(calls[2].0, "read_file");
    }

    #[test]
    fn the_members_of_a_split_chain_convert_one_by_one() {
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"command": "rg alpha; find . -name '*.rs'; cargo test"}),
        )])];
        let is_bash = |name: &str| name == "shell";
        let chains = split_bash_calls(&mut items, is_bash, &KEYS);
        assert_eq!(
            convert_native_calls(&mut items, is_bash, &KEYS, &chains, &tools()),
            2
        );
        let names: Vec<String> = calls(&items[0]).into_iter().map(|c| c.0).collect();
        assert_eq!(names, ["code_nav", "code_nav", "shell"]);
        assert_eq!(calls(&items[0])[1].1["action"], "files");
    }

    #[test]
    fn a_search_whose_exit_status_the_next_command_waits_for_stays_in_the_shell() {
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"command": "rg alpha src && cargo test; rg beta"}),
        )])];
        let is_bash = |name: &str| name == "shell";
        let chains = split_bash_calls(&mut items, is_bash, &KEYS);
        assert_eq!(
            convert_native_calls(&mut items, is_bash, &KEYS, &chains, &tools()),
            1
        );
        let names: Vec<String> = calls(&items[0]).into_iter().map(|c| c.0).collect();
        // `&&` asks the shell whether the first search matched. The last search has no follower.
        assert_eq!(names, ["shell", "shell", "code_nav"]);
    }

    #[test]
    fn a_background_search_and_renamed_keys() {
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"command": "rg alpha", "is_background": true}),
        )])];
        assert_eq!(
            convert_native_calls(&mut items, |_| true, &KEYS, &[], &tools()),
            0
        );
        let keys = BashKeys {
            command: "cmd_x",
            is_background: "bg_x",
        };
        let renamed = NativeTools {
            nav: Some(NativeTool {
                name: "nav_x".to_string(),
                key: Box::new(|canonical| format!("{canonical}_x")),
            }),
            read: None,
        };
        let mut items = vec![assistant(vec![call(
            "b1",
            "shell",
            serde_json::json!({"cmd_x": "fd -e rs"}),
        )])];
        assert_eq!(
            convert_native_calls(&mut items, |_| true, &keys, &[], &renamed),
            1
        );
        assert_eq!(
            calls(&items[0])[0],
            (
                "nav_x".to_string(),
                serde_json::json!({"action_x": "files", "query_x": "*.rs", "from_command_x": "fd -e rs"})
            )
        );
    }

    #[test]
    fn chain_steps_follow_shell_semantics() {
        use CallOutcome::*;
        assert_eq!(chain_step(Some(Succeeded), true), ChainStep::Run);
        assert_eq!(chain_step(Some(Failed), false), ChainStep::Run);
        assert!(matches!(
            chain_step(Some(Failed), true),
            ChainStep::Skip {
                outcome: Failed,
                ..
            }
        ));
        // A call that never reported (rejected, hook-denied) counts as failed.
        assert!(matches!(
            chain_step(None, true),
            ChainStep::Skip {
                outcome: Failed,
                ..
            }
        ));
        assert_eq!(chain_step(None, false), ChainStep::Run);
        // A backgrounded command stops the rest of the chain, `;` or `&&`.
        assert!(matches!(
            chain_step(Some(Backgrounded), false),
            ChainStep::Skip {
                outcome: Backgrounded,
                ..
            }
        ));
    }
}
