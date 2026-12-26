use std::time::Duration;

use crate::event::{MAX_HOOK_OUTPUT_REPLACEMENT_CHARS, clip_text};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    Ask {
        hook_name: String,
        reason: Option<String>,
    },
    Defer {
        hook_name: String,
    },
    Deny {
        hook_name: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDecision {
    Allow,
    Block { reason: String, hook_name: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopHookOutcome {
    pub block_reason: Option<String>,
    pub additional_context: Option<String>,
    pub force_stop: Option<StopOverride>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopOverride {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacementKind {
    Builtin,
    Mcp,
}

impl ReplacementKind {
    pub fn wire_field(self) -> &'static str {
        match self {
            Self::Builtin => "updatedToolOutput",
            Self::Mcp => "updatedMCPToolOutput",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputReplacement {
    pub kind: ReplacementKind,
    pub hook_name: String,
    pub value: serde_json::Value,
}

impl OutputReplacement {
    pub fn wire_field(&self) -> &'static str {
        self.kind.wire_field()
    }

    /// A structured value stays structured while its JSON fits in `MAX_HOOK_OUTPUT_REPLACEMENT_CHARS`.
    /// A client can still unpack that value.
    pub fn mcp_output(self) -> serde_json::Value {
        let text = match self.value {
            serde_json::Value::String(text) => text,
            structured => {
                let text = structured.to_string();
                if text.chars().count() <= MAX_HOOK_OUTPUT_REPLACEMENT_CHARS {
                    return structured;
                }
                text
            }
        };
        serde_json::Value::String(clip_text(&text, MAX_HOOK_OUTPUT_REPLACEMENT_CHARS))
    }

    /// The text a model reads in place of an MCP tool's output: the text form of [`Self::mcp_output`].
    pub fn mcp_output_text(self) -> String {
        let text = match self.value {
            serde_json::Value::String(text) => text,
            structured => structured.to_string(),
        };
        clip_text(&text, MAX_HOOK_OUTPUT_REPLACEMENT_CHARS)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PostToolUseHookOutcome {
    pub block_reason: Option<String>,
    pub additional_context: Option<String>,
    pub output_replacement: Option<OutputReplacement>,
}

impl PostToolUseHookOutcome {
    pub fn is_empty(&self) -> bool {
        self.block_reason.is_none()
            && self.additional_context.is_none()
            && self.output_replacement.is_none()
    }
}

impl StopHookOutcome {
    pub fn is_empty(&self) -> bool {
        self.block_reason.is_none()
            && self.additional_context.is_none()
            && self.force_stop.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct HttpInfo {
    pub expanded_url: String,
    pub source_url: Option<String>,
    pub status: Option<u16>,
    pub response_preview: Option<String>,
}

/// What a person needs to find the hook behind a failed run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunSource {
    /// The command or URL as written in the config. SECURITY: never the expanded form, which can hold a secret.
    pub handler: Option<String>,
    pub file: Option<std::path::PathBuf>,
    /// The position in `file`, for example `pre_tool_use[0].hooks[1]`.
    pub entry: Option<String>,
    pub matcher: Option<String>,
}

impl HookRunSource {
    pub fn of(spec: &crate::config::HookSpec) -> Box<Self> {
        Box::new(Self {
            handler: spec.command_raw.clone().or_else(|| spec.url_raw.clone()),
            file: spec.source_file.clone(),
            entry: crate::config::hook_entry(&spec.name).map(str::to_string),
            matcher: spec.configured_matcher.clone(),
        })
    }
}

#[derive(Debug)]
pub enum HookRunResult {
    Success {
        hook_name: String,
        elapsed: Duration,
        http_info: Option<HttpInfo>,
        system_message: Option<String>,
    },
    Skipped {
        hook_name: String,
    },
    Blocked {
        hook_name: String,
        detail: String,
        elapsed: Duration,
        http_info: Option<HttpInfo>,
        system_message: Option<String>,
    },
    Failed {
        hook_name: String,
        /// `None` for a client hook, which has no config entry.
        source: Option<Box<HookRunSource>>,
        /// The first line is the reason. The lines after it are the hook's own output.
        error: String,
        elapsed: Duration,
        http_info: Option<HttpInfo>,
        system_message: Option<String>,
    },
}
