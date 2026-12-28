//! Default settings catalog: every user-tunable preference registered in the settings modal.
//!
//! Defaults come from `UiConfig::default()` for SHELL/SHARED settings.
//! The `defaults_match_ui_config_default` test enforces this.

use super::registry::{
    DynamicEnumSource, EnumChoice, SettingCategory, SettingKind, SettingMeta, SettingOwner,
    StringValidator,
};
use crate::appearance::ScrollMode;
use crate::appearance::TextSelection;
use crate::appearance::permission_cursor::DefaultSelectedPermission;
use crate::notifications::KeepAwake;

use xai_grok_shell::agent::config::{Feature, UiConfig};
use xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED;
use xai_grok_tools::implementations::grok_build::ask_user_question;

// Int bounds for `max_thoughts_width`. `pub(crate)` so the dispatcher's clamp and the shell helper's defensive
// clamp share these bounds.
pub(crate) const MAX_THOUGHTS_WIDTH_MIN: i64 = 40;
pub(crate) const MAX_THOUGHTS_WIDTH_MAX: i64 = 500;

/// Registry key for `max_thoughts_width`; it is shared between the registry definition and the live-wrap-preview gate in the int stepper.
pub(crate) const MAX_THOUGHTS_WIDTH_KEY: &str = "max_thoughts_width";

// Int bounds for the output-rate floor.
const U32_FIELD_MAX: i64 = u32::MAX as i64;
pub(crate) const OUTPUT_RATE_MAX_RETRIES_MIN: i64 = -1;
pub(crate) const MIN_OUTPUT_TOKENS_PER_SEC_MIN: i64 = 0;
pub(crate) const MIN_OUTPUT_TOKENS_PER_SEC_MAX: i64 = U32_FIELD_MAX;
pub(crate) const OUTPUT_RATE_SUSTAINED_SECS_MIN: i64 =
    xai_grok_sampling_types::OutputRateFloorPolicy::MIN_SUSTAINED_SECS as i64;
pub(crate) const OUTPUT_RATE_SUSTAINED_SECS_MAX: i64 = U32_FIELD_MAX;
pub(crate) const OUTPUT_RATE_WINDOW_SECS_MIN: i64 =
    xai_grok_sampling_types::OutputRateFloorPolicy::MIN_WINDOW_SECS as i64;
pub(crate) const OUTPUT_RATE_WINDOW_SECS_MAX: i64 = U32_FIELD_MAX;
pub(crate) const OUTPUT_RATE_MAX_RETRIES_MAX: i64 = U32_FIELD_MAX - 1;
pub(crate) const TTFT_TIMEOUT_SECS_MIN: i64 = 0;
pub(crate) const TTFT_TIMEOUT_SECS_MAX: i64 = U32_FIELD_MAX;

// Int bounds for the thinking-summary history window and count floor.
pub(crate) const THINKING_SUMMARY_HISTORY_WINDOW_SECS_MIN: i64 = 0;
pub(crate) const THINKING_SUMMARY_HISTORY_WINDOW_SECS_MAX: i64 = U32_FIELD_MAX;
pub(crate) const THINKING_SUMMARY_HISTORY_MIN_COUNT_MIN: i64 = 0;
pub(crate) const THINKING_SUMMARY_HISTORY_MIN_COUNT_MAX: i64 = U32_FIELD_MAX;

/// The rows of the "Slow output" sub-screen: how slow output is detected and
/// what is done about it.
pub(crate) const OUTPUT_RATE_FLOOR_CHILDREN: &[&str] = &[
    "min_output_tokens_per_sec",
    "output_rate_sustained_secs",
    "output_rate_window_secs",
    "output_rate_max_retries",
    "ttft_timeout_secs",
];

/// The rows of the "Memory" sub-screen: recall and its embedding model.
pub(crate) const MEMORY_CHILDREN: &[&str] = &["memory.embedding.model"];

// ---------------------------------------------------------------------------
// Theme choice catalogs.
//
// Canonical names MUST match `ThemeKind::display_name()`. Shared; auto-*
// sub-pickers drop "auto" to avoid circular reference. Bounded by
// `MAX_PICKER_CHOICES`.
// ---------------------------------------------------------------------------

/// Full theme catalog including the "auto" meta-variant; only `theme` uses it.
const THEME_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "auto",
        display: "Auto",
        description: "Follow system dark/light appearance.",
    },
    EnumChoice {
        canonical: "groknight",
        display: "Grok Night",
        description: "Neutral dark with magenta accent.",
    },
    EnumChoice {
        canonical: "grokday",
        display: "Grok Day",
        description: "Light theme for bright environments.",
    },
    EnumChoice {
        canonical: "tokyonight",
        display: "Tokyo Night",
        description: "Dark + blue-tinted; needs truecolor.",
    },
    // The display name is ASCII "Rose Pine Moon" (not "Rosé") for cross-terminal compatibility
    EnumChoice {
        canonical: "rosepine-moon",
        display: "Rose Pine Moon",
        description: "Muted dark with mauve accents; needs truecolor.",
    },
    EnumChoice {
        canonical: "oscura-midnight",
        display: "Oscura Midnight",
        description: "Deep dark with warm accents; needs truecolor.",
    },
    EnumChoice {
        canonical: "terminal",
        display: "Terminal",
        description: "Terminal's own background and text colors.",
    },
];

// Permission-mode catalog. Persisted values map onto runtime flags: "always-approve" ↔ yolo_mode = true
// (auto-approve all). `supports_preview: false` because the row sets the mode of a later session, so there is
// nothing to preview.

// Choice order runs safe to unsafe: Default, Ask, Auto, Always approve
// "Always approve" at the end creates a speed bump against accidental selection
const PERMISSION_MODE_CHOICES: &[EnumChoice] = &[
    // "default" is the agent's default behavior: the same as "ask" at runtime, but distinct on disk and in the modal indicator
    EnumChoice {
        canonical: "default",
        display: "Default",
        description: "Use the agent's default permission behavior (currently equivalent to Ask).",
    },
    EnumChoice {
        canonical: "ask",
        display: "Ask",
        description: "Prompt for permission before tool actions.",
    },
    EnumChoice {
        canonical: "auto",
        display: "Auto-review",
        description: "LLM classifier approves safe tools; dangerous actions may still prompt or deny.",
    },
    EnumChoice {
        canonical: "always-approve",
        display: "Always approve",
        description: "Auto-approve every tool action. Skips ALL permission prompts.",
    },
];

// Default-selected-permission catalog. `always_allow_all_sessions` (the effective default) lands the cursor on the
// "Always allow on all sessions" (enable-always-approve) row. `supports_preview: false` because permission prompts
// aren't open in the modal background, so there is nothing to live-preview.

// Order matches the live permission prompt rendering (YOLO, always-allow, allow-once, reject) so the picker mirrors the real prompt
// Canonicals and display labels come from `DefaultSelectedPermission`, the single source of truth
// This table therefore can never drift from the parser, the dispatch toast, or the cursor logic
const DEFAULT_SELECTED_PERMISSION_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: DefaultSelectedPermission::AlwaysAllowAllSessions.as_canonical(),
        display: DefaultSelectedPermission::AlwaysAllowAllSessions.display(),
        description: "",
    },
    EnumChoice {
        canonical: DefaultSelectedPermission::AllowCommandAlways.as_canonical(),
        display: DefaultSelectedPermission::AllowCommandAlways.display(),
        description: "",
    },
    EnumChoice {
        canonical: DefaultSelectedPermission::AllowOnce.as_canonical(),
        display: DefaultSelectedPermission::AllowOnce.display(),
        description: "",
    },
    EnumChoice {
        canonical: DefaultSelectedPermission::Reject.as_canonical(),
        display: DefaultSelectedPermission::Reject.display(),
        description: "",
    },
];

// Mid-turn follow-up routing. SHARED-owned, persisted to `[ui].follow_up_behavior`.
// Canonicals match `FollowUpBehavior::as_canonical`
const FOLLOW_UP_BEHAVIOR_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "queue",
        display: "Queue",
        description: "Hold follow-ups until the turn finishes or blocks on a wait.",
    },
    EnumChoice {
        canonical: "steer",
        display: "Steer",
        description: "Inject follow-ups mid-turn at the next tool or model step.",
    },
];

