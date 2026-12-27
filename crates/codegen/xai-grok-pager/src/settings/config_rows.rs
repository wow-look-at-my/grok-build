//! The config-file settings that every row of `/settings` exposes through one table.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use super::defs::VOICE_STT_LANGUAGE_CHOICES;
use super::registry::{
    EnumChoice, SettingCategory, SettingKey, SettingKind, SettingMeta, SettingOwner, SettingValue,
    StringValidator,
};

/// One value's shape in `config.json`.
#[derive(Debug, Clone, Copy)]
pub enum RowKindDef {
    Bool {
        default: bool,
    },
    Int {
        default: i64,
        min: i64,
        max: i64,
    },
    /// A `number` in `config.json`, edited as decimal text.
    Number {
        default: &'static str,
    },
    Text {
        default: &'static str,
        validator: StringValidator,
    },
    Enum {
        default: &'static str,
        choices: &'static [EnumChoice],
        /// A value spelling that reads as another canonical, e.g. `off` for `disabled`.
        aliases: &'static [(&'static str, &'static str)],
    },
    /// An `Option<bool>`: `None` inherits the terminal or the built-in choice.
    NullableBool {
        default: Option<bool>,
        choices: &'static [EnumChoice],
    },
    /// An `Option<u32>` with no built-in value: empty removes the key.
    OptionalInt {
        min: i64,
        max: i64,
    },
}

/// One row of the generic config-file table.
#[derive(Debug, Clone, Copy)]
pub struct ConfigRowDef {
    pub key: SettingKey,
    /// The JSON path in `config.json`.
    pub json_path: &'static str,
    pub category: SettingCategory,
    pub owner: SettingOwner,
    pub label: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
    pub kind: RowKindDef,
}

const CURSOR_BLINK_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "",
        display: "Inherit",
        description: "Leave the terminal's own cursor shape and blink.",
    },
    EnumChoice {
        canonical: "true",
        display: "Blinking",
        description: "A blinking block cursor.",
    },
    EnumChoice {
        canonical: "false",
        display: "Steady",
        description: "A steady block cursor.",
    },
];

const STREAM_TOOL_CALLS_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "",
        display: "Inherit",
        description: "Use the model's default.",
    },
    EnumChoice {
        canonical: "true",
        display: "On",
        description: "Ask for streamed tool calls.",
    },
    EnumChoice {
        canonical: "false",
        display: "Off",
        description: "Do not ask for streamed tool calls.",
    },
];

const CANCEL_SUBAGENTS_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "ask",
        display: "Ask",
        description: "Ask each time a parent turn is cancelled with subagents running.",
    },
    EnumChoice {
        canonical: "always_stop",
        display: "Always stop",
        description: "Stop running subagents without prompting.",
    },
    EnumChoice {
        canonical: "always_continue",
        display: "Always continue",
        description: "Leave running subagents running.",
    },
];

const STATUS_LINE_TYPE_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "disabled",
        display: "Disabled",
        description: "Show no status-line row.",
    },
    EnumChoice {
        canonical: "builtin",
        display: "Built-in",
        description: "Show the built-in segments.",
    },
    EnumChoice {
        canonical: "command",
        display: "Command",
        description: "Show the output of the command script.",
    },
];

const STATUS_LINE_TYPE_ALIASES: &[(&str, &str)] = &[
    ("off", "disabled"),
    ("none", "disabled"),
    ("hidden", "disabled"),
];

const DASHBOARD_GROUPING_CHOICES: &[EnumChoice] = &[
    EnumChoice {
        canonical: "state",
        display: "State",
        description: "Group dashboard rows by state (Working, Idle, Done).",
    },
    EnumChoice {
        canonical: "directory",
        display: "Directory",
        description: "Group dashboard rows by working directory.",
    },
];

/// Every generic config-file row, in registration order.
pub fn config_row_defs() -> Vec<ConfigRowDef> {
    let mut rows = Vec::new();
    ui_rows(&mut rows);
    feature_rows(&mut rows);
    tool_rows(&mut rows);
    agent_rows(&mut rows);
    model_rows(&mut rows);
    session_rows(&mut rows);
    cli_rows(&mut rows);
    memory_rows(&mut rows);
    mcp_rows(&mut rows);
    sandbox_rows(&mut rows);
    worktree_rows(&mut rows);
    compat_rows(&mut rows);
    file_acceleration_rows(&mut rows);
    rows
}

/// The table, built once.
pub static CONFIG_ROWS: LazyLock<Vec<ConfigRowDef>> = LazyLock::new(config_row_defs);

/// The generic row for `key`, if one exists.
pub fn row_def(key: &str) -> Option<&'static ConfigRowDef> {
    CONFIG_ROWS.iter().find(|row| row.key == key)
}

/// Whether `key` is a row of the generic config table (a value row, not a group).
pub fn is_generic_row(key: &str) -> bool {
    row_def(key).is_some()
}

/// Whether `key` is a row the generic config table adds, value or group.
pub fn is_generic_key(key: &str) -> bool {
    is_generic_row(key) || group_rows().iter().any(|group| group.key == key)
}

/// The registry entry for `def`.
pub fn meta_for(def: &ConfigRowDef) -> SettingMeta {
    SettingMeta {
        key: def.key,
        category: def.category,
        owner: def.owner,
        label: def.label,
        description: def.description,
        keywords: def.keywords,
        kind: setting_kind(def),
    }
}

fn setting_kind(def: &ConfigRowDef) -> SettingKind {
    match def.kind {
        RowKindDef::Bool { default } => SettingKind::Bool { default },
        RowKindDef::Int { default, min, max } => SettingKind::Int { default, min, max },
        RowKindDef::Number { default } => SettingKind::String {
            default,
            validator: StringValidator::Number,
        },
        RowKindDef::Text { default, validator } => SettingKind::String { default, validator },
        RowKindDef::Enum {
            default, choices, ..
        } => SettingKind::Enum {
            default,
            choices,
            supports_preview: false,
        },
        RowKindDef::NullableBool { default, choices } => SettingKind::Enum {
            default: nullable_bool_canonical(default),
            choices,
            supports_preview: false,
        },
        RowKindDef::OptionalInt { .. } => SettingKind::String {
            default: "",
            validator: StringValidator::Number,
        },
    }
}

fn nullable_bool_canonical(value: Option<bool>) -> &'static str {
    match value {
        None => "",
        Some(true) => "true",
        Some(false) => "false",
    }
}

/// Every SettingMeta of the generic table, plus the group rows that hold families of them.
pub fn generic_config_rows() -> Vec<SettingMeta> {
    let mut rows: Vec<SettingMeta> = CONFIG_ROWS.iter().map(meta_for).collect();
    rows.extend(group_rows());
    rows
}

/// The documented default of a generic row's value.
pub fn default_value(def: &ConfigRowDef) -> SettingValue {
    match def.kind {
        RowKindDef::Bool { default } => SettingValue::Bool(default),
        RowKindDef::Int { default, .. } => SettingValue::Int(default),
        RowKindDef::Number { default } => SettingValue::String(default.to_owned()),
        RowKindDef::Text { default, .. } => SettingValue::String(default.to_owned()),
        RowKindDef::Enum { default, .. } => SettingValue::Enum(default),
        RowKindDef::NullableBool { default, .. } => {
            SettingValue::Enum(nullable_bool_canonical(default))
        }
        RowKindDef::OptionalInt { .. } => SettingValue::String(String::new()),
    }
}

/// The JSON path of the config-file key a registered row names, for every row in the registry.
/// `None` for a group row and for pager-only state (`multiline_mode`, `respect_manual_folds`).
pub fn config_key_for(key: &str) -> Option<String> {
    if let Some(def) = row_def(key) {
        return Some(def.json_path.to_owned());
    }
    if let Some(slot) = xai_grok_models::slot_for_setting_key(key) {
        return Some(format!("models.{}", slot.id));
    }
    if let Some(group) = crate::settings::model_groups::group_for_setting_key(key) {
        return Some(format!("models.groups.{}.model", group.id));
    }
    if let Some(agent_type) = crate::settings::subagent_models::type_for_setting_key(key)
        && crate::settings::subagent_models::type_for_setting_key(key).is_some()
        && crate::settings::subagent_models::is_setting_key(key)
    {
        return Some(format!("agents.subagents.models.{agent_type}"));
    }
    if key == crate::settings::context_limits::CONTEXT_WINDOW_LIMIT_KEY {
        return Some("models.definitions.<id>.context_window".to_owned());
    }
    legacy_config_key(key).map(str::to_owned)
}

/// Rows whose value lives in pager state with no key in `config.json`.
pub const PAGER_LOCAL_ROWS: &[&str] = &["multiline_mode", "respect_manual_folds"];

fn legacy_config_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "compact_mode" => "ui.compact_mode",
        "show_timestamps" => "ui.show_timestamps",
        "show_timeline" => "ui.show_timeline",
        "dashboard_preview" => "ui.dashboard_preview",
        "page_flip_on_send" => "ui.page_flip_on_send",
        "combine_queued_prompts" => "ui.combine_queued_prompts",
        "follow_up_behavior" => "ui.follow_up_behavior",
        "confirm_before_rewind" => "ui.confirm_before_rewind",
        "keep_awake" => "ui.notifications.keep_awake",
        "stop_gate_unfinished_todos" => "ui.stop_gate_unfinished_todos",
        "stop_gate_ci_failing" => "ui.stop_gate_ci_failing",
        "required_answer" => "ui.required_answer",
        "peer_messaging" => "ui.peer_messaging",
        "split_and_tee_commands" => "ui.split_and_tee_commands",
        "min_output_tokens_per_sec" => "ui.min_output_tokens_per_sec",
        "output_rate_sustained_secs" => "ui.output_rate_sustained_secs",
        "output_rate_window_secs" => "ui.output_rate_window_secs",
        "output_rate_max_retries" => "ui.output_rate_max_retries",
        "ttft_timeout_secs" => "ui.ttft_timeout_secs",
        "request_priority" => "ui.request_priority",
        "background_request_priority" => "ui.background_request_priority",
        "theme" => "ui.theme",
        "auto_dark_theme" => "ui.auto_dark_theme",
        "auto_light_theme" => "ui.auto_light_theme",
        "render_mermaid" => "ui.render_mermaid",
        "permission_mode" => "ui.permission_mode",
        "remember_tool_approvals" => "ui.remember_tool_approvals",
        "default_model" => "models.default",
        "subagent_model_inheritance" => "features.subagent_model_inheritance",
        "max_thoughts_width" => "ui.max_thoughts_width",
        "show_thinking_blocks" => "ui.show_thinking_blocks",
        "prompt_suggestions" => "ui.prompt_suggestions",
        "group_tool_verbs" => "ui.group_tool_verbs",
        "collapsed_edit_blocks" => "ui.collapsed_edit_blocks",
        "thinking_summaries" => "ui.thinking_summaries",
        "thinking_summary_history_window_secs" => "ui.thinking_summary_history_window_secs",
        "thinking_summary_history_min_count" => "ui.thinking_summary_history_min_count",
        "model_input_display" => "ui.model_input_display",
        "display_refresh_auto_cadence" => "ui.display_refresh.auto_cadence_enabled",
        "scroll_speed" => "ui.scroll_speed",
        "scroll_mode" => "ui.scroll_mode",
        "scroll_lines" => "ui.scroll_lines",
        "invert_scroll" => "ui.invert_scroll",
        "keep_text_selection" => "ui.keep_text_selection",
        "copy_format" => "ui.copy_format",
        "default_selected_permission" => "ui.default_selected_permission",
        "toolset.ask_user_question.timeout_enabled" => "tools.ask_user_question.timeout_enabled",
        "two_pass_compaction" => "features.two_pass_compaction",
        "compact_on_model_switch" => "features.compact_on_model_switch",
        "session_recap" => "features.session_recap",
        "memory.embedding.model" => "memory.embedding.model",
        "show_tips" => "cli.show_tips",
        "contextual_hints.undo" => "ui.contextual_hints.undo",
        "contextual_hints.plan_mode" => "ui.contextual_hints.plan_mode",
        "contextual_hints.image_input" => "ui.contextual_hints.image_input",
        "contextual_hints.send_now" => "ui.contextual_hints.send_now",
        "contextual_hints.small_screen" => "ui.contextual_hints.small_screen",
        "contextual_hints.word_select" => "ui.contextual_hints.word_select",
        "contextual_hints.export_copy" => "ui.contextual_hints.export_copy",
        "contextual_hints.ssh_wrap" => "ui.contextual_hints.ssh_wrap",
        "hunk_tracker_mode" => "ui.hunk_tracker_mode",
        "voice_keybind_enabled" => "ui.voice_keybind_enabled",
        "voice_capture_mode" => "ui.voice_capture_mode",
        "voice_stt_language" => "ui.voice_stt_language",
        _ => return None,
    })
}

/// The internal TOML path of a JSON config path.
pub fn internal_path(json_path: &str) -> String {
    xai_grok_config::layout::json_path_to_internal(json_path)
}

fn value_at<'a>(tree: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut cur = tree;
    for seg in path.split('.') {
        cur = cur.as_table()?.get(seg)?;
    }
    Some(cur)
}

fn canonical_enum(
    def: &ConfigRowDef,
    choices: &'static [EnumChoice],
    aliases: &'static [(&'static str, &'static str)],
    raw: &str,
) -> &'static str {
    let trimmed = raw.trim().to_ascii_lowercase();
    for choice in choices {
        if choice.canonical.eq_ignore_ascii_case(&trimmed) {
            return choice.canonical;
        }
    }
    for &(alias, target) in aliases {
        if alias.eq_ignore_ascii_case(&trimmed) {
            if let Some(choice) = choices.iter().find(|c| c.canonical == target) {
                return choice.canonical;
            }
            return target;
        }
    }
    default_value(def).as_enum().unwrap_or("")
}

/// Read one generic row's value from a config tree in the internal layout.
pub fn read_value_from_tree(tree: &toml::Value, def: &ConfigRowDef) -> SettingValue {
    let leaf = value_at(tree, &internal_path(def.json_path));
    read_leaf_value(def, leaf)
}