// Canonicals match `RequestPriority::as_canonical`.
const REQUEST_PRIORITY_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "auto",
        display: "Auto",
        description: "Ask for nothing. The provider's or project's own default applies.",
    },
    EnumChoice {
        canonical: "flex",
        display: "Flex",
        description: "Cheaper, served after other requests. The provider may be out of capacity.",
    },
    EnumChoice {
        canonical: "standard",
        display: "Standard",
        description: "The normal tier, also where the project default is another one.",
    },
    EnumChoice {
        canonical: "priority",
        display: "Priority",
        description: "Ask to be served ahead of standard requests, at a higher price. No guarantee of speed.",
    },
    EnumChoice {
        canonical: "ultrafast",
        display: "Ultrafast",
        description: "OpenRouter's top tier. Falls back to priority where a provider refuses it.",
    },
];

// Mermaid-rendering catalog. SHELL-owned: persisted to `[ui].render_mermaid`. A pager-side process-wide cache
// mirror (`appearance::cache::*_render_mermaid`) serves the render hot path. Canonicals match
// `RenderMermaid::as_canonical`.

const RENDER_MERMAID_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "auto",
        display: "Auto",
        description: "Show diagrams with a clickable row to open/copy the rendered image.",
    },
    EnumChoice {
        canonical: "on",
        display: "On",
        description: "Same as auto: always show the clickable affordance row.",
    },
    EnumChoice {
        canonical: "off",
        display: "Off",
        description: "Always show the raw Mermaid source as a code block.",
    },
];

// Canonicals match `ModelInputDisplay::as_canonical`.
const MODEL_INPUT_DISPLAY_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "hidden",
        display: "Hidden",
        description: "Do not show these messages.",
    },
    EnumChoice {
        canonical: "collapsed",
        display: "Collapsed",
        description: "Show one header row. Open it to read the message.",
    },
    EnumChoice {
        canonical: "expanded",
        display: "Expanded",
        description: "Show the header and the whole message.",
    },
];

// Canonicals match `CopyFormat::as_canonical`.
const COPY_FORMAT_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "markdown",
        display: "Markdown",
        description: "Copy the Markdown source of the selection.",
    },
    EnumChoice {
        canonical: "text",
        display: "Plain text",
        description: "Copy the text as drawn.",
    },
];

// Scroll-input catalog. SHELL-owned, persisted to `[ui].scroll_mode`.
// Canonical strings match `ScrollMode::as_canonical` (pinned by test).
const SCROLL_MODE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: ScrollMode::Auto.as_canonical(),
        display: "Auto-detect",
        description: "Detect wheel vs trackpad per gesture from event timing. Default.",
    },
    EnumChoice {
        canonical: ScrollMode::Wheel.as_canonical(),
        display: "Mouse wheel",
        description: "Always treat scrolling as wheel notches (fixed lines per tick).",
    },
    EnumChoice {
        canonical: ScrollMode::Trackpad.as_canonical(),
        display: "Trackpad",
        description: "Always treat scrolling as a trackpad (fractional accumulation).",
    },
];

const TEXT_SELECTION_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: TextSelection::Flash.as_canonical(),
        display: "Flash after copy",
        description: "Brief highlight on mouse-up, then clear. Double-click toggles fold. Default.",
    },
    EnumChoice {
        canonical: TextSelection::Hold.as_canonical(),
        display: "Hold until dismissed",
        description: "Keep the selection visible until Esc, click, or scroll. Double-click toggles fold.",
    },
    EnumChoice {
        canonical: TextSelection::WordSelect.as_canonical(),
        display: "Word select (terminal-like)",
        description: "Double-click selects & copies a word, triple-click a paragraph; selection stays until dismissed.",
    },
];

// Keep-awake catalog. PAGER-owned, persisted to `[ui.notifications].keep_awake`.
const KEEP_AWAKE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: KeepAwake::Never.as_canonical(),
        display: "Never",
        description: "Let the system idle-sleep as usual.",
    },
    EnumChoice {
        canonical: KeepAwake::WhileRunning.as_canonical(),
        display: "While running",
        description: "While a turn, goal, background task, subagent or workflow runs. Default.",
    },
    EnumChoice {
        canonical: KeepAwake::Always.as_canonical(),
        display: "Always",
        description: "For as long as grok is open.",
    },
];

/// The settings-modal label of a keep-awake mode.
pub(crate) fn keep_awake_display(mode: KeepAwake) -> &'static str {
    KEEP_AWAKE_CHOICES
        .iter()
        .find(|choice| choice.canonical == mode.as_canonical())
        .map_or(mode.as_canonical(), |choice| choice.display)
}

// Hunk-tracker-mode catalog. SHELL-owned, persisted to `[ui].hunk_tracker_mode`.
// `disabled` is accepted as an alias for `off` at parse time but not shown as a choice
const HUNK_TRACKER_MODE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "agent_only",
        display: "Agent only",
        description: "Track only files the agent edits.",
    },
    EnumChoice {
        canonical: "all_dirty",
        display: "All dirty",
        description: "Track every git-dirty file, including external edits.",
    },
    EnumChoice {
        canonical: "off",
        display: "Off",
        description: "Disable hunk tracking entirely (default). Also disables LOC tracking.",
    },
];

// Voice-capture-mode catalog. Alacritty 0.14 and earlier negotiates the protocol yet never reports releases, so
// hold stays hidden there.
const VOICE_CAPTURE_MODE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "toggle",
        display: "Toggle",
        description: "Ctrl+Space / F8 starts dictation; press again (or Esc/Enter) to stop.",
    },
    EnumChoice {
        canonical: "hold",
        display: "Hold to talk",
        description: "Hold Ctrl+Space / F8 to record, release to stop. Needs a Kitty-protocol terminal.",
    },
];

// Voice STT language choices for the settings modal. Concrete codes must match `xai_grok_voice::STT_LANGUAGES`,
// the official Grok STT catalog. `auto` is client-only; the voice crate resolves it to a concrete code before the
// STT handshake.
pub(crate) const VOICE_STT_LANGUAGE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "en",
        display: "English",
        description: "",
    },
    EnumChoice {
        canonical: "auto",
        display: "System",
        description: "Use the system locale when it is a supported STT language; otherwise English.",
    },
    EnumChoice {
        canonical: "ar",
        display: "Arabic",
        description: "",
    },
    EnumChoice {
        canonical: "cs",
        display: "Czech",
        description: "",
    },
    EnumChoice {
        canonical: "da",
        display: "Danish",
        description: "",
    },
    EnumChoice {
        canonical: "nl",
        display: "Dutch",
        description: "",
    },
    EnumChoice {
        canonical: "fil",
        display: "Filipino",
        description: "",
    },
    EnumChoice {
        canonical: "fr",
        display: "French",
        description: "",
    },
    EnumChoice {
        canonical: "de",
        display: "German",
        description: "",
    },
    EnumChoice {
        canonical: "hi",
        display: "Hindi",
        description: "",
    },
    EnumChoice {
        canonical: "id",
        display: "Indonesian",
        description: "",
    },
    EnumChoice {
        canonical: "it",
        display: "Italian",
        description: "",
    },
    EnumChoice {
        canonical: "ja",
        display: "Japanese",
        description: "",
    },
    EnumChoice {
        canonical: "ko",
        display: "Korean",
        description: "",
    },
    EnumChoice {
        canonical: "mk",
        display: "Macedonian",
        description: "",
    },
    EnumChoice {
        canonical: "ms",
        display: "Malay",
        description: "",
    },
    EnumChoice {
        canonical: "fa",
        display: "Persian",
        description: "",
    },
    EnumChoice {
        canonical: "pl",
        display: "Polish",
        description: "",
    },
    EnumChoice {
        canonical: "pt",
        display: "Portuguese",
        description: "",
    },
    EnumChoice {
        canonical: "ro",
        display: "Romanian",
        description: "",
    },
    EnumChoice {
        canonical: "ru",
        display: "Russian",
        description: "",
    },
    EnumChoice {
        canonical: "es",
        display: "Spanish",
        description: "",
    },
    EnumChoice {
        canonical: "sv",
        display: "Swedish",
        description: "",
    },
    EnumChoice {
        canonical: "th",
        display: "Thai",
        description: "",
    },
    EnumChoice {
        canonical: "tr",
        display: "Turkish",
        description: "",
    },
    EnumChoice {
        canonical: "vi",
        display: "Vietnamese",
        description: "",
    },
];