fn read_leaf_value(def: &ConfigRowDef, leaf: Option<&toml::Value>) -> SettingValue {
    match def.kind {
        RowKindDef::Bool { default } => {
            SettingValue::Bool(leaf.and_then(toml::Value::as_bool).unwrap_or(default))
        }
        RowKindDef::Int { default, min, max } => SettingValue::Int(
            leaf.and_then(toml::Value::as_integer)
                .map(|v| v.clamp(min, max))
                .unwrap_or(default),
        ),
        RowKindDef::Number { default } => SettingValue::String(match leaf {
            Some(toml::Value::Float(f)) => format_number(*f),
            Some(toml::Value::Integer(i)) => format_number(*i as f64),
            _ => default.to_owned(),
        }),
        RowKindDef::Text { default, .. } => SettingValue::String(
            leaf.and_then(toml::Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .to_owned(),
        ),
        RowKindDef::Enum {
            choices, aliases, ..
        } => SettingValue::Enum(match leaf.and_then(toml::Value::as_str) {
            Some(raw) => canonical_enum(def, choices, aliases, raw),
            None => default_value(def).as_enum().unwrap_or(""),
        }),
        RowKindDef::NullableBool { default, .. } => SettingValue::Enum(match leaf {
            Some(toml::Value::Boolean(true)) => "true",
            Some(toml::Value::Boolean(false)) => "false",
            _ => nullable_bool_canonical(default),
        }),
        RowKindDef::OptionalInt { min, max } => SettingValue::String(match leaf {
            Some(toml::Value::Integer(n)) => {
                let value: i64 = *n;
                value.clamp(min, max).to_string()
            }
            Some(toml::Value::Float(f)) => {
                let value: f64 = *f;
                if value.fract() == 0.0 {
                    (value as i64).clamp(min, max).to_string()
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        }),
    }
}

fn format_number(value: f64) -> String {
    let mut text = format!("{value}");
    if !text.contains('.') && !text.contains('e') && !text.contains('E') {
        text.push_str(".0");
    }
    text
}

/// The values of every generic row in a config root (internal layout).
pub fn config_values_from_root(root: &toml::Value) -> BTreeMap<SettingKey, SettingValue> {
    CONFIG_ROWS
        .iter()
        .map(|def| (def.key, read_value_from_tree(root, def)))
        .collect()
}

/// The value of one generic UI row read from `UiConfig`, when `UiConfig` holds it.
pub fn ui_config_value(
    ui: &xai_grok_shell::agent::config::UiConfig,
    def: &ConfigRowDef,
) -> Option<SettingValue> {
    let tree = toml::Value::try_from(ui).ok()?;
    let path = internal_path(def.json_path);
    let path = path.strip_prefix("ui.")?;
    let leaf = value_at(&tree, path)?;
    Some(read_leaf_value(def, Some(leaf)))
}

/// The value a generic row shows: the loaded config snapshot when present,
/// else the typed `UiConfig` field for a UI row, else the documented default.
pub fn current_value(
    key: SettingKey,
    ui: &xai_grok_shell::agent::config::UiConfig,
    pager: &super::registry::PagerLocalSnapshot,
) -> Option<SettingValue> {
    let def = row_def(key)?;
    if let Some(value) = pager.config_values.get(key) {
        return Some(value.clone());
    }
    if let Some(value) = ui_config_value(ui, def) {
        return Some(value);
    }
    Some(default_value(def))
}

impl SettingValue {
    fn as_enum(&self) -> Option<&'static str> {
        match self {
            SettingValue::Enum(s) => Some(s),
            _ => None,
        }
    }
}

/// A non-default value for the test walks.
pub fn sample_non_default(key: SettingKey) -> Option<SettingValue> {
    let def = row_def(key)?;
    let default = default_value(def);
    Some(match def.kind {
        RowKindDef::Bool { default: b } => SettingValue::Bool(!b),
        RowKindDef::Int { default, min, max } => SettingValue::Int(if default < max {
            default + 1
        } else if default > min {
            default - 1
        } else {
            default
        }),
        RowKindDef::Number { default } => {
            let candidate = if default == "1.5" { "2.5" } else { "1.5" };
            SettingValue::String(candidate.to_owned())
        }
        RowKindDef::Text { default, .. } => SettingValue::String(if default == "x" {
            "y".to_owned()
        } else {
            "x".to_owned()
        }),
        RowKindDef::Enum { choices, .. } => {
            let current = default.as_enum().unwrap_or("");
            choices
                .iter()
                .find(|c| c.canonical != current)
                .map(|c| SettingValue::Enum(c.canonical))
                .unwrap_or(default)
        }
        RowKindDef::NullableBool { default, .. } => {
            let current = nullable_bool_canonical(default);
            SettingValue::Enum(if current == "true" { "false" } else { "true" })
        }
        RowKindDef::OptionalInt { min, .. } => SettingValue::String(if min == 0 {
            "1".to_owned()
        } else {
            min.to_string()
        }),
    })
}

/// The JSON value a generic row writes for `value`. The default writes a removal.
pub fn to_config_value(
    def: &ConfigRowDef,
    value: &SettingValue,
) -> Result<xai_grok_shell::util::config::ConfigSettingValue, String> {
    use xai_grok_shell::util::config::ConfigSettingValue as Out;
    if *value == default_value(def) {
        return Ok(Out::Remove);
    }
    Ok(match (def.kind, value) {
        (RowKindDef::Bool { .. }, SettingValue::Bool(b)) => Out::Bool(*b),
        (RowKindDef::Int { min, max, .. }, SettingValue::Int(i)) => Out::Int((*i).clamp(min, max)),
        (RowKindDef::Number { .. }, SettingValue::String(s)) => {
            let parsed: f64 = s
                .trim()
                .parse()
                .map_err(|_| format!("`{}` expects a number, got {s:?}", def.label))?;
            if !parsed.is_finite() {
                return Err(format!(
                    "`{}` expects a finite number, got {s:?}",
                    def.label
                ));
            }
            Out::Float(parsed)
        }
        (RowKindDef::Text { .. }, SettingValue::String(s)) => Out::Text(s.clone()),
        (RowKindDef::Enum { .. }, SettingValue::Enum(s)) => Out::Text((*s).to_owned()),
        (RowKindDef::NullableBool { .. }, SettingValue::Enum(s)) => match *s {
            "" => Out::Remove,
            "true" => Out::Bool(true),
            "false" => Out::Bool(false),
            other => return Err(format!("`{}` has no choice {other:?}", def.label)),
        },
        (RowKindDef::OptionalInt { min, max }, SettingValue::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Out::Remove
            } else {
                let parsed: i64 = trimmed
                    .parse()
                    .map_err(|_| format!("`{}` expects a whole number, got {s:?}", def.label))?;
                Out::Int(parsed.clamp(min, max))
            }
        }
        (_, other) => {
            return Err(format!("`{}` cannot take {other:?}", def.label));
        }
    })
}

/// The config values of a fresh effective config on disk.
pub fn load_config_values() -> BTreeMap<SettingKey, SettingValue> {
    xai_grok_shell::config::load_effective_config()
        .map(|root| config_values_from_root(&root))
        .unwrap_or_default()
}

/// Write `value` into `ui` at the row's own path. Answers false for a UI row that
/// `UiConfig` does not hold (`dashboard`, `voice`).
pub fn set_ui_config_value(
    ui: &mut xai_grok_shell::agent::config::UiConfig,
    def: &ConfigRowDef,
    value: &SettingValue,
) -> bool {
    let path = internal_path(def.json_path);
    if !path.starts_with("ui.") {
        return false;
    }
    if path.starts_with("ui.status_line.") {
        return set_status_line_value(ui, def, value);
    }
    let holds = matches!(
        def.key,
        "cursor_blink"
            | "max_parallel_requests"
            | "mouse_reporting_toggle"
            | "cancel_subagents_on_turn_cancel"
    ) || path.starts_with("ui.display_refresh.");
    if !holds {
        return false;
    }
    let Ok(mut tree) = toml::Value::try_from(&*ui) else {
        return false;
    };
    let path = path.strip_prefix("ui.").unwrap_or(&path);
    let segs: Vec<&str> = path.split('.').collect();
    let Some((last, parents)) = segs.split_last() else {
        return false;
    };
    let remove = *value == default_value(def);
    let leaf = match (def.kind, value) {
        (RowKindDef::Bool { .. }, SettingValue::Bool(b)) => Some(toml::Value::Boolean(*b)),
        (RowKindDef::Int { min, max, .. }, SettingValue::Int(i)) => {
            Some(toml::Value::Integer((*i).clamp(min, max)))
        }
        (RowKindDef::Text { .. }, SettingValue::String(s)) => Some(toml::Value::String(s.clone())),
        (RowKindDef::Enum { .. }, SettingValue::Enum(s)) => {
            Some(toml::Value::String((*s).to_owned()))
        }
        (RowKindDef::NullableBool { .. }, SettingValue::Enum(s)) => match *s {
            "" => None,
            "true" => Some(toml::Value::Boolean(true)),
            "false" => Some(toml::Value::Boolean(false)),
            _ => return false,
        },
        _ => return false,
    };
    let mut cur = &mut tree;
    for seg in parents {
        let Some(table) = cur.as_table_mut() else {
            return false;
        };
        cur = table
            .entry((*seg).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    }
    let Some(table) = cur.as_table_mut() else {
        return false;
    };
    match leaf {
        Some(leaf) if !remove => {
            table.insert((*last).to_owned(), leaf);
        }
        _ => {
            table.remove(*last);
        }
    }
    let Ok(updated) = tree.try_into::<xai_grok_shell::agent::config::UiConfig>() else {
        return false;
    };
    *ui = updated;
    true
}

/// `StatusLineConfig` keeps private fields and skips serializing an incomplete
/// section, so the running app's fields are written back as one explicit table.
fn set_status_line_value(
    ui: &mut xai_grok_shell::agent::config::UiConfig,
    def: &ConfigRowDef,
    value: &SettingValue,
) -> bool {
    use xai_grok_status_line::StatusLineConfig;
    let current = &ui.status_line;
    let mut table = toml::map::Map::new();
    if let Some(kind) = current.declared_kind() {
        table.insert(
            "type".to_owned(),
            toml::Value::String(kind.as_str().to_owned()),
        );
    }
    if let Some(command) = current.raw_command() {
        table.insert(
            "command".to_owned(),
            toml::Value::String(command.to_owned()),
        );
    }
    if let Some(items) = current.raw_items() {
        table.insert(
            "items".to_owned(),
            toml::Value::Array(
                items
                    .iter()
                    .map(|item| toml::Value::String(item.as_str().to_owned()))
                    .collect(),
            ),
        );
    }
    if let Some(padding) = current.raw_padding() {
        table.insert(
            "padding".to_owned(),
            toml::Value::Integer(i64::from(padding)),
        );
    }
    if let Some(interval) = current.raw_refresh_interval() {
        table.insert(
            "refresh_interval".to_owned(),
            toml::Value::Integer(interval as i64),
        );
    }
    let field = match def.key {
        "status_line.type" => "type",
        "status_line.command" => "command",
        "status_line.padding" => "padding",
        "status_line.refresh_interval" => "refresh_interval",
        _ => return false,
    };
    if *value == default_value(def) {
        table.remove(field);
    } else {
        let leaf = match value {
            SettingValue::Enum(s) => toml::Value::String((*s).to_owned()),
            SettingValue::String(s) => toml::Value::String(s.clone()),
            SettingValue::Int(i) => toml::Value::Integer(*i),
            _ => return false,
        };
        table.insert(field.to_owned(), leaf);
    }
    let Ok(parsed) = toml::Value::Table(table).try_into::<StatusLineConfig>() else {
        return false;
    };
    ui.status_line = parsed;
    true
}

const STATUS_LINE_CHILDREN: &[SettingKey] = &[
    "status_line.type",
    "status_line.command",
    "status_line.padding",
    "status_line.refresh_interval",
];

const VOICE_DETAILS_CHILDREN: &[SettingKey] = &[
    "voice.language",
    "voice.sample_rate",
    "voice.stt_endpointing_ms",
    "voice.stt_interim_results",
];

const DASHBOARD_SETTINGS_CHILDREN: &[SettingKey] = &["dashboard.enabled", "dashboard.grouping"];

fn group(
    key: SettingKey,
    category: SettingCategory,
    label: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    children: &'static [SettingKey],
) -> SettingMeta {
    SettingMeta {
        key,
        category,
        owner: SettingOwner::Shell,
        label,
        description,
        keywords,
        kind: SettingKind::Group { children },
    }
}

/// The sub-sheet rows that hold families of generic rows.
pub fn group_rows() -> Vec<SettingMeta> {
    vec![
        group(
            "status_line",
            SettingCategory::Appearance,
            "Status line",
            "The optional status-line row above the shortcuts bar: mode, command script, padding and refresh interval.",
            &["status", "line", "bar", "command", "padding"],
            STATUS_LINE_CHILDREN,
        ),
        group(
            "voice_details",
            SettingCategory::Editor,
            "Voice capture details",
            "Speech capture language, rate, endpoint silence and interim results.",
            &["voice", "stt", "capture", "sample", "language"],
            VOICE_DETAILS_CHILDREN,
        ),
        group(
            "dashboard_settings",
            SettingCategory::Appearance,
            "Dashboard settings",
            "Show the agent dashboard and choose how its rows group.",
            &["dashboard", "grouping", "agents"],
            DASHBOARD_SETTINGS_CHILDREN,
        ),
    ]
}

fn ui_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "cursor_blink",
        "ui.cursor_blink",
        C::Appearance,
        "Cursor blink",
        "Force a blinking or steady block cursor while a screen is open. Inherit leaves the terminal's own cursor shape and blink.",
        &["cursor", "blink", "caret", "steady", "shape"],
        RowKindDef::NullableBool {
            default: None,
            choices: CURSOR_BLINK_CHOICES,
        },
    ));
    rows.push(row(
        "max_parallel_requests",
        "ui.max_parallel_requests",
        C::Agent,
        "Max parallel model requests",
        "The most model requests this app sends at once: 0 removes the cap. Raising or lowering applies at once; a request already sent is never cut off.",
        &["parallel", "requests", "concurrency", "cap", "limit"],
        RowKindDef::Int {
            default: i64::from(xai_grok_shell::agent::config::UiConfig::MAX_PARALLEL_REQUESTS_DEFAULT),
            min: 0,
            max: i64::from(u32::MAX),
        },
    ));
    rows.push(row(
        "mouse_reporting_toggle",
        "ui.mouse_reporting_toggle",
        C::Mouse,
        "Mouse reporting toggle",
        "Ctrl+R in the scrollback toggles terminal mouse capture, so you can select text with the terminal's own drag selection.",
        &["mouse", "reporting", "capture", "selection", "ctrl+r", "toggle"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "cancel_subagents_on_turn_cancel",
        "ui.cancel_subagents_on_turn_cancel",
        C::Agent,
        "Cancel subagents with a turn",
        "What happens to running subagents when you cancel their parent turn: ask each time, always stop them, or always leave them running.",
        &["subagent", "cancel", "stop", "turn", "continue"],
        RowKindDef::Enum {
            default: "ask",
            choices: CANCEL_SUBAGENTS_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "display_refresh.probe_enabled",
        "ui.display_refresh.probe_enabled",
        C::Appearance,
        "Probe the display refresh rate",
        "Read the primary display's refresh rate once at startup. Off is a kill switch for the probe and the cadence that reads it.",
        &["display", "refresh", "probe", "hz", "monitor"],
        RowKindDef::Bool {
            default: xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_PROBE_ENABLED,
        },
    ));
    rows.push(row(
        "display_refresh.floor_ms",
        "ui.display_refresh.floor_ms",
        C::Appearance,
        "Fastest frame cadence (ms)",
        "The shortest paint and scroll interval auto-cadence may choose, in milliseconds (1-100).",
        &["display", "refresh", "floor", "cadence", "ms", "frame"],
        RowKindDef::Int {
            default: i64::from(xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_FLOOR_MS),
            min: 1,
            max: 100,
        },
    ));
    rows.push(row(
        "display_refresh.ceiling_ms",
        "ui.display_refresh.ceiling_ms",
        C::Appearance,
        "Slowest frame cadence (ms)",
        "The longest paint and scroll interval auto-cadence may choose, in milliseconds (1-100).",
        &["display", "refresh", "ceiling", "cadence", "ms", "frame"],
        RowKindDef::Int {
            default: i64::from(xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_CEILING_MS),
            min: 1,
            max: 100,
        },
    ));
    rows.push(row(
        "display_refresh.min_hz",
        "ui.display_refresh.min_hz",
        C::Appearance,
        "Minimum probe rate (Hz)",
        "A display that reports less than this is not trusted for auto-cadence.",
        &["display", "refresh", "hz", "minimum", "probe"],
        RowKindDef::Int {
            default: i64::from(xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_MIN_HZ),
            min: 0,
            max: i64::from(u32::MAX),
        },
    ));
    rows.push(row(
        "display_refresh.max_hz",
        "ui.display_refresh.max_hz",
        C::Appearance,
        "Maximum probe rate (Hz)",
        "A display that reports more than this is not trusted for auto-cadence.",
        &["display", "refresh", "hz", "maximum", "probe"],
        RowKindDef::Int {
            default: i64::from(xai_grok_shell::util::config::DISPLAY_REFRESH_DEFAULT_MAX_HZ),
            min: 0,
            max: i64::from(u32::MAX),
        },
    ));
    rows.push(row(
        "status_line.type",
        "ui.status_line.type",
        C::Appearance,
        "Status line mode",
        "The optional row above the shortcuts bar: disabled, the built-in segments, or the output of a command script.",
        &["status", "line", "bar", "mode", "builtin", "command"],
        RowKindDef::Enum {
            default: "disabled",
            choices: STATUS_LINE_TYPE_CHOICES,
            aliases: STATUS_LINE_TYPE_ALIASES,
        },
    ));
    rows.push(row(
        "status_line.command",
        "ui.status_line.command",
        C::Appearance,
        "Status line command",
        "The script a command status line runs. The session state arrives as JSON on stdin and its stdout becomes the row.",
        &["status", "line", "command", "script", "bar"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "status_line.padding",
        "ui.status_line.padding",
        C::Appearance,
        "Status line padding",
        "Horizontal spacing on each side of the status-line row, in characters (0-16).",
        &["status", "line", "padding", "spacing", "bar"],
        RowKindDef::Int {
            default: 0,
            min: 0,
            max: 16,
        },
    ));
    rows.push(row(
        "status_line.refresh_interval",
        "ui.status_line.refresh_interval",
        C::Appearance,
        "Status line refresh interval",
        "Seconds between timer runs of a command status line (0 keeps it event-driven). The script is re-run this often while idle.",
        &["status", "line", "refresh", "interval", "timer", "command"],
        RowKindDef::Int {
            default: 0,
            min: 0,
            max: 86_400,
        },
    ));
    rows.push(row(
        "dashboard.enabled",
        "ui.dashboard.enabled",
        C::Appearance,
        "Agent dashboard",
        "Show the agent dashboard and its header button. Off hides the dashboard from every entry point.",
        &["dashboard", "agents", "overview", "panel"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "dashboard.grouping",
        "ui.dashboard.grouping",
        C::Appearance,
        "Dashboard grouping",
        "How dashboard rows group: by session state or by working directory.",
        &["dashboard", "grouping", "group", "state", "directory"],
        RowKindDef::Enum {
            default: "state",
            choices: DASHBOARD_GROUPING_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "voice.language",
        "ui.voice.language",
        C::Editor,
        "Voice language (config)",
        "Preferred speech-to-text language for the voice config, a Grok STT catalog code or System.",
        &["voice", "language", "stt", "dictation"],
        RowKindDef::Enum {
            default: "en",
            choices: VOICE_STT_LANGUAGE_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "voice.sample_rate",
        "ui.voice.sample_rate",
        C::Editor,
        "Voice sample rate",
        "Speech capture rate in Hz.",
        &["voice", "sample", "rate", "audio", "stt"],
        RowKindDef::Int {
            default: 16_000,
            min: 0,
            max: i64::from(u32::MAX),
        },
    ));
    rows.push(row(
        "voice.stt_endpointing_ms",
        "ui.voice.stt_endpointing_ms",
        C::Editor,
        "Voice endpoint silence (ms)",
        "How much silence after speech ends a voice utterance, in milliseconds.",
        &["voice", "endpointing", "silence", "stt", "ms"],
        RowKindDef::Int {
            default: 400,
            min: 0,
            max: i64::from(u32::MAX),
        },
    ));
    rows.push(row(
        "voice.stt_interim_results",
        "ui.voice.stt_interim_results",
        C::Editor,
        "Voice interim results",
        "Show speech text while you are still speaking.",
        &["voice", "interim", "results", "stt", "dictation"],
        RowKindDef::Bool { default: true },
    ));
}

fn feature_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "features.support_permission",
        "features.support_permission",
        C::Agent,
        "Tool permission prompts",
        "Allow the agent to ask permission before tool executions.",
        &["permission", "approve", "prompt"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.non_git_warning",
        "features.non_git_warning",
        C::Agent,
        "Non-git folder warning",
        "Show a blocking warning when Grok starts outside a Git repository.",
        &["git", "warning", "repo"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.managed_config",
        "features.managed_config",
        C::Agent,
        "Fetch managed config",
        "Fetch managed_config.toml and requirements.toml from the deployment.",
        &["managed", "config", "fleet"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.title_refresh",
        "features.title_refresh",
        C::Agent,
        "Title refresh",
        "Refresh the early session title automatically after the first turn.",
        &["title", "refresh", "session"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.image_gen",
        "features.image_gen",
        C::Agent,
        "Image generation",
        "Enable image_gen and /imagine.",
        &["image", "generate", "imagine"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.video_gen",
        "features.video_gen",
        C::Agent,
        "Video generation",
        "Enable video tools and /imagine-video.",
        &["video", "generate", "imagine"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.image_gen_model_override",
        "features.image_gen_model_override",
        C::Agent,
        "Image generation model",
        "Model id for image_gen. Empty uses the configured default.",
        &["image", "model", "imagine"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "features.image_edit_model_override",
        "features.image_edit_model_override",
        C::Agent,
        "Image edit model",
        "Model id for image_edit. Empty uses the configured default.",
        &["image", "edit", "model"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    const FEATURES_COMPACTION_MODE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "summary",
            display: "Summary",
            description: "Summary only.",
        },
        EnumChoice {
            canonical: "transcript",
            display: "Transcript",
            description: "Summary plus a pointer to the raw transcript.",
        },
        EnumChoice {
            canonical: "segments",
            display: "Segments",
            description: "Summary plus per-segment markdown files.",
        },
    ];
    rows.push(row("features.compaction_mode", "features.compaction_mode", C::Agent, "Compaction mode", "How compaction exposes the history it replaced: summary only, a pointer to the transcript, or segment files.", &["compaction", "mode", "segments", "transcript"], RowKindDef::Enum { default: "segments", choices: FEATURES_COMPACTION_MODE_CHOICES, aliases: &[] }));
    const FEATURES_COMPACTION_DETAIL_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "No verbatim detail.",
        },
        EnumChoice {
            canonical: "minimal",
            display: "Minimal",
            description: "A little verbatim detail.",
        },
        EnumChoice {
            canonical: "balanced",
            display: "Balanced",
            description: "A moderate amount of detail.",
        },
        EnumChoice {
            canonical: "verbose",
            display: "Verbose",
            description: "The most verbatim detail.",
        },
    ];
    rows.push(row(
        "features.compaction_detail",
        "features.compaction_detail",
        C::Agent,
        "Compaction detail",
        "How much verbatim detail the segments compaction keeps.",
        &["compaction", "detail", "segments"],
        RowKindDef::Enum {
            default: "verbose",
            choices: FEATURES_COMPACTION_DETAIL_CHOICES,
            aliases: &[],
        },
    ));
    const FEATURES_COMPACTION_TOOL_CHOICE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "auto",
            display: "Auto",
            description: "Let the request choose.",
        },
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "Send no tool-choice hint.",
        },
    ];
    rows.push(row(
        "features.compaction_tool_choice",
        "features.compaction_tool_choice",
        C::Agent,
        "Compaction tool choice",
        "Tool-choice hint for the compaction request: Auto or None.",
        &["compaction", "tool", "choice"],
        RowKindDef::Enum {
            default: "auto",
            choices: FEATURES_COMPACTION_TOOL_CHOICE_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "features.mcp_liveness_watchers",
        "features.mcp_liveness_watchers",
        C::Agent,
        "MCP liveness watchers",
        "Poll MCP transports and push server_status updates. Off is a kill switch.",
        &["mcp", "liveness", "watch", "status"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.mcp_auto_restart",
        "features.mcp_auto_restart",
        C::Agent,
        "MCP auto restart",
        "Bring a stdio MCP server back after a transport failure.",
        &["mcp", "restart", "stdio"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.turn_transient_retry",
        "features.turn_transient_retry",
        C::Agent,
        "Transient turn retry",
        "Retry a turn that hit a transient model or transport error.",
        &["turn", "retry", "transient"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.mcp_push_server_status",
        "features.mcp_push_server_status",
        C::Agent,
        "MCP server status push",
        "Subscribe to MCP server_status pushes from the shell.",
        &["mcp", "status", "push"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.mcp_recursive_config_watch",
        "features.mcp_recursive_config_watch",
        C::Agent,
        "Watch project MCP config",
        "Watch the working directory for project MCP config edits.",
        &["mcp", "watch", "config"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.campaigns",
        "features.campaigns",
        C::Agent,
        "Remote campaigns",
        "Apply remote campaign config patches.",
        &["campaign", "remote", "patch"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.remember_mode",
        "features.remember_mode",
        C::Agent,
        "Remember permission mode",
        "Remember the last permission mode across sessions.",
        &["permission", "mode", "remember"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.remote_fetch",
        "features.remote_fetch",
        C::Agent,
        "Fetch remote settings",
        "Fetch the model catalog, settings and assets from the deployment.",
        &["remote", "fetch", "settings"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.zdr_access_enabled",
        "features.zdr_access_enabled",
        C::Agent,
        "ZDR tool access",
        "Advertise ZDR-incompatible tools when the team is on Zero Data Retention.",
        &["zdr", "privacy", "tools"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.session_search",
        "features.session_search",
        C::Agent,
        "Session search index",
        "Index sessions with SQLite for content search.",
        &["session", "search", "index"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.lsp_tools",
        "features.lsp_tools",
        C::Agent,
        "Language-server tools",
        "Enable language-server-backed navigation tools.",
        &["lsp", "language", "tools"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.web_fetch",
        "features.web_fetch",
        C::Agent,
        "Web fetch tool",
        "Enable the web_fetch tool.",
        &["web", "fetch", "tool"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.ask_user_question",
        "features.ask_user_question",
        C::Agent,
        "Ask user question tool",
        "Enable the ask_user_question tool.",
        &["ask", "question", "tool"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.voice_mode",
        "features.voice_mode",
        C::Agent,
        "Voice dictation",
        "Enable voice dictation (speech to text).",
        &["voice", "dictation", "speech"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.write_file",
        "features.write_file",
        C::Agent,
        "Write file tool",
        "Enable the write_file tool.",
        &["write", "file", "tool"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.feedback",
        "features.feedback",
        C::Agent,
        "Feedback",
        "Enable feedback prompts and the /feedback command.",
        &["feedback", "report"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.feedback_trace_card",
        "features.feedback_trace_card",
        C::Agent,
        "Feedback trace card",
        "Show a trace-upload consent question after /feedback.",
        &["feedback", "trace", "upload"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.turn_summary",
        "features.turn_summary",
        C::Agent,
        "Turn summaries",
        "Show a per-turn summary on the dashboard.",
        &["turn", "summary", "dashboard"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.cancel_rewind",
        "features.cancel_rewind",
        C::Agent,
        "Cancel restore prompt",
        "Ctrl+C before a turn's first activity restores the prompt.",
        &["cancel", "rewind", "prompt"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.compaction_verbatim_input",
        "features.compaction_verbatim_input",
        C::Agent,
        "Compaction verbatim input",
        "Summarize the verbatim conversation rather than a shortened copy.",
        &["compaction", "verbatim", "input"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.backend_tools",
        "features.backend_tools",
        C::Agent,
        "Server-side tools",
        "Run web_search and x_search on the server.",
        &["backend", "search", "tools"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.auto_wake",
        "features.auto_wake",
        C::Agent,
        "Auto wake",
        "Continue the conversation as soon as a background task or subagent finishes.",
        &["wake", "background", "task"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "features.subagent_worktree_snapshot",
        "features.subagent_worktree_snapshot",
        C::Agent,
        "Subagent worktree snapshot",
        "Save a finished subagent's working copy as a git ref.",
        &["subagent", "worktree", "snapshot"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.active_agent_messages",
        "features.active_agent_messages",
        C::Agent,
        "Active agent messages",
        "Let the model send follow-ups to an owned active descendant.",
        &["agent", "message", "descendant"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.dock",
        "features.dock",
        C::Agent,
        "Agent dock",
        "Show the consolidated dock above the prompt (Subagents, Tasks, Watchers, Queued).",
        &["dock", "panel", "tasks"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.terminal_theme",
        "features.terminal_theme",
        C::Agent,
        "Terminal color theme",
        "Reveal the terminal-native theme during its rollout.",
        &["theme", "terminal", "color"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "features.file_acceleration",
        "features.file_acceleration",
        C::Agent,
        "File acceleration",
        "Hand local session files to an installed file accelerator.",
        &["file", "acceleration", "speed"],
        RowKindDef::Bool { default: false },
    ));
}
fn tool_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "tools.respect_gitignore",
        "tools.respect_gitignore",
        C::Agent,
        "Respect gitignore",
        "Search and read tools skip gitignored files.",
        &["gitignore", "search", "file"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "tools.disable_zdr_incompatible_tools",
        "tools.disable_zdr_incompatible_tools",
        C::Agent,
        "Disable ZDR-incompatible tools",
        "Hide tools that need xAI-hosted output under Zero Data Retention.",
        &["zdr", "tools", "privacy"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "tools.media_gen.max_parallel_image_gen_calls",
        "tools.media_gen.max_parallel_image_gen_calls",
        C::Agent,
        "Parallel image calls",
        "Cap parallel image_gen and image_edit calls in one model step.",
        &["image", "parallel", "limit"],
        RowKindDef::Int {
            default: 8,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "tools.media_gen.max_parallel_video_gen_calls",
        "tools.media_gen.max_parallel_video_gen_calls",
        C::Agent,
        "Parallel video calls",
        "Cap parallel video_gen calls in one model step.",
        &["video", "parallel", "limit"],
        RowKindDef::Int {
            default: 4,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "tools.bash.timeout_secs",
        "tools.bash.timeout_secs",
        C::Agent,
        "Bash timeout (seconds)",
        "Default foreground bash command timeout in seconds.",
        &["bash", "timeout", "shell"],
        RowKindDef::Number { default: "120" },
    ));
    rows.push(row(
        "tools.bash.max_timeout_secs",
        "tools.bash.max_timeout_secs",
        C::Agent,
        "Bash max timeout (seconds)",
        "Ceiling for a model-requested foreground timeout in seconds.",
        &["bash", "timeout", "maximum"],
        RowKindDef::Number { default: "36000" },
    ));
    rows.push(row(
        "tools.bash.output_byte_limit",
        "tools.bash.output_byte_limit",
        C::Agent,
        "Bash output limit",
        "Maximum captured bash output in characters.",
        &["bash", "output", "limit"],
        RowKindDef::Int {
            default: 20000,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "tools.bash.cmd_prefix",
        "tools.bash.cmd_prefix",
        C::Agent,
        "Bash command prefix",
        "Prefix placed before every bash command.",
        &["bash", "prefix", "command"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "tools.bash.auto_background_on_timeout",
        "tools.bash.auto_background_on_timeout",
        C::Agent,
        "Auto-background bash on timeout",
        "Move a foreground command to the background when its timeout fires.",
        &["bash", "background", "timeout"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row("tools.bash.foreground_block_budget_ms", "tools.bash.foreground_block_budget_ms", C::Agent, "Bash foreground budget (ms)", "How long a command may block the foreground before auto-backgrounding, in milliseconds; 0 disables the short budget.", &["bash", "foreground", "budget"], RowKindDef::Int { default: 15000, min: 0, max: 86400000 }));
    rows.push(row("tools.bash.default_block_until_ms", "tools.bash.default_block_until_ms", C::Agent, "Bash block-until default (ms)", "How long a command may block the foreground when the model omits block_until_ms, in milliseconds.", &["bash", "block", "default"], RowKindDef::Int { default: 30000, min: 0, max: 86400000 }));
    rows.push(row(
        "tools.bash.allow_background_operator",
        "tools.bash.allow_background_operator",
        C::Agent,
        "Bash background operator",
        "Allow the background & operator in foreground commands.",
        &["bash", "background", "operator"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "tools.bash.login_shell_capture",
        "tools.bash.login_shell_capture",
        C::Agent,
        "Capture login shell environment",
        "Capture the user's login shell environment for bash.",
        &["bash", "login", "shell", "env"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "tools.web_fetch.allow_local",
        "tools.web_fetch.allow_local",
        C::Agent,
        "web_fetch local hosts",
        "Allow web_fetch to reach explicit loopback hosts only.",
        &["web", "fetch", "local"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "tools.ask_user_question.timeout_secs",
        "tools.ask_user_question.timeout_secs",
        C::Agent,
        "Ask-Question timeout (seconds)",
        "How long the ask_user_question tool waits when its timeout is enabled.",
        &["ask", "question", "timeout"],
        RowKindDef::Int {
            default: 1800,
            min: 1,
            max: 86400,
        },
    ));
    const TOOLS_FILE_TOOLSET_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "standard",
            display: "Standard",
            description: "read_file, search_replace, grep.",
        },
        EnumChoice {
            canonical: "hashline",
            display: "Hashline",
            description: "hashline_read, hashline_edit, hashline_grep.",
        },
    ];
    rows.push(row(
        "tools.file_toolset",
        "tools.file_toolset",
        C::Agent,
        "File toolset",
        "Which file-operation toolset to use.",
        &["file", "toolset", "edit"],
        RowKindDef::Enum {
            default: "standard",
            choices: TOOLS_FILE_TOOLSET_CHOICES,
            aliases: &[],
        },
    ));
    const TOOLS_HASHLINE_SCHEME_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "chunk",
            display: "Chunk",
            description: "Hash anchors per chunk.",
        },
        EnumChoice {
            canonical: "content_only",
            display: "Content only",
            description: "Hash anchors without chunking.",
        },
    ];
    rows.push(row(
        "tools.hashline.scheme",
        "tools.hashline.scheme",
        C::Agent,
        "Hashline scheme",
        "Active hashline scheme.",
        &["hashline", "scheme", "edit"],
        RowKindDef::Enum {
            default: "chunk",
            choices: TOOLS_HASHLINE_SCHEME_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "tools.hashline.hash_len",
        "tools.hashline.hash_len",
        C::Agent,
        "Hashline hash length",
        "Anchor hash length in characters (1-4).",
        &["hashline", "hash", "length"],
        RowKindDef::Int {
            default: 3,
            min: 1,
            max: 4,
        },
    ));
    rows.push(row(
        "tools.hashline.chunk_size",
        "tools.hashline.chunk_size",
        C::Agent,
        "Hashline chunk size",
        "Chunk size for the chunk scheme.",
        &["hashline", "chunk", "size"],
        RowKindDef::Int {
            default: 8,
            min: 1,
            max: 1000000,
        },
    ));
    rows.push(row(
        "tools.disable_web_search",
        "tools.disable_web_search",
        C::Agent,
        "Disable web search",
        "Drop the web_search tool for this process.",
        &["web", "search", "disable"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "tools.path_not_found_hints",
        "tools.path_not_found_hints",
        C::Agent,
        "Path-not-found hints",
        "Enrich path-not-found errors with the current directory and similar names.",
        &["path", "not", "found", "hint"],
        RowKindDef::Bool { default: false },
    ));
    const TOOLS_SHELL_ENVIRONMENT_POLICY_INHERIT_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "all",
            display: "All",
            description: "Inherit every parent variable.",
        },
        EnumChoice {
            canonical: "core",
            display: "Core",
            description: "Core platform variables (PATH, HOME, SHELL, ...).",
        },
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "Inherit no variables.",
        },
    ];
    rows.push(row(
        "tools.shell_environment_policy.inherit",
        "tools.shell_environment_policy.inherit",
        C::Agent,
        "Inherited environment",
        "Which parent environment variables bash inherits.",
        &["env", "inherit", "shell"],
        RowKindDef::Enum {
            default: "all",
            choices: TOOLS_SHELL_ENVIRONMENT_POLICY_INHERIT_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "tools.shell_environment_policy.ignore_default_excludes",
        "tools.shell_environment_policy.ignore_default_excludes",
        C::Agent,
        "Skip default env excludes",
        "Skip the built-in secret excludes (*KEY*, *SECRET*, *TOKEN*).",
        &["env", "exclude", "secrets"],
        RowKindDef::Bool { default: true },
    ));
}
fn agent_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "agents.selection.name",
        "agents.selection.name",
        C::Agent,
        "Default agent profile",
        "Built-in or discovered agent definition name used for new sessions.",
        &["agent", "profile", "name"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "agents.selection.definition",
        "agents.selection.definition",
        C::Agent,
        "Agent definition path",
        "Path to an agent definition Markdown file.",
        &["agent", "definition", "path"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "agents.selection.system_prompt_label",
        "agents.selection.system_prompt_label",
        C::Agent,
        "System-prompt label",
        "Global system-prompt identity label; a per-model override wins.",
        &["system", "prompt", "label"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "agents.subagents.enabled",
        "agents.subagents.enabled",
        C::Agent,
        "Subagents",
        "Master switch for the subagent task tool.",
        &["subagent", "task", "agent"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.subagents.max_depth",
        "agents.subagents.max_depth",
        C::Agent,
        "Subagent max depth",
        "Maximum nested subagent depth (clamped to at least 1).",
        &["subagent", "depth", "nesting"],
        RowKindDef::Int {
            default: 1,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.subagents.max_concurrent",
        "agents.subagents.max_concurrent",
        C::Agent,
        "Max concurrent subagents",
        "Maximum concurrent subagents.",
        &["subagent", "concurrent", "limit"],
        RowKindDef::Int {
            default: 32,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.subagents.sampling_limit",
        "agents.subagents.sampling_limit",
        C::Agent,
        "Subagent sampling limit",
        "Concurrent subagent turn-sampling limit.",
        &["subagent", "sampling", "limit"],
        RowKindDef::Int {
            default: 32,
            min: 1,
            max: 4294967295,
        },
    ));
    const AGENTS_SUBAGENTS_LIMIT_BEHAVIOR_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "queue",
            display: "Queue",
            description: "Wait for a slot.",
        },
        EnumChoice {
            canonical: "fail",
            display: "Fail",
            description: "Fail the spawn.",
        },
    ];
    rows.push(row(
        "agents.subagents.limit_behavior",
        "agents.subagents.limit_behavior",
        C::Agent,
        "Subagent limit behavior",
        "What to do when the concurrent subagent cap is hit.",
        &["subagent", "limit", "queue", "fail"],
        RowKindDef::Enum {
            default: "queue",
            choices: AGENTS_SUBAGENTS_LIMIT_BEHAVIOR_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "agents.subagents.workflow_max_concurrent",
        "agents.subagents.workflow_max_concurrent",
        C::Agent,
        "Workflow agent cap",
        "Maximum concurrent workflow agents.",
        &["workflow", "concurrent", "agent"],
        RowKindDef::Int {
            default: 32,
            min: 1,
            max: 4294967295,
        },
    ));
    const AGENTS_SUBAGENTS_USAGE_FREQUENCY_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "explicit-only",
            display: "Explicit only",
            description: "Never spawn unless the user asks.",
        },
        EnumChoice {
            canonical: "very-rare",
            display: "Very rare",
            description: "Rarely nudge.",
        },
        EnumChoice {
            canonical: "rare",
            display: "Rare",
            description: "Lightly nudge.",
        },
        EnumChoice {
            canonical: "default",
            display: "Default",
            description: "Baseline wording.",
        },
        EnumChoice {
            canonical: "often",
            display: "Often",
            description: "Nudge often.",
        },
        EnumChoice {
            canonical: "very-often",
            display: "Very often",
            description: "Nudge strongly.",
        },
    ];
    rows.push(row(
        "agents.subagents.usage_frequency",
        "agents.subagents.usage_frequency",
        C::Agent,
        "Subagent usage frequency",
        "How strongly the prompt nudges the model toward spawning subagents.",
        &["subagent", "usage", "frequency"],
        RowKindDef::Enum {
            default: "default",
            choices: AGENTS_SUBAGENTS_USAGE_FREQUENCY_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "agents.goal.enabled",
        "agents.goal.enabled",
        C::Agent,
        "Goal mode",
        "Enable /goal.",
        &["goal", "mode", "plan"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.goal.classifier_enabled",
        "agents.goal.classifier_enabled",
        C::Agent,
        "Goal classifier",
        "Run the goal completion classifier.",
        &["goal", "classifier", "check"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.goal.planner_enabled",
        "agents.goal.planner_enabled",
        C::Agent,
        "Goal planner",
        "Run the goal planner to split an objective into steps.",
        &["goal", "planner", "steps"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.goal.summary_enabled",
        "agents.goal.summary_enabled",
        C::Agent,
        "Goal summary",
        "Write a closing summary when a goal completes.",
        &["goal", "summary", "close"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.goal.use_current_model_only",
        "agents.goal.use_current_model_only",
        C::Agent,
        "Goal uses the current model",
        "Every /goal role inherits the current model regardless of configured pins.",
        &["goal", "model", "current"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.goal.follow_remote_role_models",
        "agents.goal.follow_remote_role_models",
        C::Agent,
        "Goal follows remote role models",
        "Allow remote-pushed role model pins for goal roles.",
        &["goal", "remote", "model"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.goal.verifier_count",
        "agents.goal.verifier_count",
        C::Agent,
        "Goal skeptic count",
        "Adversarial skeptics per verification attempt (1-5).",
        &["goal", "skeptic", "verifier"],
        RowKindDef::Int {
            default: 3,
            min: 1,
            max: 5,
        },
    ));
    rows.push(row(
        "agents.goal.classifier_max_runs",
        "agents.goal.classifier_max_runs",
        C::Agent,
        "Goal classifier limit",
        "Per-goal classifier run cap (at least 1).",
        &["goal", "classifier", "runs"],
        RowKindDef::Int {
            default: 10,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.goal.strategist_every",
        "agents.goal.strategist_every",
        C::Agent,
        "Goal strategist cadence",
        "Run the strategist every N consecutive classifier failures (at least 1).",
        &["goal", "strategist", "cadence"],
        RowKindDef::Int {
            default: 5,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.goal.reverify_after",
        "agents.goal.reverify_after",
        C::Agent,
        "Goal reverify cadence",
        "Re-verify escalation threshold (at least 1).",
        &["goal", "reverify", "check"],
        RowKindDef::Int {
            default: 2,
            min: 1,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.auto_mode.enabled",
        "agents.auto_mode.enabled",
        C::Agent,
        "Auto permission mode",
        "Enable Auto permission mode (the LLM classifier).",
        &["auto", "mode", "permission", "classifier"],
        RowKindDef::Bool { default: true },
    ));
    const AGENTS_AUTO_MODE_PROMPT_TYPE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "full",
            display: "Full",
            description: "System, AGENTS.md, transcript, action and instructions.",
        },
        EnumChoice {
            canonical: "no_user_tool_prefix",
            display: "No transcript",
            description: "Drops the conversation transcript.",
        },
        EnumChoice {
            canonical: "bare_instructions",
            display: "Bare instructions",
            description: "System, action and instructions only.",
        },
        EnumChoice {
            canonical: "just_command",
            display: "Just command",
            description: "System and the command only (default).",
        },
    ];
    rows.push(row(
        "agents.auto_mode.prompt_type",
        "agents.auto_mode.prompt_type",
        C::Agent,
        "Auto-mode prompt type",
        "How much context the permission classifier prompt includes.",
        &["auto", "mode", "prompt"],
        RowKindDef::Enum {
            default: "just_command",
            choices: AGENTS_AUTO_MODE_PROMPT_TYPE_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "agents.auto_mode.classifier_model",
        "agents.auto_mode.classifier_model",
        C::Agent,
        "Auto-mode classifier model",
        "Dedicated classifier model; empty inherits the session model.",
        &["auto", "mode", "classifier", "model"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "agents.auto_mode.classify_timeout_ms",
        "agents.auto_mode.classify_timeout_ms",
        C::Agent,
        "Auto-mode classify timeout (ms)",
        "Classifier side-query duration in milliseconds (1000-120000).",
        &["auto", "mode", "timeout"],
        RowKindDef::Int {
            default: 30000,
            min: 1000,
            max: 120000,
        },
    ));
    const AGENTS_AUTO_MODE_REASONING_EFFORT_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "",
            display: "Default",
            description: "Built-in default.",
        },
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "No reasoning.",
        },
        EnumChoice {
            canonical: "minimal",
            display: "Minimal",
            description: "Minimal reasoning.",
        },
        EnumChoice {
            canonical: "low",
            display: "Low",
            description: "Low reasoning.",
        },
        EnumChoice {
            canonical: "medium",
            display: "Medium",
            description: "Medium reasoning.",
        },
        EnumChoice {
            canonical: "high",
            display: "High",
            description: "High reasoning.",
        },
        EnumChoice {
            canonical: "xhigh",
            display: "Extra high",
            description: "Very high reasoning.",
        },
        EnumChoice {
            canonical: "max",
            display: "Max",
            description: "Maximum reasoning.",
        },
    ];
    rows.push(row(
        "agents.auto_mode.reasoning_effort",
        "agents.auto_mode.reasoning_effort",
        C::Agent,
        "Auto-mode classifier effort",
        "Reasoning effort for the classifier; Default inherits the built-in low effort.",
        &["auto", "mode", "effort"],
        RowKindDef::Enum {
            default: "",
            choices: AGENTS_AUTO_MODE_REASONING_EFFORT_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "agents.default_auto_mode",
        "agents.default_auto_mode",
        C::Agent,
        "Start in Auto mode",
        "Start sessions in Auto permission mode when no per-session override is set.",
        &["auto", "mode", "default"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.workflows.enabled",
        "agents.workflows.enabled",
        C::Agent,
        "Workflows",
        "Enable workflows and the workflow tool.",
        &["workflow", "rhai", "automation"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.prompt_suggestions.enabled",
        "agents.prompt_suggestions.enabled",
        C::Editor,
        "Prompt suggestions",
        "Offer next-prompt suggestions.",
        &["prompt", "suggestion", "ghost"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.prompt_suggestions.max_output_tokens",
        "agents.prompt_suggestions.max_output_tokens",
        C::Editor,
        "Suggestion output tokens",
        "Visible-output tokens for the suggestion call (16-256).",
        &["prompt", "suggestion", "tokens"],
        RowKindDef::Int {
            default: 64,
            min: 16,
            max: 256,
        },
    ));
    rows.push(row(
        "agents.prompt_suggestions.temperature",
        "agents.prompt_suggestions.temperature",
        C::Editor,
        "Suggestion temperature",
        "Sampling temperature for the suggestion call.",
        &["prompt", "suggestion", "temperature"],
        RowKindDef::Number { default: "0.2" },
    ));
    const AGENTS_PROMPT_SUGGESTIONS_REASONING_EFFORT_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "",
            display: "Default",
            description: "No reasoning.",
        },
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "No reasoning.",
        },
        EnumChoice {
            canonical: "minimal",
            display: "Minimal",
            description: "Minimal reasoning.",
        },
        EnumChoice {
            canonical: "low",
            display: "Low",
            description: "Low reasoning.",
        },
        EnumChoice {
            canonical: "medium",
            display: "Medium",
            description: "Medium reasoning.",
        },
        EnumChoice {
            canonical: "high",
            display: "High",
            description: "High reasoning.",
        },
        EnumChoice {
            canonical: "xhigh",
            display: "Extra high",
            description: "Very high reasoning.",
        },
        EnumChoice {
            canonical: "max",
            display: "Max",
            description: "Maximum reasoning.",
        },
    ];
    rows.push(row(
        "agents.prompt_suggestions.reasoning_effort",
        "agents.prompt_suggestions.reasoning_effort",
        C::Editor,
        "Suggestion reasoning effort",
        "Reasoning effort for the suggestion call; Default disables reasoning.",
        &["prompt", "suggestion", "effort"],
        RowKindDef::Enum {
            default: "",
            choices: AGENTS_PROMPT_SUGGESTIONS_REASONING_EFFORT_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "agents.doom_loop_recovery.enabled",
        "agents.doom_loop_recovery.enabled",
        C::Agent,
        "Doom-loop recovery",
        "Resample confident tool-call loops.",
        &["doom", "loop", "repeat", "recovery"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "agents.doom_loop_recovery.max_threshold",
        "agents.doom_loop_recovery.max_threshold",
        C::Agent,
        "Doom-loop threshold",
        "Highest tail-repetition threshold counted as confident.",
        &["doom", "loop", "threshold"],
        RowKindDef::Int {
            default: 64,
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.doom_loop_recovery.max_retries",
        "agents.doom_loop_recovery.max_retries",
        C::Agent,
        "Doom-loop resamples",
        "Resample budget per turn; -1 never runs out.",
        &["doom", "loop", "retries"],
        RowKindDef::Int {
            default: 2,
            min: -1,
            max: 4294967294,
        },
    ));
    rows.push(row(
        "agents.doom_loop_recovery.window_tokens",
        "agents.doom_loop_recovery.window_tokens",
        C::Agent,
        "Doom-loop window",
        "Detector window in tokens.",
        &["doom", "loop", "window"],
        RowKindDef::Int {
            default: 1024,
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.long_reasoning_reminder.enabled",
        "agents.long_reasoning_reminder.enabled",
        C::Agent,
        "Long-reasoning reminder",
        "Inject a fixed short-reasoning reminder after a long reasoning call.",
        &["reasoning", "reminder", "long"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.long_reasoning_reminder.tokens",
        "agents.long_reasoning_reminder.tokens",
        C::Agent,
        "Long reasoning tokens",
        "Reasoning tokens in one call that count as long.",
        &["reasoning", "tokens", "threshold"],
        RowKindDef::Int {
            default: 1000,
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.long_reasoning_reminder.delay",
        "agents.long_reasoning_reminder.delay",
        C::Agent,
        "Long-reasoning delay",
        "Model calls to wait after the long call before the reminder.",
        &["reasoning", "delay", "reminder"],
        RowKindDef::Int {
            default: 1,
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.output_rate_floor.window_secs",
        "agents.output_rate_floor.window_secs",
        C::Agent,
        "Rate-floor window",
        "Trailing window the output rate is averaged over, in seconds.",
        &["rate", "window", "slow"],
        RowKindDef::Int {
            default: 10,
            min: 0,
            max: 9000000000000000,
        },
    ));
    rows.push(row(
        "agents.output_rate_floor.max_retries",
        "agents.output_rate_floor.max_retries",
        C::Agent,
        "Rate-floor retries",
        "Reissue budget per model call; -1 never runs out.",
        &["rate", "retries", "slow"],
        RowKindDef::Int {
            default: 2,
            min: -1,
            max: 4294967294,
        },
    ));
    rows.push(row(
        "agents.cursor_worker.auto_start",
        "agents.cursor_worker.auto_start",
        C::Agent,
        "Cursor worker auto start",
        "Register the Cursor worker when the leader starts.",
        &["cursor", "worker", "start"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.cursor_worker.name",
        "agents.cursor_worker.name",
        C::Agent,
        "Cursor worker name",
        "Display name for the Cursor worker.",
        &["cursor", "worker", "name"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "agents.cursor_worker.max_agents",
        "agents.cursor_worker.max_agents",
        C::Agent,
        "Cursor worker agent cap",
        "Cap on concurrently claimed agents; empty is uncapped.",
        &["cursor", "worker", "limit"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "agents.cursor_worker.any_repo",
        "agents.cursor_worker.any_repo",
        C::Agent,
        "Cursor worker any repo",
        "Register the any-repo door that clones whatever repository an agent brings.",
        &["cursor", "worker", "repo"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "agents.cursor_worker.rewrite_shell_output",
        "agents.cursor_worker.rewrite_shell_output",
        C::Agent,
        "Rewrite worker shell paths",
        "Rewrite worktree and snapshot paths in shell output back to the registered directory.",
        &["cursor", "worker", "shell", "path"],
        RowKindDef::Bool { default: true },
    ));
}
fn model_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    const MODELS_DEFAULT_REASONING_EFFORT_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "",
            display: "Default",
            description: "Let the model decide.",
        },
        EnumChoice {
            canonical: "none",
            display: "None",
            description: "No reasoning.",
        },
        EnumChoice {
            canonical: "minimal",
            display: "Minimal",
            description: "Minimal reasoning.",
        },
        EnumChoice {
            canonical: "low",
            display: "Low",
            description: "Low reasoning.",
        },
        EnumChoice {
            canonical: "medium",
            display: "Medium",
            description: "Medium reasoning.",
        },
        EnumChoice {
            canonical: "high",
            display: "High",
            description: "High reasoning.",
        },
        EnumChoice {
            canonical: "xhigh",
            display: "Extra high",
            description: "Very high reasoning.",
        },
        EnumChoice {
            canonical: "max",
            display: "Max",
            description: "Maximum reasoning.",
        },
    ];
    rows.push(row(
        "models.default_reasoning_effort",
        "models.default_reasoning_effort",
        C::Models,
        "Default reasoning effort",
        "Reasoning effort for the default model; Default lets the model decide.",
        &["model", "effort", "reasoning"],
        RowKindDef::Enum {
            default: "",
            choices: MODELS_DEFAULT_REASONING_EFFORT_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "models.agent_type",
        "models.agent_type",
        C::Models,
        "Fallback agent type",
        "Agent type for models without a per-model override.",
        &["model", "agent", "type"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "models.temperature",
        "models.temperature",
        C::Models,
        "Default temperature",
        "Global sampling temperature when a model leaves it unset.",
        &["model", "temperature", "sampling"],
        RowKindDef::Number { default: "" },
    ));
    rows.push(row(
        "models.top_p",
        "models.top_p",
        C::Models,
        "Default top_p",
        "Global top_p when a model leaves it unset.",
        &["model", "top", "p", "sampling"],
        RowKindDef::Number { default: "" },
    ));
    rows.push(row(
        "models.max_completion_tokens",
        "models.max_completion_tokens",
        C::Models,
        "Default max completion tokens",
        "Global max completion tokens when a model leaves it unset.",
        &["model", "tokens", "completion"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "models.max_retries",
        "models.max_retries",
        C::Models,
        "Default max retries",
        "Global inference retry default when a model leaves it unset.",
        &["model", "retries", "inference"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "models.rate_limit_retry_threshold",
        "models.rate_limit_retry_threshold",
        C::Models,
        "Rate-limit retry threshold",
        "Total-attempt ceiling for rate-limited requests when a model leaves it unset.",
        &["model", "rate", "limit", "retry"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "models.inference_idle_timeout_secs",
        "models.inference_idle_timeout_secs",
        C::Models,
        "Inference idle timeout (s)",
        "Global idle timeout for streaming inference when a model leaves it unset.",
        &["model", "idle", "timeout"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 9000000000000000,
        },
    ));
    rows.push(row(
        "models.subagent_rate_limit_max_attempts",
        "models.subagent_rate_limit_max_attempts",
        C::Models,
        "Subagent 429 attempts",
        "Global subagent 429 wait-loop attempts (0-32); 0 disables the wait loop.",
        &["model", "subagent", "rate", "limit"],
        RowKindDef::Int {
            default: 8,
            min: 0,
            max: 32,
        },
    ));
    rows.push(row(
        "models.stream_tool_calls",
        "models.stream_tool_calls",
        C::Models,
        "Stream tool calls",
        "Global tool-call streaming request shape; Inherit leaves the model's default.",
        &["model", "stream", "tool", "calls"],
        RowKindDef::NullableBool {
            default: None,
            choices: STREAM_TOOL_CALLS_CHOICES,
        },
    ));
    rows.push(row(
        "models.pricing.lookup_enabled",
        "models.pricing.lookup_enabled",
        C::Models,
        "Pricing catalog lookup",
        "Look up a model's cost in the pricing catalog when its endpoint reports none.",
        &["model", "pricing", "cost"],
        RowKindDef::Bool { default: true },
    ));
}
fn session_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "session.auto_compact_threshold_percent",
        "session.auto_compact_threshold_percent",
        C::Session,
        "Auto-compact threshold (%)",
        "Auto-compact when context usage reaches this percent (0-100).",
        &["compact", "context", "threshold"],
        RowKindDef::Int {
            default: 85,
            min: 0,
            max: 100,
        },
    ));
    rows.push(row(
        "session.load_envrc",
        "session.load_envrc",
        C::Session,
        "Load .envrc",
        "Inject .envrc variables into bash.",
        &["envrc", "env", "bash"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "session.compaction.pruning.enabled",
        "session.compaction.pruning.enabled",
        C::Session,
        "Tool-result pruning",
        "Trim old tool results from the conversation.",
        &["pruning", "tool", "result"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "session.compaction.pruning.keep_last_n_turns",
        "session.compaction.pruning.keep_last_n_turns",
        C::Session,
        "Pruning keep turns",
        "Recent turns whose tool results are never pruned.",
        &["pruning", "turns", "keep"],
        RowKindDef::Int {
            default: 3,
            min: 0,
            max: 1000000,
        },
    ));
    rows.push(row(
        "session.compaction.pruning.soft_trim_threshold",
        "session.compaction.pruning.soft_trim_threshold",
        C::Session,
        "Soft trim threshold",
        "Character threshold above which old tool results are soft-trimmed.",
        &["pruning", "trim", "threshold"],
        RowKindDef::Int {
            default: 4000,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "session.compaction.pruning.soft_trim_head",
        "session.compaction.pruning.soft_trim_head",
        C::Session,
        "Soft trim head",
        "Characters kept from the start of a soft-trimmed result.",
        &["pruning", "trim", "head"],
        RowKindDef::Int {
            default: 1500,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "session.compaction.pruning.soft_trim_tail",
        "session.compaction.pruning.soft_trim_tail",
        C::Session,
        "Soft trim tail",
        "Characters kept from the end of a soft-trimmed result.",
        &["pruning", "trim", "tail"],
        RowKindDef::Int {
            default: 1500,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "session.compaction.pruning.hard_clear_age_turns",
        "session.compaction.pruning.hard_clear_age_turns",
        C::Session,
        "Hard clear age",
        "Turn age after which old tool results are replaced with a placeholder.",
        &["pruning", "clear", "age"],
        RowKindDef::Int {
            default: 10,
            min: 0,
            max: 1000000,
        },
    ));
    rows.push(row(
        "session.repo_changes_dedup.enabled",
        "session.repo_changes_dedup.enabled",
        C::Session,
        "Deduplicate repo changes",
        "Deduplicate repo-changes output across turns.",
        &["repo", "changes", "dedup"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "session.repo_changes_dedup.include_inline_fallback",
        "session.repo_changes_dedup.include_inline_fallback",
        C::Session,
        "Inline fallback",
        "Include inline content even when references exist.",
        &["repo", "changes", "inline"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "session.repo_changes_dedup.max_inline_bytes",
        "session.repo_changes_dedup.max_inline_bytes",
        C::Session,
        "Inline byte limit",
        "Omit inline content larger than this; 0 means no limit.",
        &["repo", "changes", "bytes"],
        RowKindDef::Int {
            default: 0,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "session.repo_changes_dedup.dedup_untracked",
        "session.repo_changes_dedup.dedup_untracked",
        C::Session,
        "Deduplicate untracked",
        "Deduplicate untracked files in repo-changes output.",
        &["repo", "changes", "untracked"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "session.repo_changes_dedup.dedup_binary",
        "session.repo_changes_dedup.dedup_binary",
        C::Session,
        "Deduplicate binary files",
        "Deduplicate binary files in repo-changes output.",
        &["repo", "changes", "binary"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "session.repo_changes_dedup.untracked_max_bytes",
        "session.repo_changes_dedup.untracked_max_bytes",
        C::Session,
        "Untracked byte limit",
        "Skip untracked files larger than this; 0 means no limit.",
        &["repo", "changes", "untracked", "bytes"],
        RowKindDef::Int {
            default: 0,
            min: 0,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "session.storage.cleanup_ttl_days",
        "session.storage.cleanup_ttl_days",
        C::Session,
        "Session cleanup TTL (days)",
        "Days a session may stay idle before its folder is deleted; 0 disables cleanup.",
        &["session", "cleanup", "ttl"],
        RowKindDef::Int {
            default: 0,
            min: 0,
            max: 4294967295,
        },
    ));
    rows.push(row(
        "session.harness.wait_for_uploads",
        "session.harness.wait_for_uploads",
        C::Session,
        "Wait for turn-end uploads",
        "Wait for turn-end trace uploads before returning the prompt response.",
        &["upload", "trace", "harness"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "session.harness.upload_flush_timeout_secs",
        "session.harness.upload_flush_timeout_secs",
        C::Session,
        "Upload flush timeout (s)",
        "Budget for the turn-end upload flush, in seconds.",
        &["upload", "flush", "timeout"],
        RowKindDef::Int {
            default: 60,
            min: 0,
            max: 9000000000000000,
        },
    ));
    rows.push(row(
        "session.relay.enabled",
        "session.relay.enabled",
        C::Session,
        "Session relay sync",
        "Enable session relay sync.",
        &["relay", "sync", "session"],
        RowKindDef::Bool { default: false },
    ));
}
fn cli_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "cli.use_leader",
        "cli.use_leader",
        C::Advanced,
        "Share one agent process",
        "Share one agent process between every session on this machine.",
        &["leader", "process", "agent"],
        RowKindDef::Bool { default: true },
    ));
    const CLI_WORKTREE_TYPE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "linked",
            display: "Linked",
            description: "git worktree add with a parallel copy.",
        },
        EnumChoice {
            canonical: "standalone",
            display: "Standalone",
            description: "An independent repository copy.",
        },
        EnumChoice {
            canonical: "git",
            display: "Git",
            description: "Plain git worktree add with full checkout.",
        },
    ];
    rows.push(row(
        "cli.worktree_type",
        "cli.worktree_type",
        C::Advanced,
        "Worktree type",
        "How a new worktree is created.",
        &["worktree", "type", "git"],
        RowKindDef::Enum {
            default: "linked",
            choices: CLI_WORKTREE_TYPE_CHOICES,
            aliases: &[],
        },
    ));
    rows.push(row(
        "cli.session_registry",
        "cli.session_registry",
        C::Advanced,
        "Session registry",
        "Participate in the cross-process session registry.",
        &["session", "registry", "process"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "cli.session_picker_grouped",
        "cli.session_picker_grouped",
        C::Advanced,
        "Group sessions by repo",
        "Group sessions by repo in the picker and listings.",
        &["session", "picker", "group"],
        RowKindDef::Bool { default: false },
    ));
    const CLI_GROVE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "off",
            display: "Off",
            description: "Enable-all is off.",
        },
        EnumChoice {
            canonical: "all",
            display: "All",
            description: "Enable both clone and worktree Grove.",
        },
        EnumChoice {
            canonical: "grove",
            display: "Grove",
            description: "Grove mode.",
        },
        EnumChoice {
            canonical: "grove-fuse",
            display: "Grove FUSE",
            description: "FUSE Grove mode.",
        },
        EnumChoice {
            canonical: "grove-nfs",
            display: "Grove NFS",
            description: "NFS Grove mode.",
        },
        EnumChoice {
            canonical: "nfs",
            display: "NFS",
            description: "NFS mode.",
        },
    ];
    rows.push(row(
        "cli.grove",
        "cli.grove",
        C::Advanced,
        "Grove (clone and worktree)",
        "Turn both grok clone and session Grove on when the specific knobs are unset.",
        &["grove", "clone", "worktree"],
        RowKindDef::Enum {
            default: "off",
            choices: CLI_GROVE_CHOICES,
            aliases: &[],
        },
    ));
    const CLI_GROVE_WORKTREE_CHOICES: &[EnumChoice] = &[
        EnumChoice {
            canonical: "off",
            display: "Off",
            description: "Copy instead of Grove.",
        },
        EnumChoice {
            canonical: "grove",
            display: "Grove",
            description: "Grove mode.",
        },
        EnumChoice {
            canonical: "grove-fuse",
            display: "Grove FUSE",
            description: "FUSE Grove mode.",
        },
        EnumChoice {
            canonical: "grove-nfs",
            display: "Grove NFS",
            description: "NFS Grove mode.",
        },
        EnumChoice {
            canonical: "nfs",
            display: "NFS",
            description: "NFS mode.",
        },
    ];
    rows.push(row(
        "cli.grove_worktree",
        "cli.grove_worktree",
        C::Advanced,
        "Grove worktree mode",
        "Session / worktree Grove vs copy.",
        &["grove", "worktree", "copy"],
        RowKindDef::Enum {
            default: "off",
            choices: CLI_GROVE_WORKTREE_CHOICES,
            aliases: &[],
        },
    ));
}
fn memory_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "memory.embedding.provider",
        "memory.embedding.provider",
        C::Agent,
        "Embedding provider",
        "Provider id for embedding calls.",
        &["memory", "embedding", "provider"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "memory.embedding.dimensions",
        "memory.embedding.dimensions",
        C::Agent,
        "Embedding dimensions",
        "Vector size to ask the embedding model for (empty uses the model's own).",
        &["memory", "embedding", "dimensions"],
        RowKindDef::OptionalInt {
            min: 0,
            max: 1000000,
        },
    ));
    rows.push(row(
        "memory.v2.capture_status_enabled",
        "memory.v2.capture_status_enabled",
        C::Agent,
        "Memory capture status",
        "Show memory-v2 capture lifecycle messages in the UI for debugging.",
        &["memory", "capture", "status"],
        RowKindDef::Bool { default: false },
    ));
}
fn mcp_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "mcp.max_output_bytes",
        "mcp.max_output_bytes",
        C::Advanced,
        "MCP output limit",
        "Cap MCP tool output size in bytes.",
        &["mcp", "output", "limit"],
        RowKindDef::Int {
            default: 20000,
            min: 1,
            max: 1000000000,
        },
    ));
    rows.push(row(
        "mcp.startup_timeout_sec",
        "mcp.startup_timeout_sec",
        C::Advanced,
        "MCP startup timeout (s)",
        "Global MCP startup-handshake timeout in seconds.",
        &["mcp", "startup", "timeout"],
        RowKindDef::Int {
            default: 30,
            min: 1,
            max: 86400,
        },
    ));
    rows.push(row(
        "mcp.managed.enabled",
        "mcp.managed.enabled",
        C::Advanced,
        "Fetch managed MCP configs",
        "Fetch managed MCP configs at startup.",
        &["mcp", "managed", "config"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "mcp.managed.gateway_tools_enabled",
        "mcp.managed.gateway_tools_enabled",
        C::Advanced,
        "Managed MCP gateway tools",
        "Expose managed MCP gateway tools.",
        &["mcp", "gateway", "tools"],
        RowKindDef::Bool { default: false },
    ));
}
fn sandbox_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "sandbox.profile",
        "sandbox.profile",
        C::Advanced,
        "Sandbox profile",
        "Filesystem sandbox profile: off, workspace, read-only, strict, or a custom name.",
        &["sandbox", "profile", "filesystem"],
        RowKindDef::Text {
            default: "off",
            validator: StringValidator::Any,
        },
    ));
    rows.push(row(
        "sandbox.auto_allow_bash",
        "sandbox.auto_allow_bash",
        C::Advanced,
        "Auto-allow bash in sandbox",
        "Skip bash permission prompts when a sandbox profile is active.",
        &["sandbox", "bash", "permission"],
        RowKindDef::Bool { default: false },
    ));
}
fn worktree_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "worktrees.auto_gc.enabled",
        "worktrees.auto_gc.enabled",
        C::Advanced,
        "Worktree auto-GC",
        "Delete worktrees older than the age limit automatically.",
        &["worktree", "gc", "cleanup"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "worktrees.auto_gc.max_age_secs",
        "worktrees.auto_gc.max_age_secs",
        C::Advanced,
        "Worktree max age (s)",
        "Age cutoff in seconds for automatic worktree deletion (3600-7776000).",
        &["worktree", "gc", "age"],
        RowKindDef::Int {
            default: 604800,
            min: 3600,
            max: 7776000,
        },
    ));
    rows.push(row(
        "worktrees.auto_gc.min_interval_secs",
        "worktrees.auto_gc.min_interval_secs",
        C::Advanced,
        "Worktree GC interval (s)",
        "Minimum seconds between successful auto-GC runs (60-604800).",
        &["worktree", "gc", "interval"],
        RowKindDef::Int {
            default: 21600,
            min: 60,
            max: 604800,
        },
    ));
    rows.push(row(
        "worktrees.auto_gc.dry_run",
        "worktrees.auto_gc.dry_run",
        C::Advanced,
        "Worktree GC dry run",
        "Count worktrees old enough to delete without deleting them.",
        &["worktree", "gc", "dry", "run"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "worktrees.auto_gc.include_orphan_snapshots",
        "worktrees.auto_gc.include_orphan_snapshots",
        C::Advanced,
        "Prune orphan snapshots",
        "Also prune orphaned snapshots during auto-GC (Linux only).",
        &["worktree", "gc", "snapshot"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "worktrees.auto_gc.include_rebuild",
        "worktrees.auto_gc.include_rebuild",
        C::Advanced,
        "Rebuild worktree index",
        "Also rebuild discovery and scrub stale worktree entries during auto-GC.",
        &["worktree", "gc", "rebuild"],
        RowKindDef::Bool { default: false },
    ));
    rows.push(row(
        "worktrees.auto_gc.rebuild_min_interval_secs",
        "worktrees.auto_gc.rebuild_min_interval_secs",
        C::Advanced,
        "Worktree rebuild interval (s)",
        "Minimum seconds between auto-GC rebuilds.",
        &["worktree", "gc", "rebuild", "interval"],
        RowKindDef::Int {
            default: 86400,
            min: 60,
            max: 604800,
        },
    ));
}
fn file_acceleration_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "file_acceleration.routes",
        "file_acceleration.routes",
        C::Advanced,
        "File acceleration routes",
        "Route override passed to the installed file accelerator.",
        &["file", "acceleration", "routes", "speed"],
        RowKindDef::Text {
            default: "",
            validator: StringValidator::Any,
        },
    ));
}

fn compat_rows(rows: &mut Vec<ConfigRowDef>) {
    use SettingCategory as C;
    rows.push(row(
        "compat.cursor.skills",
        "extensions.compat.cursor.skills",
        C::Advanced,
        "Cursor compatibility: skills",
        "Scan Cursor skills sources.",
        &["cursor", "compat", "skills"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.cursor.rules",
        "extensions.compat.cursor.rules",
        C::Advanced,
        "Cursor compatibility: rules",
        "Scan Cursor rules sources.",
        &["cursor", "compat", "rules"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.cursor.agents",
        "extensions.compat.cursor.agents",
        C::Advanced,
        "Cursor compatibility: agents",
        "Scan Cursor agents sources.",
        &["cursor", "compat", "agents"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.cursor.mcps",
        "extensions.compat.cursor.mcps",
        C::Advanced,
        "Cursor compatibility: mcps",
        "Scan Cursor mcps sources.",
        &["cursor", "compat", "mcps"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.cursor.hooks",
        "extensions.compat.cursor.hooks",
        C::Advanced,
        "Cursor compatibility: hooks",
        "Scan Cursor hooks sources.",
        &["cursor", "compat", "hooks"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.cursor.sessions",
        "extensions.compat.cursor.sessions",
        C::Advanced,
        "Cursor compatibility: sessions",
        "Scan Cursor sessions sources.",
        &["cursor", "compat", "sessions"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.skills",
        "extensions.compat.claude.skills",
        C::Advanced,
        "Claude compatibility: skills",
        "Scan Claude skills sources.",
        &["claude", "compat", "skills"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.rules",
        "extensions.compat.claude.rules",
        C::Advanced,
        "Claude compatibility: rules",
        "Scan Claude rules sources.",
        &["claude", "compat", "rules"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.agents",
        "extensions.compat.claude.agents",
        C::Advanced,
        "Claude compatibility: agents",
        "Scan Claude agents sources.",
        &["claude", "compat", "agents"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.mcps",
        "extensions.compat.claude.mcps",
        C::Advanced,
        "Claude compatibility: mcps",
        "Scan Claude mcps sources.",
        &["claude", "compat", "mcps"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.hooks",
        "extensions.compat.claude.hooks",
        C::Advanced,
        "Claude compatibility: hooks",
        "Scan Claude hooks sources.",
        &["claude", "compat", "hooks"],
        RowKindDef::Bool { default: true },
    ));
    rows.push(row(
        "compat.claude.sessions",
        "extensions.compat.claude.sessions",
        C::Advanced,
        "Claude compatibility: sessions",
        "Scan Claude sessions sources.",
        &["claude", "compat", "sessions"],
        RowKindDef::Bool { default: true },
    ));
}

fn row(
    key: SettingKey,
    json_path: &'static str,
    category: SettingCategory,
    label: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    kind: RowKindDef,
) -> ConfigRowDef {
    ConfigRowDef {
        key,
        json_path,
        category,
        owner: SettingOwner::Shell,
        label,
        description,
        keywords,
        kind,
    }
}