/// Concrete-only theme catalog (excludes "auto"), used by both `auto_dark_theme` and `auto_light_theme`.
/// There is no dark/light filtering: the user can pair any theme with any system-appearance bucket.
const CONCRETE_THEME_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "groknight",
        display: "Grok Night",
        description: "Neutral dark with magenta accent.",
    },
    EnumChoice {
        canonical: "grokday",
        display: "Grok Day",
        description: "Light theme for bright environments.",
    },
    EnumChoice {
        canonical: "tokyonight",
        display: "Tokyo Night",
        description: "Dark + blue-tinted; needs truecolor.",
    },
    EnumChoice {
        canonical: "rosepine-moon",
        display: "Rose Pine Moon",
        description: "Muted dark with mauve accents; needs truecolor.",
    },
    EnumChoice {
        canonical: "oscura-midnight",
        display: "Oscura Midnight",
        description: "Deep dark with warm accents; needs truecolor.",
    },
    EnumChoice {
        canonical: "terminal",
        display: "Terminal",
        description: "Terminal's own background and text colors.",
    },
];

/// Child settings shown inside the "Show contextual hints" group sub-sheet. Keys match the `[ui.contextual_hints]`
/// serde fields. The namespace keeps them globally unique.
const CONTEXTUAL_HINTS_CHILDREN: &[&str] = &[
    "contextual_hints.undo",
    "contextual_hints.plan_mode",
    "contextual_hints.image_input",
    "contextual_hints.send_now",
    "contextual_hints.small_screen",
    "contextual_hints.word_select",
    "contextual_hints.export_copy",
    "contextual_hints.ssh_wrap",
];

/// Build the catalog; called once at process start via `SettingsRegistry::defaults()`.
pub fn default_settings() -> Vec<SettingMeta> {
    default_settings_with_subagent_rows(crate::settings::subagent_models::rows())
}

/// The catalog for an explicit subagent type list. `default_settings` passes
/// the discovered types; tests pass a seeded list so a discovered agent type
/// is exercised without touching the developer's home directory.
pub(crate) fn default_settings_with_subagent_rows(
    subagent_rows: &[crate::settings::subagent_models::SubagentModelRow],
) -> Vec<SettingMeta> {
    // The shell schema defaults are the registry's source of truth
    let ui_default = UiConfig::default();

    vec![
        SettingMeta {
            key: "compact_mode",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Compact mode",
            description: "Reduce padding around messages for more content density. \
                          Auto-enabled while the terminal is 20 rows or shorter.",
            keywords: &[
                "compact", "density", "padding", "tight", "small", "screen", "auto",
            ],
            kind: SettingKind::Bool {
                default: ui_default.compact_mode,
            },
        },
        SettingMeta {
            key: "show_timestamps",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Show timestamps",
            description: "Show clock time next to user messages and agent responses.",
            keywords: &["timestamps", "time", "clock", "date"],
            kind: SettingKind::Bool {
                // `Option<bool>`: `None` is treated as `true`
                default: ui_default.show_timestamps.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "show_timeline",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Timeline sidebar",
            description: "Per-turn tick rail in place of the scrollbar: hover previews a turn, click jumps to it.",
            keywords: &["timeline", "sidebar", "ticks", "turns", "navigator", "rail"],
            kind: SettingKind::Bool {
                // Single source: UiConfig::SHOW_TIMELINE_DEFAULT (opt-in).
                default: ui_default.show_timeline_enabled(),
            },
        },
        SettingMeta {
            key: "dashboard_preview",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Dashboard preview",
            description: "Show the selected session's preview and reply panel in the dashboard. \
                          Turn off to give the session list more space. Open a session to reply \
                          or answer permissions when the preview is off.",
            keywords: &["dashboard", "peek", "preview", "prompt", "reply", "panel"],
            kind: SettingKind::Bool {
                default: ui_default.dashboard_preview_enabled(),
            },
        },
        SettingMeta {
            key: "page_flip_on_send",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Snap prompt to top on send",
            description: "When you send a prompt, scroll it to the top of the screen so the \
                          response starts on a fresh page (default). Turn off to leave the scroll \
                          position unchanged when you send.",
            keywords: &[
                "page", "flip", "send", "prompt", "scroll", "top", "jump", "auto", "snap",
            ],
            kind: SettingKind::Bool {
                default: ui_default.page_flip_on_send_enabled(),
            },
        },
        SettingMeta {
            key: "combine_queued_prompts",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shared,
            label: "Combine queued prompts",
            description: "Merge consecutive plain follow-ups into one model turn \
                          (TUI shows one bubble each). Stops at bash, slash commands, \
                          cron, expanded skills, image follow-ups, or a row under edit. \
                          Default off; applies on local drain and shell promote.",
            keywords: &["queue", "combine", "batch", "follow-up", "merge", "pending"],
            kind: SettingKind::Bool {
                default: ui_default.combine_queued_prompts.unwrap_or(false),
            },
        },
        SettingMeta {
            key: "follow_up_behavior",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shared,
            label: "Follow-up behavior",
            description: "What to do with messages you send while a turn is \
                          running. Queue waits for the turn to finish or to \
                          block on a wait for a task; Steer \
                          injects them mid-turn at the next tool batch or \
                          model step. Default: Queue.",
            keywords: &[
                "queue",
                "steer",
                "interject",
                "follow-up",
                "followup",
                "send",
                "immediate",
            ],
            kind: SettingKind::Enum {
                default: ui_default.follow_up_behavior(),
                choices: FOLLOW_UP_BEHAVIOR_CHOICES,
                supports_preview: false,
            },
        },
        SettingMeta {
            key: "confirm_before_rewind",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shared,
            label: "Confirm before rewind",
            description: "Ask before rewinding conversation history. Turn off to rewind \
                          immediately when you pick a turn.",
            keywords: &["rewind", "confirm", "undo", "history", "ask", "prompt"],
            kind: SettingKind::Bool {
                default: ui_default.confirm_before_rewind_enabled(),
            },
        },
        // PAGER-owned: applied live to the sleep inhibitor, persisted to `[ui.notifications].keep_awake`
        SettingMeta {
            key: "keep_awake",
            category: SettingCategory::Agent,
            owner: SettingOwner::Pager,
            label: "Keep system awake",
            description: "Stop the system from idle-sleeping: never, while work runs \
                          (a turn, goal, background task, subagent or workflow), or \
                          always while grok is open. Uses caffeinate on macOS and \
                          systemd-inhibit on Linux.",
            keywords: &[
                "sleep",
                "awake",
                "caffeinate",
                "idle",
                "suspend",
                "inhibit",
                "power",
                "battery",
            ],
            kind: SettingKind::Enum {
                default: KeepAwake::WhileRunning.as_canonical(),
                choices: KEEP_AWAKE_CHOICES,
                supports_preview: false,
            },
        },
        SettingMeta {
            key: "stop_gate_unfinished_todos",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Stop gate for unfinished todos",
            description: "The model cannot end its turn while the todo list still has \
                          unfinished items: like a stop hook, it is sent back to finish or \
                          close them, and only after repeated attempts does it stop anyway \
                          (the same continuation budget stop hooks use). Turn off to let \
                          the model stop freely.",
            keywords: &[
                "stop",
                "todo",
                "todos",
                "gate",
                "unfinished",
                "interrupt",
                "esc",
                "cancel",
                "latch",
            ],
            kind: SettingKind::Bool {
                default: ui_default.stop_gate_unfinished_todos_enabled(),
            },
        },
        SettingMeta {
            key: "stop_gate_ci_failing",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Stop gate for failing CI",
            description: "The model cannot end its turn while the branch it pushed has a \
                          failing CI run: it is sent back to read the failing logs and fix \
                          them, and only after repeated attempts does it stop anyway (the \
                          same continuation budget stop hooks use). A branch that is green, \
                          still running, or has no runs never blocks. Turn off to let the \
                          model stop on red.",
            keywords: &[
                "stop",
                "ci",
                "gate",
                "failing",
                "red",
                "github",
                "actions",
                "build",
            ],
            kind: SettingKind::Bool {
                default: ui_default.stop_gate_ci_failing_enabled(),
            },
        },
        SettingMeta {
            key: "required_answer",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Required answer",
            description: "When you ask a question while the model works, every tool call \
                          fails until the model replies to you in text. The reply does not \
                          end the turn: the model goes back to the work. A question is a \
                          sentence that ends with ?, or with / typed for ?. Turn off to let \
                          the model answer when it gets to it.",
            keywords: &[
                "question",
                "answer",
                "reply",
                "ignore",
                "ignored",
                "interrupt",
                "mid-turn",
                "tool",
                "block",
            ],
            kind: SettingKind::Bool {
                default: ui_default.required_answer_enabled(),
            },
        },
        SettingMeta {
            key: "todo_structure",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Structured todos",
            description: "The model needs a todo item in progress before any call that \
                          changes something. Calls that only read still run. While a \
                          top-level todo item is not in progress, a call that would wait \
                          moves to the background, and the model is told to start that item \
                          with a subagent or to put it under the item it waits for. An item \
                          that depends on another is drawn indented under it. Turn off to \
                          remove both rules. The GROK_TODO_STRUCTURE environment variable \
                          wins over this row.",
            keywords: &[
                "todo",
                "todos",
                "structure",
                "structured",
                "dependency",
                "dependencies",
                "in progress",
                "gate",
                "parallel",
                "subagent",
                "background",
                "wait",
                "block",
            ],
            kind: SettingKind::Bool {
                default: ui_default.todo_structure_enabled(),
            },
        },
        SettingMeta {
            key: "peer_messaging",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Peer messaging",
            description: "Sessions on this machine can write to each other, in any folder. \
                          The model sends a direct message with send_message, which wakes \
                          an idle session, and reads and writes a shared message board \
                          with the peers tool. A new post shows as a one-line notice. A \
                          sandboxed session and a subagent never join. Turn off to keep \
                          this session to itself.",
            keywords: &[
                "peer",
                "peers",
                "instance",
                "instances",
                "session",
                "message",
                "board",
                "post",
                "coordinate",
                "communicate",
                "dm",
            ],
            kind: SettingKind::Bool {
                default: ui_default.peer_messaging_enabled(),
            },
        },
        SettingMeta {
            key: "split_and_tee_commands",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Split and tee commands (experimental)",
            description: "A bash call that chains commands with ; or && runs as one tool \
                          call per command. Every stage of a piped command keeps its full \
                          output, and a trailing | tail runs as a view over it, so the model \
                          reads more of an output instead of running the command again. \
                          Local terminals only. A running session takes the change after \
                          its current turn.",
            keywords: &[
                "split",
                "tee",
                "pipe",
                "pipeline",
                "bash",
                "command",
                "tail",
                "head",
                "experimental",
            ],
            kind: SettingKind::Bool {
                default: ui_default.split_and_tee_commands_enabled(),
            },
        },
        // SHARED. `[ui].min_output_tokens_per_sec`, `Option<u32>` widened to `i64`.
        SettingMeta {
            key: "min_output_tokens_per_sec",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Minimum output tokens/sec",
            description: "Reissue a model call whose output rate stays under this many tokens \
                          per second for the grace period below. Some inference engines drop \
                          from 100+ tok/s to a crawl mid-response and never recover; a fresh \
                          request usually lands on a healthy one. The tokens/sec indicator \
                          turns amber near this floor and red under it. 0 turns the gate off. \
                          A model overrides it with `models.definitions.<id>.min_output_tokens_per_sec`.",
            keywords: &[
                "tokens",
                "rate",
                "speed",
                "slow",
                "stall",
                "vllm",
                "retry",
                "reissue",
                "throughput",
                "tok/s",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.min_output_tokens_per_sec_value()),
                min: MIN_OUTPUT_TOKENS_PER_SEC_MIN,
                max: MIN_OUTPUT_TOKENS_PER_SEC_MAX,
            },
        },
        // SHARED. `[ui].output_rate_sustained_secs`, `Option<u32>` widened to `i64`.
        SettingMeta {
            key: "output_rate_sustained_secs",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Slow-output grace period",
            description: "How long the output rate must stay under the floor above before a \
                          backup of the request starts beside the slow one. A shorter dip is \
                          a pause, not a collapsed engine.",
            keywords: &[
                "tokens",
                "rate",
                "slow",
                "grace",
                "sustained",
                "duration",
                "stall",
                "retry",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.output_rate_sustained_secs_value()),
                min: OUTPUT_RATE_SUSTAINED_SECS_MIN,
                max: OUTPUT_RATE_SUSTAINED_SECS_MAX,
            },
        },
        // SHARED. `[ui].output_rate_window_secs`, `Option<u32>` widened to `i64`.
        SettingMeta {
            key: "output_rate_window_secs",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Output-rate window",
            description: "How many seconds of output the tokens/sec rate is averaged over. \
                          A short window reacts fast and also reads a brief pause as a \
                          slowdown. A long window smooths pauses out and catches a real \
                          collapse later.",
            keywords: &[
                "tokens", "rate", "slow", "window", "average", "tok/s", "measure",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.output_rate_window_secs_value()),
                min: OUTPUT_RATE_WINDOW_SECS_MIN,
                max: OUTPUT_RATE_WINDOW_SECS_MAX,
            },
        },
        // SHARED. `[ui].output_rate_max_retries`, `Option<u32>` widened to `i64`.
        SettingMeta {
            key: "output_rate_max_retries",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Slow-output max retries",
            description: "How many backups one model call can start because its output \
                          stayed under the floor. The slow call keeps streaming, and the \
                          faster of the two is kept. When the budget is spent, the response \
                          is accepted at whatever rate it runs. 0 starts none, -1 never \
                          stops. This budget is separate from the one for network and \
                          server errors.",
            keywords: &[
                "tokens", "rate", "slow", "retry", "retries", "reissue", "backup", "hedge",
                "attempts", "budget", "tok/s",
            ],
            kind: SettingKind::Int {
                default: xai_grok_shell::util::config::output_rate_max_retries_to_setting(
                    ui_default.output_rate_max_retries_value(),
                ),
                min: OUTPUT_RATE_MAX_RETRIES_MIN,
                max: OUTPUT_RATE_MAX_RETRIES_MAX,
            },
        },
        // SHARED. `[ui].ttft_timeout_secs`, `Option<u32>` widened to `i64`.
        SettingMeta {
            key: "ttft_timeout_secs",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "First-token timeout",
            description: "Reissue a model call that has produced no output this many seconds \
                          after the request was sent. It uses the slow-output retries above. \
                          0 turns it off. A provider or model overrides it with \
                          `models.providers.<id>.ttft_timeout_secs` or \
                          `models.definitions.<id>.ttft_timeout_secs`.",
            keywords: &[
                "ttft", "first", "token", "timeout", "prefill", "queue", "slow", "stall",
                "retry", "reissue",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.ttft_timeout_secs_value()),
                min: TTFT_TIMEOUT_SECS_MIN,
                max: TTFT_TIMEOUT_SECS_MAX,
            },
        },
        // The sub-screen that holds every slow-output row above.
        SettingMeta {
            key: "output_rate_floor",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Slow output",
            description: "Detect a response whose tokens/sec collapses, and race a backup of it.",
            keywords: &[
                "tokens",
                "rate",
                "speed",
                "slow",
                "stall",
                "retry",
                "retries",
                "reissue",
                "throughput",
                "tok/s",
                "floor",
                "window",
                "grace",
            ],
            kind: SettingKind::Group {
                children: OUTPUT_RATE_FLOOR_CHILDREN,
            },
        },
        // SHARED. `[ui].request_priority` and `[ui].background_request_priority`.
        SettingMeta {
            key: "request_priority",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Request priority: main session",
            description: "The service tier your session asks the provider for. A provider \
                          that refuses it serves its default instead; /hops shows what was \
                          sent. A higher tier costs more, and a cost the provider does \
                          not report is estimated at standard rates.",
            keywords: &[
                "speed",
                "priority",
                "fast",
                "flex",
                "tier",
                "service_tier",
                "openrouter",
                "latency",
                "cheap",
                "nitro",
            ],
            kind: SettingKind::Enum {
                default: "auto",
                choices: REQUEST_PRIORITY_CHOICES,
                supports_preview: false,
            },
        },
        SettingMeta {
            key: "background_request_priority",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shared,
            label: "Request priority: background",
            description: "The service tier for subagents, and for helper calls that no turn \
                          waits for, such as naming a session. It does not follow the main \
                          session's row.",
            keywords: &[
                "speed",
                "priority",
                "fast",
                "flex",
                "tier",
                "service_tier",
                "openrouter",
                "background",
                "subagent",
                "cheap",
            ],
            kind: SettingKind::Enum {
                default: "auto",
                choices: REQUEST_PRIORITY_CHOICES,
                supports_preview: false,
            },
        },
        SettingMeta {
            key: "theme",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Theme",
            description: "Color theme for the pager UI.",
            keywords: &[
                "theme",
                "color",
                "colour",
                "palette",
                "appearance",
                "dark",
                "light",
            ],
            kind: SettingKind::Enum {
                // `Option<String>`: `None` resolves to "groknight"
                default: "groknight",
                choices: THEME_CHOICES,
                supports_preview: true,
            },
        },
        SettingMeta {
            key: "auto_dark_theme",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Auto dark theme",
            description: "Theme to use when the system is in dark mode (only with theme=auto).",
            keywords: &["auto", "dark", "theme", "system", "appearance", "night"],
            kind: SettingKind::Enum {
                // `Option<String>`: `None` falls back to "groknight"
                default: "groknight",
                choices: CONCRETE_THEME_CHOICES,
                supports_preview: true,
            },
        },
        SettingMeta {
            key: "auto_light_theme",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Auto light theme",
            description: "Theme to use when the system is in light mode (only with theme=auto).",
            keywords: &["auto", "light", "theme", "system", "appearance", "day"],
            kind: SettingKind::Enum {
                // `Option<String>`: `None` falls back to "grokday"
                default: "grokday",
                choices: CONCRETE_THEME_CHOICES,
                supports_preview: true,
            },
        },
        // SHELL-owned: persisted to `[ui].render_mermaid`, with a pager-side process-wide cache mirror (like `vim_mode`)
        // The default is pinned to "auto" by `defaults_match_ui_config_default`
        SettingMeta {
            key: "render_mermaid",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Render Mermaid diagrams",
            description: "How ```mermaid code blocks are shown: auto/on add a clickable row to \
                          open the rendered diagram; off shows the raw source.",
            keywords: &[
                "mermaid",
                "diagram",
                "diagrams",
                "render",
                "flowchart",
                "graph",
                "chart",
            ],
            kind: SettingKind::Enum {
                default: "auto",
                choices: RENDER_MERMAID_CHOICES,
                supports_preview: false,
            },
        },
        // Security-relevant: "always-approve" bypasses all permission prompts.
        SettingMeta {
            key: "permission_mode",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Default permission mode",
            description: "The mode a new session starts in. \
                          Shift+Tab or Ctrl+O changes the mode of the current session. \
                          Default uses the agent's built-in behavior; \
                          Ask prompts for each tool action; \
                          Auto-review uses an LLM classifier for risky tools; \
                          Always approve grants all permissions automatically.",
            keywords: &[
                "default",
                "permission",
                "approve",
                "yolo",
                "agent",
                "always",
                "ask",
                "auto",
                "review",
                "classifier",
                "tool",
                "danger",
            ],
            kind: SettingKind::Enum {
                default: "ask",
                choices: PERMISSION_MODE_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned `[ui].remember_tool_approvals`. It gates the per-tool "Always allow …" prompt options.
        SettingMeta {
            key: "remember_tool_approvals",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Remember tool approvals",
            description: "Show \"Always allow\" options in permission prompts so you can stop \
                          being re-asked about a specific command or tool. Applies in ask and \
                          Auto-review; Always-approve still skips all prompts.",
            keywords: &[
                "permission",
                "approve",
                "approval",
                "always",
                "allow",
                "remember",
                "tool",
                "command",
                "kubectl",
                "ask",
                "again",
                "whitelist",
            ],
            kind: SettingKind::Bool {
                // The const is shared with the resolver, so the modal shows the effective default when the user layer is unset
                default: xai_grok_shell::util::config::DEFAULT_REMEMBER_TOOL_APPROVALS,
            },
        },
        // PAGER-owned; default pinned by `defaults_match_pager_state`.
        SettingMeta {
            key: "multiline_mode",
            category: SettingCategory::Editor,
            owner: SettingOwner::Pager,
            label: "Multiline",
            description: "When on, Enter inserts a newline and Shift+Enter sends. Resets each session.",
            keywords: &["multiline", "newline", "input", "editor", "enter"],
            kind: SettingKind::Bool { default: false },
        },
        // SHELL-owned. It reads from `pager.current_model_name` (not `cfg.models.default`) so the modal reflects `/model` switches.
        // The empty-string default means "no opinion": the shell's resolution applies
        SettingMeta {
            key: "default_model",
            category: SettingCategory::Models,
            owner: SettingOwner::Shell,
            label: "Default model",
            description: "Model used for new sessions. Changing this also switches the active session. Pick `(no override)` to clear.",
            keywords: &["model", "default", "agent", "llm", "grok", "switch"],
            kind: SettingKind::DynamicEnum {
                default: "",
                source: DynamicEnumSource::ActiveModelCatalog,
                supports_preview: false,
            },
        },
        // SHELL-owned `[model."<id>"] context_window`, one value per model.
        SettingMeta {
            key: crate::settings::context_limits::CONTEXT_WINDOW_LIMIT_KEY,
            category: SettingCategory::Models,
            owner: SettingOwner::Shell,
            label: "Context window limit",
            description: "Cap the context window of a model, for example 350k on a 1M model. \
                          Auto-compaction and the context bar then use the cap. Pick a model, \
                          then type the limit. Leave it empty to use the window of the model.",
            keywords: &[
                "context",
                "window",
                "context window",
                "limit",
                "cap",
                "tokens",
                "ctx",
                "size",
                "compact",
                "compaction",
                "model",
            ],
            kind: SettingKind::ModelContextLimits,
        },
        // SHELL-owned `[features].subagent_model_inheritance`, a registry feature row rather than a `[ui]` key
        // The mode is part of the built agent, so the shell rebuilds the agent of a running session when no turn runs
        // Each `\n` starts a new line in the expanded detail (a Bool row never reaches the single-line sub-pane header)
        SettingMeta {
            key: "subagent_model_inheritance",
            category: SettingCategory::Models,
            owner: SettingOwner::Shell,
            label: "Stop Grok picking subagent models",
            description: "On: Grok cannot name a model when it starts a subagent. The subagent \
                          uses the model you set for its type, else the main agent's model.\n\
                          Off: Grok can name any model in your picker. It is told to do so only \
                          when you ask for one.",
            keywords: &[
                "choose",
                "select",
                "specify",
                "block",
                "subagent",
                "subagents",
                "subagent model",
                "same model",
                "model",
                "parent",
                "inherit",
                "inheritance",
                "picker",
                "argument",
                "task",
                "spawn",
                "xai",
                "features",
            ],
            kind: SettingKind::Bool {
                default: Feature::SubagentModelInheritance.default_enabled(),
            },
        },
        // SHARED. `u16` in UiConfig, widened to `i64` for registry.
        // Width changes apply on the next render frame.
        SettingMeta {
            key: MAX_THOUGHTS_WIDTH_KEY,
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Max thoughts width",
            description: "Column width budget for the agent's thoughts panel (40-500, default 120).",
            keywords: &[
                "thoughts",
                "width",
                "max",
                "thinking",
                "panel",
                "reasoning",
                "columns",
            ],
            kind: SettingKind::Int {
                default: ui_default.max_thoughts_width as i64,
                min: MAX_THOUGHTS_WIDTH_MIN,
                max: MAX_THOUGHTS_WIDTH_MAX,
            },
        },
        // SHELL-owned: `[ui].show_thinking_blocks` with a process-wide cache. Default ON.
        SettingMeta {
            key: "show_thinking_blocks",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Show thinking blocks",
            description: "Show agent thinking/reasoning blocks in the scrollback while streaming.",
            keywords: &[
                "thinking",
                "reasoning",
                "thoughts",
                "blocks",
                "show",
                "hide",
            ],
            kind: SettingKind::Bool {
                default: ui_default.show_thinking_blocks.unwrap_or(true),
            },
        },
        // SHELL-owned: `[ui].prompt_suggestions` with a process-wide cache. Default ON.
        // The `GROK_PROMPT_SUGGESTIONS` env var overrides at runtime.
        SettingMeta {
            key: "prompt_suggestions",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shell,
            label: "Prompt suggestions",
            description: "After each turn, predict your likely next prompt and show it as \
                          ghost text in the input (Tab to accept). Uses a small model call \
                          per turn.",
            keywords: &[
                "prompt",
                "suggestion",
                "suggestions",
                "autocomplete",
                "ghost",
                "tab",
                "predict",
                "next",
            ],
            kind: SettingKind::Bool {
                default: ui_default.prompt_suggestions.unwrap_or(true),
            },
        },
        // PAGER-owned, persisted to `scrollback.scroll.respect_manual_folds` in pager.json (NOT config.json)
        // The live value is the appearance config (`AppView::set_appearance` fans changes out to every agent)
        // The flag is read at use time, so no restart
        SettingMeta {
            key: "respect_manual_folds",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Pager,
            label: "Respect manual folds",
            description: "Keep manually folded blocks as-is while streaming and stop \
                          auto-scroll when expanding a block. Experimental.",
            keywords: &[
                "fold", "pin", "collapse", "expand", "thinking", "follow", "scroll",
            ],
            kind: SettingKind::Bool {
                default: crate::appearance::ScrollConfig::default().respect_manual_folds,
            },
        },
        // SHELL-owned: `[ui].group_tool_verbs` with a process-wide cache. Default ON.
        SettingMeta {
            key: "group_tool_verbs",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Group tool calls",
            description: "Fold consecutive read/search/list tool calls and subagent rows into \
                          one summary row; finished thoughts fold into the group too.",
            keywords: &[
                "group", "tool", "verbs", "fold", "collapse", "read", "search", "summary",
                "thinking", "subagent",
            ],
            kind: SettingKind::Bool {
                default: ui_default.group_tool_verbs.unwrap_or(true),
            },
        },
        // SHELL-owned: `[ui].collapsed_edit_blocks` with a process-wide cache
        // Default OFF (rollout flag; remote settings / managed config can enable).
        SettingMeta {
            key: "collapsed_edit_blocks",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Collapsed edit blocks",
            description: "Show edits as one-line +N/-M diffstat summaries and merge \
                          back-to-back edits to the same file into one block; expand a \
                          row to see the diffs.",
            keywords: &[
                "edit",
                "edits",
                "diff",
                "diffstat",
                "collapse",
                "collapsed",
                "summary",
                "expand",
                "one-line",
                "merge",
                "coalesce",
            ],
            kind: SettingKind::Bool {
                default: ui_default.collapsed_edit_blocks.unwrap_or(false),
            },
        },
        // SHARED: `[ui].thinking_summaries`.
        SettingMeta {
            key: "thinking_summaries",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Summarize thinking",
            description: "Under a collapsed thinking block, show a one-or-two-sentence \
                          summary of what the model worked out. Uses a model call per \
                          thinking block.",
            keywords: &[
                "thinking",
                "reasoning",
                "thought",
                "summary",
                "summarize",
                "collapsed",
            ],
            kind: SettingKind::Bool {
                default: ui_default.thinking_summaries_enabled(),
            },
        },
        // SHARED: `[ui].thinking_summary_history_window_secs`.
        SettingMeta {
            key: "thinking_summary_history_window_secs",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Thinking-summary lookback",
            description: "How far back, in seconds, a thinking block's summary may look \
                          for earlier summaries, to keep its direction and avoid \
                          repeating one. A 0 here and a 0 below leave the summary \
                          stateless.",
            keywords: &[
                "thinking",
                "reasoning",
                "summary",
                "summaries",
                "history",
                "lookback",
                "window",
                "direction",
                "repeat",
                "seconds",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.thinking_summary_history_window_secs_value()),
                min: THINKING_SUMMARY_HISTORY_WINDOW_SECS_MIN,
                max: THINKING_SUMMARY_HISTORY_WINDOW_SECS_MAX,
            },
        },
        // SHARED: `[ui].thinking_summary_history_min_count`.
        SettingMeta {
            key: "thinking_summary_history_min_count",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shared,
            label: "Thinking-summary minimum",
            description: "Always include this many of the most recent thinking \
                          summaries, even when they are older than the lookback \
                          window.",
            keywords: &[
                "thinking",
                "reasoning",
                "summary",
                "summaries",
                "history",
                "minimum",
                "count",
                "direction",
                "repeat",
            ],
            kind: SettingKind::Int {
                default: i64::from(ui_default.thinking_summary_history_min_count_value()),
                min: THINKING_SUMMARY_HISTORY_MIN_COUNT_MIN,
                max: THINKING_SUMMARY_HISTORY_MIN_COUNT_MAX,
            },
        },
        // SHELL-owned: persisted to `[ui].model_input_display`, with a pager-side cache mirror like `render_mermaid`.
        SettingMeta {
            key: "model_input_display",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Sent to the model",
            description: "How messages that grok sends to the model on its own show: \
                          hidden, collapsed to a header and a summary, or expanded.",
            keywords: &[
                "sent",
                "model",
                "input",
                "reminder",
                "stop gate",
                "directive",
                "injected",
                "hidden",
                "collapsed",
                "expanded",
            ],
            kind: SettingKind::Enum {
                default: "collapsed",
                choices: MODEL_INPUT_DISPLAY_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned: `[ui.display_refresh].auto_cadence_enabled`. The setter resolves the draw and scroll clocks again.
        SettingMeta {
            key: "display_refresh_auto_cadence",
            category: SettingCategory::Appearance,
            owner: SettingOwner::Shell,
            label: "Match display refresh rate",
            description: "On high-refresh displays, the TUI will stream/scroll faster \
                          to match the display. Off keeps the classic ~60 Hz cadence.",
            keywords: &[
                "display", "refresh", "rate", "hz", "cadence", "fps", "smooth", "scroll", "stream",
                "high", "120", "144",
            ],
            kind: SettingKind::Bool {
                // Nested Option: None inherits DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED.
                default: ui_default
                    .display_refresh
                    .auto_cadence_enabled
                    .unwrap_or(DISPLAY_REFRESH_DEFAULT_AUTO_CADENCE_ENABLED),
            },
        },
        // SHELL-owned, persisted to `ui.scroll_speed` in config.json.
        SettingMeta {
            key: "scroll_speed",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Scroll speed",
            description: "Mouse-wheel and trackpad scroll speed multiplier (1-100). Higher = faster.",
            keywords: &[
                "scroll", "speed", "mouse", "wheel", "trackpad", "fast", "slow",
            ],
            kind: SettingKind::Int {
                default: ui_default.scroll_speed.unwrap_or(50) as i64,
                min: 1,
                max: 100,
            },
        },
        // SHELL-owned `auto` | `wheel` | `trackpad` on `[ui].scroll_mode`.
        SettingMeta {
            key: "scroll_mode",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Scroll input",
            description: "Force wheel or trackpad scroll behavior when auto-detection \
                          misreads your device.",
            keywords: &[
                "scroll", "mode", "wheel", "trackpad", "mouse", "detect", "force", "input",
            ],
            kind: SettingKind::Enum {
                default: ui_default
                    .scroll_mode
                    .as_deref()
                    .and_then(ScrollMode::from_canonical)
                    .unwrap_or_default()
                    .as_canonical(),
                choices: SCROLL_MODE_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned, persisted to `[ui].scroll_lines`. One knob covers BOTH wheel and trackpad lines-per-tick.
        // The registered default 3 matches most terminal profiles
        // Until the user first commits a value, the per-terminal profile stays in charge (an unset cache means no override)
        SettingMeta {
            key: "scroll_lines",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Scroll lines",
            description: "Lines per scroll tick for both wheel and trackpad (1-10). \
                          Until set, each terminal's own profile applies.",
            keywords: &[
                "scroll", "lines", "tick", "notch", "wheel", "trackpad", "mouse",
            ],
            kind: SettingKind::Int {
                default: ui_default.scroll_lines.map(i64::from).unwrap_or(3),
                min: 1,
                max: 10,
            },
        },
        // SHELL-owned: `[ui].invert_scroll` with a process-wide cache. Default OFF.
        SettingMeta {
            key: "invert_scroll",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Invert scroll",
            description: "Reverse vertical scroll direction (natural scrolling).",
            keywords: &[
                "invert",
                "scroll",
                "natural",
                "direction",
                "reverse",
                "mouse",
                "trackpad",
            ],
            kind: SettingKind::Bool {
                default: ui_default.invert_scroll.unwrap_or(false),
            },
        },
        // SHELL-owned `flash` | `hold` | `word_select` on `[ui].keep_text_selection`. The compile-time default is `flash`.
        // The default can be set remotely via the `keep_text_selection_default` soft-default
        // That staged rollout applies at startup and is not reflected in this static default
        SettingMeta {
            key: "keep_text_selection",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Text selection",
            description: "How long in-app selection stays on screen and what double-click does (fold vs. select & copy a word). For your terminal or multiplexer's own selection, hold Shift while dragging (native copy).",
            keywords: &[
                "selection",
                "drag",
                "copy",
                "flash",
                "hold",
                "shift",
                "native",
                "mouse",
                "tmux",
                "double",
                "double-click",
                "word",
                "terminal",
            ],
            kind: SettingKind::Enum {
                default: TextSelection::Flash.as_canonical(),
                choices: TEXT_SELECTION_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned: persisted to `[ui].copy_format`, with a pager-side cache mirror.
        SettingMeta {
            key: "copy_format",
            category: SettingCategory::Mouse,
            owner: SettingOwner::Shell,
            label: "Copy format",
            description: "What a mouse selection copies from a rendered response: the Markdown source (tables, bold, code, links) or the plain text as drawn.",
            keywords: &[
                "copy",
                "selection",
                "markdown",
                "text",
                "clipboard",
                "table",
                "format",
            ],
            kind: SettingKind::Enum {
                default: "markdown",
                choices: COPY_FORMAT_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned, persisted to `ui.default_selected_permission` in config.json. Canonical
        // `always_allow_all_sessions` (the effective default) lands the first prompt's cursor on the enable-always-approve
        // row.
        SettingMeta {
            key: "default_selected_permission",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Default selected permission",
            description: "Which row the cursor preselects on permission prompts.",
            keywords: &[
                "permission",
                "approval",
                "cursor",
                "preselect",
                "default",
                "sticky",
                "last",
                "used",
                "yes",
                "no",
                "reject",
                "allow",
            ],
            kind: SettingKind::Enum {
                default: DefaultSelectedPermission::AlwaysAllowAllSessions.as_canonical(),
                choices: DEFAULT_SELECTED_PERMISSION_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned `[toolset.ask_user_question].timeout_enabled`.
        SettingMeta {
            key: "toolset.ask_user_question.timeout_enabled",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Ask-Question timeout",
            description: "When on, the ask_user_question tool will time out after a set period \
                          of time instead of infinitely blocking.",
            keywords: &[
                "ask",
                "question",
                "questionnaire",
                "timeout",
                "ask_user_question",
                "block",
                "wait",
                "forever",
                "tool",
            ],
            kind: SettingKind::Bool {
                default: ask_user_question::DEFAULT_ASK_USER_QUESTION_TIMEOUT_ENABLED,
            },
        },
        // SHELL-owned `[features].two_pass_compaction`, a registry feature row like `subagent_model_inheritance`.
        SettingMeta {
            key: "two_pass_compaction",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Two-pass compaction",
            description: "Summarizes the older part of the conversation in the background before the context fills, so compaction takes less time when it fires. Turn off to always compact the whole conversation in one request.",
            keywords: &[
                "compaction",
                "compact",
                "two-pass",
                "prefire",
                "summary",
                "context",
            ],
            kind: SettingKind::Bool {
                default: Feature::TwoPassCompaction.default_enabled(),
            },
        },
        // SHELL-owned `[features].compact_on_model_switch`. The config watcher reloads it into every running session.
        SettingMeta {
            key: "compact_on_model_switch",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Compact on model switch",
            description: "Compacts before the first request to a new model in two cases. One: the history holds signed (encrypted) thinking from another model. Two: the new model signs its thinking and the history holds any thinking from another model. A switch between models that sign no thinking keeps the full history. Off keeps the full history across every switch.",
            keywords: &[
                "compaction",
                "compact",
                "model",
                "switch",
                "summary",
                "context",
            ],
            kind: SettingKind::Bool {
                default: Feature::CompactOnModelSwitch.default_enabled(),
            },
        },
        // SHELL-owned `[features].session_recap`. The shell re-reads it on each recap request, so it applies live.
        SettingMeta {
            key: "session_recap",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Session recaps",
            description: "Writes a short \"where was I\" recap when you come back to the terminal, and enables `/recap`. Turn off to stop every recap.",
            keywords: &["recap", "where was i", "away", "resume", "summary", "return"],
            kind: SettingKind::Bool {
                default: Feature::SessionRecap.default_enabled(),
            },
        },
        // The memory row. Memory has no switch: this picks a model, and Automatic works.
        SettingMeta {
            key: "memory.embedding.model",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Embedding model",
            description: "Embedding model for meaning-based recall, picked from the models your providers list. Its provider gives the endpoint and the key, and the vector size is the model's own. Automatic takes a local runtime's model first.",
            keywords: &[
                "memory",
                "recall",
                "embedding",
                "model",
                "vector",
                "ollama",
                "endpoint",
                "provider",
                "dimensions",
                "size",
            ],
            kind: SettingKind::DynamicEnum {
                default: "",
                source: DynamicEnumSource::EmbeddingModels,
                supports_preview: false,
            },
            // A running session reads the choice at its next recall.
        },
        // The sub-screen that holds every memory row above.
        SettingMeta {
            key: "memory",
            category: SettingCategory::Agent,
            owner: SettingOwner::Shell,
            label: "Memory",
            description: "The embedding model that recall matches meaning with.",
            keywords: &[
                "memory",
                "recall",
                "embedding",
                "ollama",
                "endpoint",
                "vector",
            ],
            kind: SettingKind::Group {
                children: MEMORY_CHILDREN,
            },
        },
        // SHELL-owned. The setter resolves the tip list again in the running pager.
        SettingMeta {
            key: "show_tips",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Show tips",
            description: "Show the tip-of-the-day banner.",
            keywords: &[
                "tips", "tip", "show", "banner", "welcome", "startup", "launch",
            ],
            kind: SettingKind::Bool { default: true },
        },
        // Contextual hints: one Advanced row that opens a sub-sheet of per-tip toggles
        // The group carries no value and its children are hidden from the top-level list
        SettingMeta {
            key: "contextual_hints",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Show contextual hints",
            description: "Show brief, in-context keyboard hints as you work; \
                          toggle each one individually.",
            keywords: &[
                "contextual",
                "hints",
                "tips",
                "undo",
                "plan",
                "nudge",
                "image",
                "clipboard",
                "ephemeral",
                "send",
                "interject",
                "queue",
                // Child-specific terms: the per-tip children are hidden from the top-level list, so their search words are mirrored here
                // A query like "ctrl+z" or "shift+tab" would otherwise dead-end
                "ctrl+z",
                "draft",
                "wipe",
                "mode",
                "shift+tab",
                "paste",
                "input",
                "enter",
                "follow-up",
                "small",
                "screen",
                "compact",
                "ssh",
                "wrap",
                "remote",
                // copy/export/transcript stay on the export_copy child so a "copy" query does not match the group.
            ],
            kind: SettingKind::Group {
                children: CONTEXTUAL_HINTS_CHILDREN,
            },
        },
        // SHELL-owned, persisted to `[ui].hunk_tracker_mode`. The pager also sends the mode to the agent, which sets it on every running session.
        SettingMeta {
            key: "hunk_tracker_mode",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Hunk tracker",
            description: "Which file changes the agent tracks as hunks. \
                          Off disables tracking (and LOC stats) entirely.",
            keywords: &[
                "hunk", "tracker", "tracking", "diff", "changes", "git", "loc", "off", "disable",
            ],
            kind: SettingKind::Enum {
                default: "off",
                choices: HUNK_TRACKER_MODE_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned, persisted to `[ui].voice_keybind_enabled`. Default ON: `None` (inherit) reads as `true`.
        // Off disables only the Ctrl+Space / F8 chord; `/voice` (and Esc / the recording-row `[stop]`) keep working
        SettingMeta {
            key: "voice_keybind_enabled",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shell,
            label: "Voice shortcut",
            description: "Enable the Ctrl+Space / F8 shortcut for voice dictation. \
                          When off, the keys are ignored; /voice still starts \
                          dictation.",
            keywords: &[
                "voice",
                "dictation",
                "mic",
                "microphone",
                "speech",
                "stt",
                "keybinding",
                "hotkey",
                "ctrl+space",
                "f8",
                "disable",
            ],
            kind: SettingKind::Bool {
                default: ui_default.voice_keybind_enabled.unwrap_or(true),
            },
        },
        // SHELL-owned, persisted to `[ui].voice_capture_mode`
        // The `hold` choice is hidden on terminals without key-release reporting (see `effective_enum_choices`)
        // It falls back to `toggle` at runtime
        SettingMeta {
            key: "voice_capture_mode",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shell,
            label: "Voice capture",
            description: "How the voice chord (Ctrl+Space / F8) behaves: Toggle \
                          (press to start/stop) or Hold to talk (hold to record, \
                          release to stop; needs a Kitty-protocol terminal).",
            keywords: &[
                "voice",
                "dictation",
                "dictate",
                "mic",
                "microphone",
                "speech",
                "stt",
                "toggle",
                "hold",
                "ctrl+space",
                "f8",
                "push-to-talk",
            ],
            kind: SettingKind::Enum {
                default: "hold",
                choices: VOICE_CAPTURE_MODE_CHOICES,
                supports_preview: false,
            },
        },
        // SHELL-owned, persisted to `[ui].voice_stt_language`. Applied live to the next voice capture (no restart).
        // Default English; System (`auto`) follows the process locale when it maps to a Grok STT language
        // The catalog is the official STT languages (see xai_grok_voice::STT_LANGUAGES)
        SettingMeta {
            key: "voice_stt_language",
            category: SettingCategory::Editor,
            owner: SettingOwner::Shell,
            label: "Voice language",
            description: "Speech-to-text language for voice dictation (Grok STT). \
                          English by default; System uses your locale when supported. \
                          Sets formatting language for numbers and currencies.",
            keywords: &["voice", "language", "locale", "dictation", "stt", "speech"],
            kind: SettingKind::Enum {
                default: "en",
                choices: VOICE_STT_LANGUAGE_CHOICES,
                supports_preview: false,
            },
        },
        // Contextual-hint children (hidden from the top-level list; reached via the group sub-sheet)
        // Default ON: `None` (inherit) reads as `true`
        SettingMeta {
            key: "contextual_hints.undo",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Undo",
            description: "Remind you that Ctrl+Z restores the prompt after you clear it.",
            keywords: &["undo", "ctrl+z", "draft", "wipe", "hint"],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.undo.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.plan_mode",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Plan mode",
            description: "Suggest plan mode (Shift+Tab) when your prompt looks like a \
                          planning request.",
            keywords: &["plan", "mode", "nudge", "shift+tab", "hint"],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.plan_mode.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.image_input",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Image input",
            description: "Offer to paste an image when one is on the clipboard and the \
                          model accepts images.",
            keywords: &["image", "clipboard", "paste", "input", "hint"],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.image_input.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.send_now",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Send now",
            description: "After you queue a follow-up mid-turn, remind you that Enter \
                          on an empty prompt sends the top queued item now.",
            keywords: &[
                "send",
                "now",
                "interject",
                "queue",
                "follow-up",
                "enter",
                "empty",
                "hint",
            ],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.send_now.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.small_screen",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Small screen",
            description: "Suggest /compact-mode once per run when the terminal \
                          is short on rows.",
            keywords: &["small", "screen", "compact", "space", "rows", "hint"],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.small_screen.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.word_select",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Word select",
            description: "After double-clicking conversation text while Text selection \
                          is fold/nav, remind you that Word select lives in Settings.",
            keywords: &[
                "word",
                "select",
                "double",
                "double-click",
                "click",
                "fold",
                "selection",
                "settings",
                "hint",
            ],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.word_select.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.export_copy",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "Copy and export",
            description: "After three nearby drag-copies of conversation text, \
                          remind you that /copy and /export exist.",
            keywords: &["copy", "export", "transcript", "clipboard", "hint"],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.export_copy.unwrap_or(true),
            },
        },
        SettingMeta {
            key: "contextual_hints.ssh_wrap",
            category: SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "SSH wrap",
            description: "Show a `/doctor` tip when an SSH session is not using `grok wrap`.",
            keywords: &[
                "ssh",
                "wrap",
                "remote",
                "clipboard",
                "restore",
                "startup",
                "hint",
            ],
            kind: SettingKind::Bool {
                default: ui_default.contextual_hints.ssh_wrap.unwrap_or(true),
            },
        },
    ]
    .into_iter()
    .chain(harness_model_settings())
    .chain(subagent_model_settings(subagent_rows))
    .chain(crate::settings::config_rows::generic_config_rows())
    .collect()
}

/// One picker per spawnable subagent type. Each row writes
/// `[subagents.models].<type>`, so a pin applies to that type alone.
fn subagent_model_settings(
    rows: &[crate::settings::subagent_models::SubagentModelRow],
) -> Vec<SettingMeta> {
    rows.iter()
        .map(|row| SettingMeta {
            key: row.setting_key,
            category: SettingCategory::Models,
            owner: SettingOwner::Shell,
            label: row.label,
            description: row.description,
            keywords: row.keywords,
            kind: SettingKind::DynamicEnum {
                default: "",
                source: DynamicEnumSource::ActiveModelCatalog,
                supports_preview: false,
            },
        })
        .collect()
}

/// One picker per harness model slot, under Models. The rows are built from
/// `xai_grok_models::HARNESS_MODEL_SLOTS` rather than written out here, so a
/// slot added to the harness cannot ship without a settings row. Each row is
/// SHELL-owned and writes its slot into the `[models]` table. The shell's
/// config watcher reloads the slots, and a running session resolves a slot
/// again at its next use. A slot in a model group
/// has no row. The group's row takes the place of its first member, and it
/// writes `[model_groups.<id>] model`.
fn harness_model_settings() -> Vec<SettingMeta> {
    let row = |key, label, description, keywords| SettingMeta {
        key,
        category: SettingCategory::Models,
        owner: SettingOwner::Shell,
        label,
        description,
        keywords,
        kind: SettingKind::DynamicEnum {
            default: "",
            source: DynamicEnumSource::ActiveModelCatalog,
            supports_preview: false,
        },
    };
    xai_grok_models::HARNESS_MODEL_SLOTS
        .iter()
        .filter_map(
            |slot| match crate::settings::model_groups::group_holding_slot(slot.id) {
                None => Some(row(
                    slot.setting_key(),
                    slot.label,
                    slot.description,
                    slot.keywords,
                )),
                Some(group) if group.members.first() == Some(&slot.id) => Some(row(
                    group.setting_key,
                    group.label,
                    group.description,
                    group.keywords,
                )),
                Some(_) => None,
            },
        )
        .collect()
}
