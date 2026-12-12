use super::super::load::load_config_from_toml;
use super::super::mcp::McpConfig;
use super::super::settings_writes::{
    write_dashboard_preview, write_feature_override, write_hop_enabled, write_model_context_window,
    write_notifications_keep_awake,
};
use super::*;
use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use xai_grok_config::mcp_servers::parse_mcp_config_with_oauth;
/// First-run `ensure` creates a 0-byte `$GROK_HOME/config.json`.
/// Empty and whitespace-only files must parse as an empty table so the first settings write is not "refusing to overwrite unparseable".
/// Non-empty garbage still refuses.
#[test]
fn parse_existing_config_blank_is_empty_table_not_unparseable() {
    let path = Path::new("config.json");
    for blank in ["", "   ", "\n", "\n\t  \n", " \r\n "] {
        let v = parse_existing_config(path, blank)
            .unwrap_or_else(|e| panic!("blank {blank:?} must be an empty table, got {e}"));
        assert_eq!(
            v,
            TomlValue::Table(TomlMap::new()),
            "blank {blank:?} must be an empty table"
        );
    }
    let parsed = parse_existing_config(path, r#"{"ui": {"yolo": true}}"#).unwrap();
    assert_eq!(
        parsed
            .get("ui")
            .and_then(|u| u.get("yolo"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(
        parse_existing_config(path, "this is {not valid json\n").is_err(),
        "non-empty unparseable JSON must still be refused"
    );
}
/// The `[toolset.ask_user_question]` settings write merges only that sub-table.
/// The toggled field lands, hand-written sibling keys survive, and no other `[toolset]` defaults (bash/web_search) are splatted into the user file.
/// All-None leaves the file untouched.
#[test]
fn ask_user_question_merge_writes_subtable_without_splatting_toolset() {
    let root_val: TomlValue =
        toml::from_str("[toolset.ask_user_question]\ntimeout_secs = 30\n").unwrap();
    let mut root = root_val.as_table().unwrap().clone();
    let ask = crate::tools::config::AskUserQuestionToolConfig {
        timeout_enabled: Some(false),
        ..Default::default()
    };
    merge_ask_user_question_section(&mut root, &ask);
    let toolset = root.get("toolset").and_then(|v| v.as_table()).unwrap();
    assert_eq!(toolset.len(), 1, "only ask_user_question may be written");
    let ask_tbl = toolset
        .get("ask_user_question")
        .and_then(|v| v.as_table())
        .unwrap();
    assert_eq!(
        ask_tbl.get("timeout_enabled").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        ask_tbl.get("timeout_secs").and_then(|v| v.as_integer()),
        Some(30),
        "hand-written sibling keys must survive the merge"
    );
    let reparsed = load_config_from_toml(&TomlValue::Table(root.clone()));
    assert_eq!(reparsed.ask_user_question.timeout_enabled, Some(false));
    assert_eq!(reparsed.ask_user_question.timeout_secs, Some(30));
    let mut empty_root: TomlMap<String, TomlValue> = TomlMap::new();
    merge_ask_user_question_section(
        &mut empty_root,
        &crate::tools::config::AskUserQuestionToolConfig::default(),
    );
    assert!(
        empty_root.is_empty(),
        "all-None must not create an empty [toolset] header"
    );
    let mut scalar_root: TomlMap<String, TomlValue> = TomlMap::new();
    scalar_root.insert("toolset".into(), TomlValue::String("bogus".into()));
    merge_ask_user_question_section(&mut scalar_root, &ask);
    assert_eq!(
        scalar_root
            .get("toolset")
            .and_then(|v| v.get("ask_user_question"))
            .and_then(|a| a.get("timeout_enabled"))
            .and_then(|v| v.as_bool()),
        Some(false),
        "scalar [toolset] must be replaced so the write lands"
    );
}
/// The `[telemetry]` write merges only `trace_upload`: hand-written sibling telemetry keys survive, and an all-None config leaves the section alone.
#[test]
fn telemetry_merge_writes_trace_upload_without_splatting_section() {
    let root_val: TomlValue =
        toml::from_str("[telemetry]\ncustom_telemetry_flag = true\n").unwrap();
    let mut root = root_val.as_table().unwrap().clone();
    let telemetry = super::super::mcp::TelemetryPersistConfig {
        trace_upload: Some(true),
    };
    merge_section(&mut root, "telemetry", &telemetry);
    let section = root.get("telemetry").and_then(|v| v.as_table()).unwrap();
    assert_eq!(
        section.get("trace_upload").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        section
            .get("custom_telemetry_flag")
            .and_then(|v| v.as_bool()),
        Some(true),
        "hand-written sibling keys must survive the merge"
    );
    let reparsed = load_config_from_toml(&TomlValue::Table(root.clone()));
    assert_eq!(reparsed.telemetry.trace_upload, Some(true));
    let untouched_val: TomlValue = toml::from_str("[telemetry]\nevents_url = \"x\"\n").unwrap();
    let mut untouched = untouched_val.as_table().unwrap().clone();
    merge_section(
        &mut untouched,
        "telemetry",
        &super::super::mcp::TelemetryPersistConfig::default(),
    );
    assert_eq!(
        untouched
            .get("telemetry")
            .and_then(|v| v.get("events_url"))
            .and_then(|v| v.as_str()),
        Some("x"),
        "all-None must leave the existing section untouched"
    );
}
/// The `[features]` write merges only `feedback_trace_card`.
/// Hand-written sibling feature keys survive, and an all-None config leaves the section alone.
#[test]
fn features_merge_writes_feedback_trace_card_without_splatting_section() {
    let root_val: TomlValue = toml::from_str("[features]\nweb_fetch = true\n").unwrap();
    let mut root = root_val.as_table().unwrap().clone();
    let features = super::super::mcp::FeaturesPersistConfig {
        feedback_trace_card: Some(false),
    };
    merge_section(&mut root, "features", &features);
    let section = root.get("features").and_then(|v| v.as_table()).unwrap();
    assert_eq!(
        section.get("feedback_trace_card").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        section.get("web_fetch").and_then(|v| v.as_bool()),
        Some(true),
        "hand-written sibling keys must survive the merge"
    );
    let reparsed = load_config_from_toml(&TomlValue::Table(root.clone()));
    assert_eq!(reparsed.features.feedback_trace_card, Some(false));
    let untouched_val: TomlValue = toml::from_str("[features]\nvoice_mode = false\n").unwrap();
    let mut untouched = untouched_val.as_table().unwrap().clone();
    merge_section(
        &mut untouched,
        "features",
        &super::super::mcp::FeaturesPersistConfig::default(),
    );
    assert_eq!(
        untouched
            .get("features")
            .and_then(|v| v.get("voice_mode"))
            .and_then(|v| v.as_bool()),
        Some(false),
        "all-None must leave the existing section untouched"
    );
}
#[test]
fn transport_oauth_client_id_takes_priority_over_block() {
    let json = r#"{
            "mcpServers": {
                "svc": {
                    "type": "http",
                    "url": "https://svc.example/mcp",
                    "oauth_client_id": "transport-client",
                    "oauth": { "clientId": "block-client" }
                }
            }
        }"#;
    let config: McpConfig = serde_json::from_str(json).expect("parse .mcp.json");
    let svc = config.mcp_servers.get("svc").unwrap();
    let oauth = svc.oauth_config().expect("oauth_config");
    assert_eq!(oauth.client_id.as_deref(), Some("transport-client"));
}
#[test]
fn parse_mcp_config_with_oauth_extracts_byo_client_id() {
    let json = r#"{
            "mcpServers": {
                "slack": {
                    "type": "http",
                    "url": "https://mcp.slack.example/mcp",
                    "oauth": { "clientId": "slack-byo-client" }
                },
                "plain": {
                    "type": "http",
                    "url": "https://plain.example/mcp"
                }
            }
        }"#;
    let config: McpConfig = serde_json::from_str(json).expect("parse .mcp.json");
    let (servers, oauth) = parse_mcp_config_with_oauth(&config, "test", &|s| s.to_string());
    assert_eq!(servers.len(), 2);
    assert_eq!(oauth.len(), 1);
    assert_eq!(
        oauth.get("slack").unwrap().client_id.as_deref(),
        Some("slack-byo-client")
    );
    assert!(!oauth.contains_key("plain"));
}
/// The merge recurses into nested tables and only ever inserts.
/// A key inside `[ui.status_line]` that this build does not model is therefore not at risk from a settings write.
/// The status-line parser relies on this: it reports an unknown key rather than refusing to persist the section over it.
#[test]
fn merge_section_preserves_unmodeled_fields_inside_a_nested_table() {
    let mut table = TomlMap::new();
    let mut status_line = TomlMap::new();
    status_line.insert("type".into(), TomlValue::String("builtin".into()));
    status_line.insert("colour".into(), TomlValue::String("red".into()));
    let mut ui = TomlMap::new();
    ui.insert("status_line".into(), TomlValue::Table(status_line));
    table.insert("ui".into(), TomlValue::Table(ui));
    let cfg = crate::agent::config::UiConfig {
        status_line: xai_grok_status_line::test_support::StatusLineConfigFixture::from_kind(
            xai_grok_status_line::StatusLineType::Command,
        )
        .with_command("~/status_line.sh")
        .into_config(),
        ..Default::default()
    };
    merge_section(&mut table, "ui", &cfg);
    let written = table
        .get("ui")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("status_line"))
        .and_then(|v| v.as_table())
        .expect("the section survives");
    assert_eq!(
        written.get("colour").and_then(|v| v.as_str()),
        Some("red"),
        "a key this build does not model must survive a write of the ones it does"
    );
    assert_eq!(
        written.get("type").and_then(|v| v.as_str()),
        Some("command")
    );
}
#[test]
fn merge_section_preserves_unmodeled_fields() {
    let mut table = TomlMap::new();
    let mut ui = TomlMap::new();
    ui.insert("show_timestamps".into(), TomlValue::Boolean(true));
    ui.insert(
        "auto_dark_theme".into(),
        TomlValue::String("tokyonight".into()),
    );
    ui.insert("custom_user_key".into(), TomlValue::Integer(42));
    table.insert("ui".into(), TomlValue::Table(ui));
    let cfg = crate::agent::config::UiConfig::default();
    merge_section(&mut table, "ui", &cfg);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(true),
        "pre-existing show_timestamps should survive merge with default struct"
    );
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight"),
        "pre-existing auto_dark_theme should survive merge with default struct"
    );
    assert_eq!(
        ui.get("custom_user_key").and_then(|v| v.as_integer()),
        Some(42),
        "truly unmodeled user-added key should survive merge"
    );
}
#[test]
fn merge_section_nested_display_refresh_preserves_future_knob() {
    let mut table = TomlMap::new();
    let mut ui = TomlMap::new();
    let mut dr = TomlMap::new();
    dr.insert("probe_enabled".into(), TomlValue::Boolean(true));
    dr.insert("future_knob".into(), TomlValue::Integer(42));
    ui.insert("display_refresh".into(), TomlValue::Table(dr));
    table.insert("ui".into(), TomlValue::Table(ui));
    let mut cfg = crate::agent::config::UiConfig::default();
    cfg.display_refresh.probe_enabled = Some(false);
    merge_section(&mut table, "ui", &cfg);
    let nested = table
        .get("ui")
        .and_then(|v| v.as_table())
        .and_then(|u| u.get("display_refresh"))
        .and_then(|v| v.as_table())
        .expect("display_refresh table");
    assert_eq!(
        nested.get("probe_enabled").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        nested.get("future_knob").and_then(|v| v.as_integer()),
        Some(42),
        "unknown nested keys must survive shallow-looking settings writes"
    );
}
#[test]
fn merge_section_updates_modeled_fields_preserving_unmodeled() {
    let mut table = TomlMap::new();
    let mut ui = TomlMap::new();
    ui.insert("yolo".into(), TomlValue::Boolean(false));
    ui.insert("show_timestamps".into(), TomlValue::Boolean(true));
    ui.insert(
        "auto_light_theme".into(),
        TomlValue::String("grokday".into()),
    );
    table.insert("ui".into(), TomlValue::Table(ui));
    let cfg = crate::agent::config::UiConfig {
        yolo: true,
        ..Default::default()
    };
    merge_section(&mut table, "ui", &cfg);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("yolo").and_then(|v| v.as_bool()),
        Some(true),
        "modeled field yolo should be updated"
    );
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(true),
        "pre-existing field not in serialized output should be preserved"
    );
    assert_eq!(
        ui.get("auto_light_theme").and_then(|v| v.as_str()),
        Some("grokday"),
        "pre-existing field not in serialized output should be preserved"
    );
}
#[test]
fn merge_section_creates_new_section() {
    let mut table = TomlMap::new();
    assert!(table.get("ui").is_none());
    let cfg = crate::agent::config::UiConfig {
        yolo: true,
        ..Default::default()
    };
    merge_section(&mut table, "ui", &cfg);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(ui.get("yolo").and_then(|v| v.as_bool()), Some(true));
}
/// A default `SessionConfig` save must not write `load_envrc`; a stray `true` would override a managed-config `load_envrc = false`.
/// `load_envrc` is `Option<bool>` with `skip_serializing_if`, so a field the user never set stays off disk.
#[test]
fn merge_section_session_default_does_not_leak_load_envrc() {
    let mut table = TomlMap::new();
    assert!(table.get("session").is_none());
    let cfg = crate::agent::config::SessionConfig::default();
    merge_section(&mut table, "session", &cfg);
    if let Some(session) = table.get("session").and_then(|v| v.as_table()) {
        assert!(
            session.get("load_envrc").is_none(),
            "PR 12 R1 Bug 1: pager-side save with default SessionConfig must \
             NOT serialize load_envrc — that would override managed-config \
             policy. Found: {:?}",
            session.get("load_envrc"),
        );
        assert!(
            session.get("auto_compact_threshold_percent").is_none(),
            "default auto_compact_threshold_percent must not be serialized either"
        );
    }
}
/// Companion to the above: the user explicitly commits a non-default `auto_compact_threshold_percent`.
/// The field is serialized but `load_envrc` (still default None) is NOT.
/// Pins the asymmetry: committing one [session] field does not "claim" the rest.
#[test]
fn merge_section_session_explicit_value_does_not_drag_load_envrc() {
    let mut table = TomlMap::new();
    let mut session = TomlMap::new();
    session.insert("load_envrc".into(), TomlValue::Boolean(false));
    table.insert("session".into(), TomlValue::Table(session));
    let cfg = crate::agent::config::SessionConfig {
        auto_compact_threshold_percent: Some(70),
        load_envrc: None,
    };
    merge_section(&mut table, "session", &cfg);
    let session = table.get("session").unwrap().as_table().unwrap();
    assert_eq!(
        session
            .get("auto_compact_threshold_percent")
            .and_then(|v| v.as_integer()),
        Some(70),
    );
    assert_eq!(
        session.get("load_envrc").and_then(|v| v.as_bool()),
        Some(false),
        "pre-existing load_envrc must survive a partial settings save"
    );
}
/// Follow-on: the user DOES explicitly set `load_envrc = false` via TOML. The value round-trips correctly through `load_config_from_toml`, a mutation, and `merge_section`.
/// `None` means "absent on disk"; `Some(false)` means "user explicitly disabled". The distinction must survive a save.
#[test]
fn session_load_envrc_explicit_false_round_trips() {
    let raw_config: TomlValue = toml::from_str(
        r#"
            [session]
            load_envrc = false
            "#,
    )
    .unwrap();
    let cfg = load_config_from_toml(&raw_config);
    assert_eq!(
        cfg.session.load_envrc,
        Some(false),
        "explicit load_envrc = false on disk must load as Some(false), not None"
    );
    let mut table = TomlMap::new();
    merge_section(&mut table, "session", &cfg.session);
    let session = table.get("session").unwrap().as_table().unwrap();
    assert_eq!(
        session.get("load_envrc").and_then(|v| v.as_bool()),
        Some(false),
        "explicit load_envrc = false must survive a save"
    );
}
#[test]
fn merge_section_empty_struct_preserves_existing_section() {
    let mut table = TomlMap::new();
    let mut harness = TomlMap::new();
    harness.insert("custom_key".into(), TomlValue::Boolean(true));
    harness.insert("another_key".into(), TomlValue::String("value".into()));
    table.insert("harness".into(), TomlValue::Table(harness));
    let cfg = crate::agent::config::HarnessConfig::default();
    merge_section(&mut table, "harness", &cfg);
    let harness = table.get("harness").unwrap().as_table().unwrap();
    assert_eq!(
        harness.get("custom_key").and_then(|v| v.as_bool()),
        Some(true),
        "existing fields must survive when struct serializes empty"
    );
    assert_eq!(
        harness.get("another_key").and_then(|v| v.as_str()),
        Some("value"),
    );
}
#[test]
fn keep_awake_writer_replaces_sleep_prevention_and_keeps_other_notification_keys() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{ "ui": { "theme": "dark", "notifications": { "method": "bel", "sleep_prevention": false } } }"#,
    )
    .unwrap();
    write_notifications_keep_awake(&path, "always", atomic_write_follow_bound).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
        .expect("config.json stays parseable");
    let notifications = &saved["ui"]["notifications"];
    assert_eq!(
        notifications
            .get("keep_awake")
            .and_then(serde_json::Value::as_str),
        Some("always")
    );
    assert!(
        notifications.get("sleep_prevention").is_none(),
        "the legacy key and keep_awake together fail the whole ui.notifications object"
    );
    assert_eq!(
        notifications
            .get("method")
            .and_then(serde_json::Value::as_str),
        Some("bel")
    );
    assert_eq!(
        saved["ui"].get("theme").and_then(serde_json::Value::as_str),
        Some("dark")
    );
}
#[test]
fn keep_awake_writer_creates_the_section_in_an_empty_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, "").unwrap();
    write_notifications_keep_awake(&path, "never", atomic_write_follow_bound).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
        .expect("config.json stays parseable");
    assert_eq!(
        saved["ui"]["notifications"]
            .get("keep_awake")
            .and_then(serde_json::Value::as_str),
        Some("never")
    );
}
#[test]
fn dashboard_preview_writer_accepts_loader_syntax_and_preserves_other_fields() {
    for input in [
        "",
        r#"{"ui": {"dashboard_preview": true, "custom": 42}}"#,
        r#"
{
    "ui": {
        "dashboard_preview": true,
        "custom": 42
    }
}
"#,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        std::fs::write(&path, input).unwrap();
        for value in [false, true] {
            write_dashboard_preview(&path, value, atomic_write_follow_bound).unwrap();
            let saved = xai_grok_config::load_toml_file(&path).unwrap();
            assert_eq!(
                saved
                    .get("ui")
                    .and_then(|ui| ui.get("dashboard_preview"))
                    .and_then(toml::Value::as_bool),
                Some(value)
            );
            if !input.is_empty() {
                assert_eq!(
                    saved
                        .get("ui")
                        .and_then(|ui| ui.get("custom"))
                        .and_then(toml::Value::as_integer),
                    Some(42)
                );
            }
        }
    }
}
#[test]
fn dashboard_preview_writer_preserves_invalid_files_and_identifies_the_error() {
    for (input, operation) in [
        (r#"{"ui""#, "parse"),
        (r#"{"ui": false}"#, "`ui` must be an object"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        std::fs::write(&path, input).unwrap();
        let error = write_dashboard_preview(&path, false, atomic_write_follow_bound)
            .unwrap_err()
            .to_string();
        assert!(error.contains(operation), "{error}");
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        if operation == "parse" {
            assert!(error.contains("line 1, column"), "{error}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), input);
    }
}
#[test]
fn dashboard_preview_writer_read_error_names_the_path() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::create_dir(&path).unwrap();
    let cause = read_follow_bound(&path).unwrap_err().to_string();
    let error = write_dashboard_preview(&path, false, atomic_write_follow_bound)
        .unwrap_err()
        .to_string();
    assert!(error.contains("read"), "{error}");
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert!(error.contains(&cause), "{error}");
    assert!(path.is_dir());
}
#[test]
fn dashboard_preview_write_failure_preserves_existing_config() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    let input = r#"{"ui": {"dashboard_preview": true}}"#;
    std::fs::write(&path, input).unwrap();
    let error = write_dashboard_preview(&path, false, |destination, _bound, content| {
        assert_eq!(destination, path);
        let parsed: serde_json::Value = serde_json::from_str(content).unwrap();
        assert_eq!(
            parsed
                .get("ui")
                .and_then(|ui| ui.get("dashboard_preview"))
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        Err(std::io::Error::other("disk full"))
    })
    .unwrap_err()
    .to_string();
    assert!(error.contains("write"), "{error}");
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert!(error.contains("disk full"), "{error}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), input);
}
#[cfg(unix)]
#[test]
fn dashboard_preview_writer_refuses_a_retargeted_symlink() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.json");
    let second = directory.path().join("second.json");
    let slot = directory.path().join("config.json");
    let first_content = r#"{"ui": {"dashboard_preview": true, "custom": 1}}"#;
    let second_content = r#"{"ui": {"dashboard_preview": true, "custom": 2}}"#;
    std::fs::write(&first, first_content).unwrap();
    std::fs::write(&second, second_content).unwrap();
    symlink(&first, &slot).unwrap();
    let error = write_dashboard_preview(&slot, false, |slot, bound, content| {
        std::fs::remove_file(slot).unwrap();
        symlink(&second, slot).unwrap();
        atomic_write_follow_bound(slot, bound, content)
    })
    .unwrap_err()
    .to_string();
    assert!(error.contains("changed"), "{error}");
    assert_eq!(first_content, std::fs::read_to_string(&first).unwrap());
    assert_eq!(second_content, std::fs::read_to_string(&second).unwrap());
    assert_eq!(second, std::fs::read_link(&slot).unwrap());
}
/// `Some` inserts or replaces the key, `None` deletes it (and an emptied `[features]` table), and sibling keys survive every step.
#[test]
fn feature_override_writer_inserts_replaces_and_removes_the_key() {
    use crate::agent::config::Feature;
    let feature = Feature::SubagentModelInheritance;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, r#"{"features": {"web_fetch": true}}"#).unwrap();
    let read_features = |path: &std::path::Path| -> Option<TomlValue> {
        xai_grok_config::load_toml_file(path)
            .unwrap()
            .get("features")
            .cloned()
    };
    for value in [Some(true), Some(false), None] {
        write_feature_override(&path, feature, value, atomic_write_follow_bound).unwrap();
        let features = read_features(&path).expect("sibling key keeps the table");
        assert_eq!(
            value,
            features.get(feature.key()).and_then(TomlValue::as_bool)
        );
        assert_eq!(
            Some(true),
            features.get("web_fetch").and_then(TomlValue::as_bool)
        );
    }
    std::fs::write(&path, "").unwrap();
    write_feature_override(&path, feature, Some(true), atomic_write_follow_bound).unwrap();
    assert_eq!(
        Some(true),
        read_features(&path).and_then(|f| f.get(feature.key()).and_then(TomlValue::as_bool))
    );
    write_feature_override(&path, feature, None, atomic_write_follow_bound).unwrap();
    assert_eq!(
        None,
        read_features(&path),
        "an emptied [features] table is dropped"
    );
}
/// The toggle a user makes in the hops dialog is what the next config load routes by.
#[test]
fn hop_toggle_write_changes_the_route_the_loader_resolves() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"models": {"providers": {"openrouter": {
            "base_url": "https://openrouter.ai/api/v1",
            "hops": [
                {"id": "nas", "kind": "relay", "optional": true, "base_url": "http://nas.lan:8317",
                 "routes": {"bifrost": "bifrost", "edge": "edge"}},
                {"id": "bifrost", "optional": true, "base_url": "http://bifrost.lan:8080/v1"},
                {"id": "edge", "base_url": "http://edge.lan/v1"}
            ]}}}}"#,
    )
    .unwrap();
    let entry_url = || -> String {
        let raw = xai_grok_config::load_toml_file(&path).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        crate::agent::model_route::route_view("openrouter", &cfg.model_providers["openrouter"])
            .unwrap()
            .entry_url
    };
    assert_eq!(entry_url(), "http://nas.lan:8317/bifrost/v1");

    write_hop_enabled(&path, "openrouter", "nas", false, atomic_write_follow_bound).unwrap();
    assert_eq!(entry_url(), "http://bifrost.lan:8080/v1");

    write_hop_enabled(
        &path,
        "openrouter",
        "bifrost",
        false,
        atomic_write_follow_bound,
    )
    .unwrap();
    assert_eq!(entry_url(), "http://edge.lan/v1");

    write_hop_enabled(&path, "openrouter", "nas", true, atomic_write_follow_bound).unwrap();
    assert_eq!(entry_url(), "http://nas.lan:8317/edge/v1");

    let refused = write_hop_enabled(
        &path,
        "openrouter",
        "edge",
        false,
        atomic_write_follow_bound,
    )
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("not optional"),
        "{refused:#}"
    );
    let missing = write_hop_enabled(
        &path,
        "openrouter",
        "absent",
        false,
        atomic_write_follow_bound,
    )
    .unwrap_err();
    assert!(
        format!("{missing:#}").contains("no hop `absent`"),
        "{missing:#}"
    );
    let no_provider =
        write_hop_enabled(&path, "other", "nas", false, atomic_write_follow_bound).unwrap_err();
    assert!(
        format!("{no_provider:#}").contains("not in the user config"),
        "{no_provider:#}"
    );
}

#[test]
fn model_context_window_write_round_trips_through_the_loader() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"models": {"definitions": {"gw/big-one": {"name": "Big"}, "other": {"context_window": 9000}}}}"#,
    )
    .unwrap();
    let read =
        |path: &std::path::Path| -> TomlValue { xai_grok_config::load_toml_file(path).unwrap() };
    let window_of = |key: &str| -> Option<u64> {
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&read(&path)).unwrap();
        cfg.config_models.get(key).and_then(|m| m.context_window)
    };
    write_model_context_window(
        &path,
        "gw/big-one",
        Some(350_000),
        atomic_write_follow_bound,
    )
    .unwrap();
    assert_eq!(window_of("gw/big-one"), Some(350_000));
    assert_eq!(window_of("other"), Some(9000), "other blocks are untouched");

    write_model_context_window(&path, "gw/big-one", None, atomic_write_follow_bound).unwrap();
    assert_eq!(window_of("gw/big-one"), None);
    assert_eq!(
        read(&path)["model"]["gw/big-one"]["name"].as_str(),
        Some("Big"),
        "a block with other keys keeps them"
    );

    write_model_context_window(&path, "fresh", Some(1000), atomic_write_follow_bound).unwrap();
    write_model_context_window(&path, "fresh", None, atomic_write_follow_bound).unwrap();
    assert!(
        read(&path)["model"].get("fresh").is_none(),
        "an emptied block is dropped"
    );
}

/// The full read/write/read cycle of the settings UI's removal, on a real
/// `$GROK_HOME`. The effective config must surface a lone `context_window`
/// block under `model`. The removal write must take it back out. The
/// settings chooser reads its limits from the effective config, so a block
/// that never surfaces there makes every removal gesture a silent no-op.
#[test]
fn effective_config_surfaces_and_loses_a_user_context_window_block() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let key = "pazer/sgl/Qwen3.8-Flash-Next OrcaRouter-Uncensored";
    std::fs::write(
        home.join("config.json"),
        format!(r#"{{"models": {{"definitions": {{"{key}": {{"context_window": 512000}}}}}}}}"#),
    )
    .unwrap();
    // Run under a test filter so no other test in this process reads. GROK_HOME.
    unsafe { std::env::set_var("GROK_HOME", home) };

    let window_of = |root: &toml::Value| -> Option<i64> {
        root.get("model")?
            .get(key)?
            .get("context_window")?
            .as_integer()
    };
    let before = super::super::load_effective_config().unwrap();
    assert_eq!(
        window_of(&before),
        Some(512_000),
        "the user's block must surface in the effective config"
    );

    write_model_context_window(
        &home.join("config.json"),
        key,
        None,
        atomic_write_follow_bound,
    )
    .unwrap();
    let after = super::super::load_effective_config().unwrap();
    assert_eq!(
        window_of(&after),
        None,
        "the removal must reach the effective config"
    );
}

/// Removal of a real-world key: slashes, dots and a space, in a block whose
/// only key is the window. The lone block goes, siblings and `models.default`
/// survive byte-intact.
#[test]
fn model_context_window_removal_drops_a_lone_block_with_a_spaced_key() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    let key = "pazer/sgl/Qwen3.8-Flash-Next OrcaRouter-Uncensored";
    std::fs::write(
        &path,
        format!(
            r#"{{"models": {{"default": "pazer/x", "definitions": {{"{key}": {{"context_window": 512000}}, "qwen38-27b-sglang": {{"model": "qwen3.8-27b", "context_window": 204800}}}}}}}}"#
        ),
    )
    .unwrap();
    write_model_context_window(&path, key, None, atomic_write_follow_bound).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        raw["models"]["definitions"].get(key).is_none(),
        "the emptied block is gone: {raw}"
    );
    assert_eq!(
        raw["models"]["definitions"]["qwen38-27b-sglang"]["context_window"],
        204800
    );
    assert_eq!(raw["models"]["default"], "pazer/x");
}
#[test]
fn unrelated_ui_write_preserves_managed_dashboard_preview_default() {
    let mut managed: TomlValue = toml::from_str(
        r#"
[ui]
dashboard_preview = false
"#,
    )
    .unwrap();
    let mut user = TomlMap::new();
    let mut config = load_config_from_toml(&TomlValue::Table(user.clone()));
    assert!(config.ui.dashboard_preview.is_none());
    config.ui.show_timestamps = Some(false);
    merge_section(&mut user, "ui", &config.ui);
    assert!(
        user.get("ui")
            .and_then(|ui| ui.get("dashboard_preview"))
            .is_none()
    );
    merge_toml_tables(managed.as_table_mut().unwrap(), user);
    let effective = load_config_from_toml(&managed);
    assert!(!effective.ui.dashboard_preview_enabled());
    assert_eq!(effective.ui.show_timestamps, Some(false));
}
#[test]
fn ui_config_round_trip_preserves_pager_fields() {
    let toml_str = r#"
[ui]
yolo = true
show_timestamps = false
dashboard_preview = false
auto_dark_theme = "tokyonight"
auto_light_theme = "grokday"
"#;
    let root: TomlValue = toml::from_str(toml_str).unwrap();
    let cfg = load_config_from_toml(&root);
    assert!(cfg.ui.yolo);
    assert_eq!(cfg.ui.show_timestamps, Some(false));
    assert!(!cfg.ui.dashboard_preview_enabled());
    assert_eq!(cfg.ui.auto_dark_theme.as_deref(), Some("tokyonight"));
    assert_eq!(cfg.ui.auto_light_theme.as_deref(), Some("grokday"));
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight")
    );
    assert_eq!(
        ui.get("auto_light_theme").and_then(|v| v.as_str()),
        Some("grokday")
    );
    assert_eq!(ui.get("yolo").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        ui.get("dashboard_preview").and_then(|v| v.as_bool()),
        Some(false)
    );
}
#[test]
fn ui_config_hunk_tracker_mode_round_trips() {
    let root: TomlValue = toml::from_str("[ui]\nhunk_tracker_mode = \"off\"\n").unwrap();
    let cfg = load_config_from_toml(&root);
    assert_eq!(cfg.ui.hunk_tracker_mode.as_deref(), Some("off"));
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("hunk_tracker_mode").and_then(|v| v.as_str()),
        Some("off")
    );
    let serialized = TomlValue::try_from(crate::agent::config::UiConfig::default()).unwrap();
    assert!(
        serialized
            .as_table()
            .unwrap()
            .get("hunk_tracker_mode")
            .is_none(),
        "hunk_tracker_mode=None must not appear in serialized output"
    );
}
#[test]
fn ui_config_serialization_behavior() {
    let cfg = crate::agent::config::UiConfig::default();
    let val = TomlValue::try_from(&cfg).unwrap();
    let table = val.as_table().unwrap();
    assert!(
        table.get("yolo").is_some(),
        "yolo must always serialize so revert-to-default persists"
    );
    assert!(
        table.get("compact_mode").is_some(),
        "compact_mode must always serialize so revert-to-default persists"
    );
    assert!(
        table.get("max_thoughts_width").is_some(),
        "max_thoughts_width must always serialize so revert-to-default persists"
    );
    assert!(
        table.get("show_timestamps").is_none(),
        "show_timestamps=None should not appear in serialized output"
    );
    assert!(
        table.get("auto_dark_theme").is_none(),
        "auto_dark_theme=None should not appear in serialized output"
    );
    assert!(
        table.get("theme").is_none(),
        "theme=None should not appear in serialized output"
    );
}
/// The settings-modal helpers in the parent module are 3-line wrappers around `update_config(|cfg| cfg.ui.<field> = ...)`.
/// To guard against future drift between the wrapper and the schema field, this test simulates each helper's closure against an in-memory `Config`. We deliberately avoid disk I/O so the test stays hermetic.
/// The pattern mirrors exactly what `update_config` does internally: `let mut cfg = load_config_from_toml(...); f(&mut cfg);`.
#[test]
fn merge_section_full_save_config_simulation() {
    let original = r#"
[ui]
show_timestamps = true
auto_dark_theme = "tokyonight"
auto_light_theme = "grokday"

[models]
default = "grok-3"

[cli]
auto_update = true
"#;
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.models.default = Some("grok-4".to_string());
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "cli", &cfg.cli);
    merge_section(&mut table, "models", &cfg.models);
    merge_section(&mut table, "ui", &cfg.ui);
    merge_section(&mut table, "harness", &cfg.harness);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight")
    );
    assert_eq!(
        ui.get("auto_light_theme").and_then(|v| v.as_str()),
        Some("grokday")
    );
    let models = table.get("models").unwrap().as_table().unwrap();
    assert_eq!(
        models.get("default").and_then(|v| v.as_str()),
        Some("grok-4")
    );
}
#[test]
fn merge_section_revert_to_default_overwrites_old_value() {
    let mut table = TomlMap::new();
    let mut ui = TomlMap::new();
    ui.insert("yolo".into(), TomlValue::Boolean(true));
    ui.insert("compact_mode".into(), TomlValue::Boolean(true));
    table.insert("ui".into(), TomlValue::Table(ui));
    let cfg = crate::agent::config::UiConfig::default();
    merge_section(&mut table, "ui", &cfg);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("yolo").and_then(|v| v.as_bool()),
        Some(false),
        "yolo=false must overwrite the old yolo=true"
    );
    assert_eq!(
        ui.get("compact_mode").and_then(|v| v.as_bool()),
        Some(false),
        "compact_mode=false must overwrite the old compact_mode=true"
    );
}
#[test]
fn merge_section_replaces_non_table_section() {
    let mut table = TomlMap::new();
    table.insert("ui".into(), TomlValue::String("garbage".into()));
    let cfg = crate::agent::config::UiConfig {
        yolo: true,
        ..Default::default()
    };
    merge_section(&mut table, "ui", &cfg);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("yolo").and_then(|v| v.as_bool()),
        Some(true),
        "non-table section should be replaced with proper table"
    );
}
#[test]
fn models_config_serializes_only_some_fields() {
    let m = crate::agent::config::ModelsConfig {
        default: Some("grok-3".to_string()),
        ..Default::default()
    };
    let v = TomlValue::try_from(&m).expect("serialize ModelsConfig");
    if let TomlValue::Table(t) = v {
        assert_eq!(t.len(), 1);
        assert!(t.contains_key("default"));
        assert!(!t.contains_key("web_search"));
        assert!(!t.contains_key("session_summary"));
        assert!(!t.contains_key("image_description"));
        assert!(!t.contains_key("hidden_models"));
        assert!(!t.contains_key("disabled_models"));
        assert!(!t.contains_key("allowed_models"));
        assert!(!t.contains_key("agent_type"));
        assert_eq!(t.get("default").and_then(|x| x.as_str()), Some("grok-3"));
    } else {
        panic!("expected table from serialization");
    }
}
/// Canonical list of every `Option<T>` field in [`CliConfig`].
/// Kept in one place so both serialization and merge-section tests automatically cover newly-added fields without copy-pasting assertion lists.
const CLI_CONFIG_OPTION_FIELDS: &[&str] = &[
    "auto_update",
    "dismissed_version",
    "installer",
    "npm_registry",
    "channel",
    "use_leader",
    "show_tips",
    "worktree_type",
    "session_registry",
    "minimum_version",
    "maximum_version",
    "required_minimum_version",
    "required_maximum_version",
];
/// Assert that every `CliConfig` `Option<T>` field NOT in `present` is absent from `table`.
fn assert_cli_option_fields_absent(table: &TomlMap<String, TomlValue>, present: &[&str]) {
    for field in CLI_CONFIG_OPTION_FIELDS {
        if !present.contains(field) {
            assert!(
                !table.contains_key(*field),
                "expected Option field `{field}` to be absent when not set",
            );
        }
    }
}
#[test]
fn cli_config_serializes_only_some_fields() {
    let c = crate::agent::config::CliConfig {
        auto_update: Some(true),
        channel: Some("beta".to_string()),
        ..Default::default()
    };
    let v = TomlValue::try_from(&c).expect("serialize CliConfig");
    if let TomlValue::Table(t) = v {
        assert_eq!(t.len(), 2);
        assert!(t.contains_key("auto_update"));
        assert!(t.contains_key("channel"));
        assert_cli_option_fields_absent(&t, &["auto_update", "channel"]);
        assert_eq!(t.get("auto_update").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(t.get("channel").and_then(|x| x.as_str()), Some("beta"));
    } else {
        panic!("expected table from serialization");
    }
}
#[test]
fn merge_section_cli_only_updates_set_fields_preserves_unmodeled() {
    let mut table = TomlMap::new();
    let mut cli = TomlMap::new();
    cli.insert("use_leader".into(), TomlValue::Boolean(true));
    cli.insert("show_tips".into(), TomlValue::Boolean(false));
    cli.insert(
        "custom_pager_key".into(),
        TomlValue::String("keep-this".into()),
    );
    table.insert("cli".into(), TomlValue::Table(cli));
    let cfg = crate::agent::config::CliConfig {
        auto_update: Some(false),
        dismissed_version: Some("v1.2.3".to_string()),
        ..Default::default()
    };
    merge_section(&mut table, "cli", &cfg);
    let c = table.get("cli").unwrap().as_table().unwrap();
    assert_eq!(c.get("auto_update").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(
        c.get("dismissed_version").and_then(|v| v.as_str()),
        Some("v1.2.3")
    );
    assert_eq!(c.get("use_leader").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(c.get("show_tips").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(
        c.get("custom_pager_key").and_then(|v| v.as_str()),
        Some("keep-this")
    );
    assert_cli_option_fields_absent(
        c,
        &[
            "auto_update",
            "dismissed_version",
            "use_leader",
            "show_tips",
        ],
    );
}
/// Every harness model slot survives the whole write path: the settings
/// modal's writer sets the field, `merge_section` serializes `[models]`. The
/// file is re-read, and the session's own resolver answers with the model
/// that was picked. Both halves are written independently — one match on
/// the slot id in `settings_writes`, another in modal's writer sets the
/// field, `merge_section` serializes `[models]`. The file is re-read, and the
/// session's own resolver answers with the model that was picked. Both halves
/// are written independently — one match on the slot id in
/// `settings_writes`, another in `Config::harness_model_from_config`. So
/// nothing else catches a pair that names different fields.
#[test]
fn every_harness_model_slot_round_trips_from_the_settings_write_to_the_resolver() {
    for slot in xai_grok_models::HARNESS_MODEL_SLOTS {
        let mut models = crate::agent::config::ModelsConfig::default();
        super::super::settings_writes::apply_harness_model(
            &mut models,
            slot.id,
            Some(format!("pinned-{}", slot.id)),
        );

        let mut root = TomlMap::new();
        merge_section(&mut root, "models", &models);
        let on_disk = toml::to_string_pretty(&TomlValue::Table(root)).unwrap();

        let reread: TomlValue = toml::from_str(&on_disk).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&reread)
            .unwrap_or_else(|e| panic!("`{}` wrote unparseable config: {e}", slot.id));
        assert_eq!(
            cfg.resolve_harness_model(slot.id).map(|r| r.value),
            Some(format!("pinned-{}", slot.id)),
            "`{}` was written to [models] as `{on_disk}` and did not resolve back",
            slot.id
        );
    }
}

/// A group write sets `[model_groups.<id>] model`, drops the members'
/// `[models]` pins, and resolves back for every member. A clear removes the
/// key and the empty tables.
#[test]
fn a_model_group_write_round_trips_to_the_resolver() {
    let mut root: TomlMap<String, TomlValue> =
        toml::from_str("[models]\nturn_summary = \"old\"\ngoal_planner = \"keep\"\n").unwrap();
    super::super::settings_writes::apply_model_group_model(&mut root, "summarization", "new")
        .unwrap();
    let models = root["models"].as_table().unwrap();
    assert!(!models.contains_key("turn_summary"), "a member pin must go");
    assert_eq!(models["goal_planner"].as_str(), Some("keep"));

    let reread = TomlValue::Table(root.clone());
    let cfg = crate::agent::config::Config::new_from_toml_cfg(&reread).unwrap();
    for slot in ["turn_summary", "session_summary"] {
        assert_eq!(
            cfg.resolve_harness_model(slot).map(|r| r.value),
            Some("new".to_owned()),
            "for {slot}"
        );
    }

    super::super::settings_writes::apply_model_group_model(&mut root, "summarization", "").unwrap();
    assert!(
        !root.contains_key("model_groups"),
        "a clear leaves no empty table"
    );

    let err =
        super::super::settings_writes::apply_model_group_model(&mut root, "nope", "m").unwrap_err();
    assert!(err.to_string().contains("unknown model group"), "{err}");
}

/// A subagent model write lands in `[subagents.models].<type>` and clears
/// back to no pin, pruning the empty tables.
#[test]
fn a_subagent_model_write_round_trips_to_the_resolver() {
    let mut root: TomlMap<String, TomlValue> = toml::from_str("").unwrap();
    super::super::settings_writes::apply_subagent_model(&mut root, "explore", "fast-model")
        .unwrap();
    let config = TomlValue::Table(root.clone());
    let resolved = crate::config::SubagentsConfig::resolve(None, &config);
    assert_eq!(
        resolved.models.get("explore").map(String::as_str),
        Some("fast-model")
    );
    assert!(!resolved.models.contains_key("plan"));

    super::super::settings_writes::apply_subagent_model(&mut root, "explore", "").unwrap();
    assert!(
        !root.contains_key("subagents"),
        "a clear leaves no empty table"
    );

    let mut quoted: TomlMap<String, TomlValue> = toml::from_str("").unwrap();
    super::super::settings_writes::apply_subagent_model(&mut quoted, "plugin:reviewer", "m")
        .unwrap();
    let config = TomlValue::Table(quoted);
    let resolved = crate::config::SubagentsConfig::resolve(None, &config);
    assert_eq!(
        resolved.models.get("plugin:reviewer").map(String::as_str),
        Some("m")
    );
}

/// Clearing a slot removes its key, so the resolver falls back again.
/// Setting the field to `None` only stops it serializing, which would
/// leave the model already on disk in place under a "cleared" toast.
#[test]
fn clearing_a_harness_model_slot_removes_its_key_from_the_file() {
    for slot in xai_grok_models::HARNESS_MODEL_SLOTS {
        let mut models = crate::agent::config::ModelsConfig::default();
        super::super::settings_writes::apply_harness_model(
            &mut models,
            slot.id,
            Some("pinned".to_string()),
        );
        let mut root = TomlMap::new();
        merge_section(&mut root, "models", &models);

        // The clear path: the field goes to `None` and the removal pass drops the key `set_harness_model` names.
        super::super::settings_writes::apply_harness_model(&mut models, slot.id, None);
        merge_section(&mut root, "models", &models);
        if let Some(TomlValue::Table(section)) = root.get_mut("models") {
            section.remove(slot.id);
        }

        let reread: TomlValue =
            toml::from_str(&toml::to_string_pretty(&TomlValue::Table(root)).unwrap()).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&reread).unwrap();
        assert_eq!(
            cfg.resolve_harness_model(slot.id).map(|r| r.value),
            slot.compiled_default().map(str::to_owned),
            "a cleared `{}` must fall back, not keep the pin",
            slot.id
        );
    }
}

/// The removal pass is what makes "(no override)" reach disk. Without it
/// a cleared slot keeps its old model, because `merge_section` never
/// removes a key the serialized struct does not name. The assertion on
/// `web_search` below is the same behavior seen from the other side.
#[test]
fn removal_pass_clears_a_models_key_that_the_merge_would_keep() {
    let mut table = TomlMap::new();
    let mut models = TomlMap::new();
    models.insert("goal_skeptic".into(), TomlValue::String("old-pin".into()));
    models.insert("web_search".into(), TomlValue::String("keep-me".into()));
    table.insert("models".into(), TomlValue::Table(models));

    let cfg = crate::agent::config::ModelsConfig::default();
    merge_section(&mut table, "models", &cfg);
    assert_eq!(
        table["models"]["goal_skeptic"].as_str(),
        Some("old-pin"),
        "the merge alone leaves the pin — this is the bug the removal fixes"
    );

    if let Some(TomlValue::Table(section)) = table.get_mut("models") {
        section.remove("goal_skeptic");
    }
    let m = table.get("models").unwrap().as_table().unwrap();
    assert!(
        !m.contains_key("goal_skeptic"),
        "a cleared slot must leave no key behind"
    );
    assert_eq!(
        m.get("web_search").and_then(|v| v.as_str()),
        Some("keep-me"),
        "clearing one slot must not touch another"
    );
}
#[test]
fn merge_section_models_only_updates_set_fields_preserves_others() {
    let mut table = TomlMap::new();
    let mut models = TomlMap::new();
    models.insert("web_search".into(), TomlValue::String("old-search".into()));
    models.insert("unmodeled_foo".into(), TomlValue::String("keep-me".into()));
    table.insert("models".into(), TomlValue::Table(models));
    let cfg = crate::agent::config::ModelsConfig {
        default: Some("grok-new".to_string()),
        ..Default::default()
    };
    merge_section(&mut table, "models", &cfg);
    let m = table.get("models").unwrap().as_table().unwrap();
    assert_eq!(m.get("default").and_then(|v| v.as_str()), Some("grok-new"));
    assert_eq!(
        m.get("web_search").and_then(|v| v.as_str()),
        Some("old-search")
    );
    assert_eq!(
        m.get("unmodeled_foo").and_then(|v| v.as_str()),
        Some("keep-me")
    );
    assert!(!m.contains_key("session_summary"));
}
#[test]
fn persist_preferred_model_flow_roundtrips_via_load_and_new_from_toml_cfg() {
    let original = "[models]\ndefault = \"grok-old\"\nweb_search = \"some-search\"\n";
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.models.default = Some("grok-persisted".to_string());
    let mut table = if let TomlValue::Table(t) = root {
        t
    } else {
        TomlMap::new()
    };
    merge_section(&mut table, "models", &cfg.models);
    let reloaded_root = TomlValue::Table(table);
    let reloaded = load_config_from_toml(&reloaded_root);
    assert_eq!(reloaded.models.default.as_deref(), Some("grok-persisted"));
    let cfg2 =
        crate::agent::config::Config::new_from_toml_cfg(&reloaded_root).expect("new_from_toml_cfg");
    assert_eq!(cfg2.models.default.as_deref(), Some("grok-persisted"));
}
#[test]
fn merge_section_cli_show_tips_writes_under_cli_section() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::CliConfig {
        show_tips: Some(false),
        ..Default::default()
    };
    merge_section(&mut table, "cli", &cfg);
    let c = table.get("cli").unwrap().as_table().unwrap();
    assert_eq!(
        c.get("show_tips").and_then(|v| v.as_bool()),
        Some(false),
        "set_show_tips must persist Some(false) at `[cli].show_tips`"
    );
}
#[test]
fn merge_section_cli_show_tips_none_does_not_serialize() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::CliConfig::default();
    assert!(cfg.show_tips.is_none());
    merge_section(&mut table, "cli", &cfg);
    if let Some(c) = table.get("cli").and_then(|v| v.as_table()) {
        assert!(
            c.get("show_tips").is_none(),
            "default show_tips: None must not serialize — \
             managed-config layering depends on absent-means-defer"
        );
    }
}
#[test]
fn merge_section_cli_session_picker_grouped_writes_under_cli_section() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::CliConfig {
        session_picker_grouped: Some(false),
        ..Default::default()
    };
    merge_section(&mut table, "cli", &cfg);
    let c = table.get("cli").unwrap().as_table().unwrap();
    assert_eq!(
        c.get("session_picker_grouped").and_then(|v| v.as_bool()),
        Some(false),
        "Some(false) must round-trip to `[cli].session_picker_grouped`"
    );
}
#[test]
fn merge_section_cli_auto_update_writes_under_cli_section() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::CliConfig {
        auto_update: Some(false),
        ..Default::default()
    };
    merge_section(&mut table, "cli", &cfg);
    let c = table.get("cli").unwrap().as_table().unwrap();
    assert_eq!(
        c.get("auto_update").and_then(|v| v.as_bool()),
        Some(false),
        "Some(false) must persist at `[cli].auto_update`"
    );
}
#[test]
fn merge_section_cli_use_leader_writes_under_cli_section() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::CliConfig {
        use_leader: Some(true),
        ..Default::default()
    };
    merge_section(&mut table, "cli", &cfg);
    let c = table.get("cli").unwrap().as_table().unwrap();
    assert_eq!(
        c.get("use_leader").and_then(|v| v.as_bool()),
        Some(true),
        "Some(true) must round-trip to `[cli].use_leader`"
    );
}
/// Verify that `Option<bool>` with `skip_serializing_if` prevents one `[session]` field from dragging unrelated fields.
#[test]
fn merge_section_session_load_envrc_writes_under_session_section() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::SessionConfig {
        load_envrc: Some(false),
        ..Default::default()
    };
    merge_section(&mut table, "session", &cfg);
    let s = table.get("session").unwrap().as_table().unwrap();
    assert_eq!(
        s.get("load_envrc").and_then(|v| v.as_bool()),
        Some(false),
        "Some(false) must round-trip to `[session].load_envrc`"
    );
}
#[test]
fn merge_section_session_load_envrc_does_not_drag_auto_compact() {
    let mut table = TomlMap::new();
    let cfg = crate::agent::config::SessionConfig {
        load_envrc: Some(true),
        auto_compact_threshold_percent: None,
    };
    merge_section(&mut table, "session", &cfg);
    let s = table.get("session").unwrap().as_table().unwrap();
    assert_eq!(s.get("load_envrc").and_then(|v| v.as_bool()), Some(true));
    assert!(
        s.get("auto_compact_threshold_percent").is_none(),
        "default auto_compact_threshold_percent: None must not serialize \
         when only load_envrc is being committed"
    );
}
mod resolve_auto_compact {
    use super::super::super::RemoteSettings;
    use super::super::super::resolve::{
        DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT, ENV_AUTO_COMPACT_THRESHOLD_PERCENT,
        resolve_auto_compact_threshold_percent,
    };
    use crate::agent::config::{Config, ConfigModelOverride, ModelInfo};
    use std::sync::Mutex;
    const TEST_MODEL: &str = "grok-4.5";
    const OTHER_MODEL: &str = "grok-4.3";
    /// Serialize tests that mutate `GROK_AUTO_COMPACT_THRESHOLD_PERCENT`.
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    /// Build a `Config` populated with optional per-source values for the `TEST_MODEL`.
    /// Any `None` argument means "that source is unset".
    fn make_cfg(
        user_session: Option<u8>,
        user_per_model: Option<u8>,
        gb_global: Option<u8>,
    ) -> Config {
        let mut cfg = Config::default();
        cfg.session.auto_compact_threshold_percent = user_session;
        if let Some(v) = user_per_model {
            cfg.config_models.insert(
                TEST_MODEL.to_owned(),
                ConfigModelOverride {
                    auto_compact_threshold_percent: Some(v),
                    ..ConfigModelOverride::default()
                },
            );
        }
        if let Some(v) = gb_global {
            cfg.remote_settings = Some(RemoteSettings {
                auto_compact_threshold_percent: Some(v),
                ..RemoteSettings::default()
            });
        }
        cfg
    }
    /// ModelInfo populated with the GB per-model value (or none).
    fn model_info(gb_per_model: Option<u8>) -> ModelInfo {
        let mut info = ModelInfo::fallback(TEST_MODEL);
        info.auto_compact_threshold_percent = gb_per_model;
        info
    }
    fn resolve(cfg: &Config, gb_per_model: Option<u8>) -> u8 {
        let info = model_info(gb_per_model);
        resolve_auto_compact_threshold_percent(cfg, TEST_MODEL, Some(&info))
    }
    /// RAII guard that swaps the env var for the duration of a test and restores the previous value on drop.
    /// Acquires `ENV_LOCK` so two env-var tests never run concurrently.
    struct EnvVarGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<String>,
    }
    impl EnvVarGuard {
        fn set(value: &str) -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = std::env::var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT).ok();
            unsafe { std::env::set_var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT, value) };
            Self { _lock: lock, prev }
        }
        fn unset() -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = std::env::var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT).ok();
            unsafe { std::env::remove_var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT) };
            Self { _lock: lock, prev }
        }
    }
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT, v) },
                None => unsafe { std::env::remove_var(ENV_AUTO_COMPACT_THRESHOLD_PERCENT) },
            }
        }
    }
    #[test]
    fn all_unset_returns_default_85() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, None, None);
        assert_eq!(resolve(&cfg, None), DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT);
    }
    #[test]
    fn all_unset_no_model_info_returns_default_85() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, None, None);
        assert_eq!(
            resolve_auto_compact_threshold_percent(&cfg, TEST_MODEL, None),
            DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT
        );
    }
    #[test]
    fn gb_global_only() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, None, Some(40));
        assert_eq!(resolve(&cfg, None), 40);
    }
    #[test]
    fn gb_per_model_beats_gb_global() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, None, Some(40));
        assert_eq!(resolve(&cfg, Some(90)), 90);
    }
    #[test]
    fn user_session_beats_gb_per_model() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, Some(90)), 75);
    }
    #[test]
    fn user_session_beats_gb_global() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(Some(75), None, Some(40));
        assert_eq!(resolve(&cfg, None), 75);
    }
    #[test]
    fn user_per_model_beats_user_session() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(Some(75), Some(70), None);
        assert_eq!(resolve(&cfg, None), 70);
    }
    #[test]
    fn user_per_model_beats_gb_per_model() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, Some(70), None);
        assert_eq!(resolve(&cfg, Some(90)), 70);
    }
    #[test]
    fn user_per_model_beats_gb_global() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, Some(70), Some(40));
        assert_eq!(resolve(&cfg, None), 70);
    }
    #[test]
    fn user_per_model_beats_everything_below_env() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(Some(75), Some(70), Some(40));
        assert_eq!(resolve(&cfg, Some(90)), 70);
    }
    #[test]
    fn env_beats_user_per_model() {
        let _g = EnvVarGuard::set("50");
        let cfg = make_cfg(Some(75), Some(70), Some(40));
        assert_eq!(resolve(&cfg, Some(90)), 50);
    }
    #[test]
    fn env_at_lower_bound_is_honored() {
        let _g = EnvVarGuard::set("0");
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, None), 0);
    }
    #[test]
    fn env_at_upper_bound_is_honored() {
        let _g = EnvVarGuard::set("100");
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, None), 100);
    }
    #[test]
    fn env_out_of_range_high_falls_through() {
        let _g = EnvVarGuard::set("101");
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, None), 75);
    }
    #[test]
    fn env_out_of_range_negative_falls_through() {
        let _g = EnvVarGuard::set("-1");
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, None), 75);
    }
    #[test]
    fn env_unparseable_falls_through() {
        let _g = EnvVarGuard::set("not-a-number");
        let cfg = make_cfg(Some(75), None, None);
        assert_eq!(resolve(&cfg, None), 75);
    }
    #[test]
    fn env_empty_falls_through_to_default() {
        let _g = EnvVarGuard::set("");
        let cfg = make_cfg(None, None, None);
        assert_eq!(resolve(&cfg, None), DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT);
    }
    #[test]
    fn user_per_model_for_other_model_does_not_match() {
        let _g = EnvVarGuard::unset();
        let mut cfg = Config::default();
        cfg.session.auto_compact_threshold_percent = None;
        cfg.config_models.insert(
            OTHER_MODEL.to_owned(),
            ConfigModelOverride {
                auto_compact_threshold_percent: Some(70),
                ..ConfigModelOverride::default()
            },
        );
        assert_eq!(resolve(&cfg, None), DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT);
    }
    #[test]
    fn user_per_model_for_other_model_falls_through_to_user_session() {
        let _g = EnvVarGuard::unset();
        let mut cfg = Config::default();
        cfg.session.auto_compact_threshold_percent = Some(75);
        cfg.config_models.insert(
            OTHER_MODEL.to_owned(),
            ConfigModelOverride {
                auto_compact_threshold_percent: Some(70),
                ..ConfigModelOverride::default()
            },
        );
        assert_eq!(resolve(&cfg, None), 75);
    }
    #[test]
    fn missing_model_info_falls_through_to_gb_global() {
        let _g = EnvVarGuard::unset();
        let cfg = make_cfg(None, None, Some(40));
        assert_eq!(
            resolve_auto_compact_threshold_percent(&cfg, TEST_MODEL, None),
            40
        );
    }
    #[test]
    fn no_remote_settings_falls_through_to_default() {
        let _g = EnvVarGuard::unset();
        let cfg = Config {
            remote_settings: None,
            ..Config::default()
        };
        assert_eq!(resolve(&cfg, None), DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT);
    }
    #[test]
    fn apply_does_not_merge_auto_compact_threshold_percent_into_model_info() {
        use crate::agent::config::{EndpointsConfig, ModelEntry};
        let endpoints = EndpointsConfig::default();
        let base = ModelEntry::fallback(TEST_MODEL, &endpoints);
        let over = ConfigModelOverride {
            auto_compact_threshold_percent: Some(42),
            ..ConfigModelOverride::default()
        };
        let merged = over.apply(TEST_MODEL, Some(base), &endpoints);
        assert_eq!(
            merged.info.auto_compact_threshold_percent, None,
            "ConfigModelOverride::apply must NOT merge `auto_compact_threshold_percent` \
             into ModelInfo — the resolver depends on the field staying empty so \
             user-per-model and GB-per-model remain distinguishable tiers"
        );
    }
}
#[test]
fn settings_helpers_target_correct_ui_fields() {
    fn apply<F: FnOnce(&mut Config)>(f: F) -> Config {
        let mut cfg = load_config_from_toml(&TomlValue::Table(TomlMap::new()));
        f(&mut cfg);
        cfg
    }
    let cfg = apply(|cfg| cfg.ui.compact_mode = true);
    assert!(cfg.ui.compact_mode, "set_compact_mode must set bool field");
    let cfg = apply(|cfg| cfg.ui.compact_mode = false);
    assert!(!cfg.ui.compact_mode);
    let cfg = apply(|cfg| cfg.ui.show_timestamps = Some(true));
    assert_eq!(cfg.ui.show_timestamps, Some(true));
    let cfg = apply(|cfg| cfg.ui.show_timestamps = Some(false));
    assert_eq!(cfg.ui.show_timestamps, Some(false));
    let cfg = apply(|cfg| cfg.ui.show_thinking_blocks = Some(true));
    assert_eq!(cfg.ui.show_thinking_blocks, Some(true));
    let cfg = apply(|cfg| cfg.ui.show_thinking_blocks = Some(false));
    assert_eq!(cfg.ui.show_thinking_blocks, Some(false));
    let cfg = apply(|cfg| cfg.ui.theme = Some("tokyonight".to_string()));
    assert_eq!(cfg.ui.theme, Some("tokyonight".to_string()));
    let cfg = apply(|cfg| cfg.ui.theme = Some("auto".to_string()));
    assert_eq!(cfg.ui.theme, Some("auto".to_string()));
    let cfg = apply(|cfg| cfg.ui.auto_dark_theme = Some("tokyonight".to_string()));
    assert_eq!(cfg.ui.auto_dark_theme, Some("tokyonight".to_string()));
    let cfg = apply(|cfg| cfg.ui.auto_light_theme = Some("grokday".to_string()));
    assert_eq!(cfg.ui.auto_light_theme, Some("grokday".to_string()));
    let cfg = apply(|cfg| cfg.ui.hunk_tracker_mode = Some("off".to_string()));
    assert_eq!(cfg.ui.hunk_tracker_mode, Some("off".to_string()));
    let cfg = apply(|cfg| cfg.ui.screen_mode = Some("minimal".to_string()));
    assert_eq!(cfg.ui.screen_mode, Some("minimal".to_string()));
    let cfg = apply(|cfg| cfg.ui.screen_mode = Some("fullscreen".to_string()));
    assert_eq!(cfg.ui.screen_mode, Some("fullscreen".to_string()));
}
#[test]
fn set_theme_round_trips_through_merge() {
    let original = r#"
[ui]
compact_mode = true
theme = "groknight"
auto_dark_theme = "tokyonight"
custom_user_key = "preserve-me"
"#;
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.ui.theme = Some("tokyonight".to_string());
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("theme").and_then(|v| v.as_str()),
        Some("tokyonight"),
        "theme must be set"
    );
    assert_eq!(
        ui.get("compact_mode").and_then(|v| v.as_bool()),
        Some(true),
        "unrelated modeled field must survive"
    );
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight"),
        "auto_dark_theme must survive"
    );
    assert_eq!(
        ui.get("custom_user_key").and_then(|v| v.as_str()),
        Some("preserve-me"),
        "unmodeled field must survive"
    );
}
#[test]
fn set_auto_dark_and_light_theme_round_trip_through_merge() {
    let original = r#"
[ui]
theme = "auto"
auto_dark_theme = "groknight"
auto_light_theme = "grokday"
custom_unknown_key = 42
"#;
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.ui.auto_dark_theme = Some("tokyonight".to_string());
    cfg.ui.auto_light_theme = Some("rosepine-moon".to_string());
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight"),
    );
    assert_eq!(
        ui.get("auto_light_theme").and_then(|v| v.as_str()),
        Some("rosepine-moon"),
    );
    assert_eq!(
        ui.get("theme").and_then(|v| v.as_str()),
        Some("auto"),
        "theme=auto must survive"
    );
    assert_eq!(
        ui.get("custom_unknown_key").and_then(|v| v.as_integer()),
        Some(42),
        "unmodeled field must survive"
    );
}
#[test]
fn set_compact_mode_round_trips_through_merge() {
    let original = r#"
[ui]
compact_mode = false
auto_dark_theme = "tokyonight"
show_timestamps = true
custom_user_key = "preserve-me"
"#;
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.ui.compact_mode = true;
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("compact_mode").and_then(|v| v.as_bool()),
        Some(true),
        "compact_mode must be flipped"
    );
    assert_eq!(
        ui.get("auto_dark_theme").and_then(|v| v.as_str()),
        Some("tokyonight"),
        "unrelated UI field must survive"
    );
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(true),
        "show_timestamps must survive"
    );
    assert_eq!(
        ui.get("custom_user_key").and_then(|v| v.as_str()),
        Some("preserve-me"),
        "unmodeled (unknown to the UiConfig schema) field must survive — \
         this is the merge_section invariant the new helpers depend on"
    );
}
#[test]
fn set_show_timestamps_and_show_thinking_blocks_round_trip_through_merge() {
    let original = r#"
[ui]
compact_mode = true
custom_unknown_key = 42
"#;
    let root: TomlValue = toml::from_str(original).unwrap();
    let mut cfg = load_config_from_toml(&root);
    cfg.ui.show_timestamps = Some(false);
    cfg.ui.show_thinking_blocks = Some(false);
    let mut table = root.as_table().unwrap().clone();
    merge_section(&mut table, "ui", &cfg.ui);
    let ui = table.get("ui").unwrap().as_table().unwrap();
    assert_eq!(
        ui.get("show_timestamps").and_then(|v| v.as_bool()),
        Some(false),
    );
    assert_eq!(
        ui.get("show_thinking_blocks").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        ui.get("compact_mode").and_then(|v| v.as_bool()),
        Some(true),
        "unrelated modeled field must survive"
    );
    assert_eq!(
        ui.get("custom_unknown_key").and_then(|v| v.as_integer()),
        Some(42),
        "unmodeled (unknown to the schema) field must survive"
    );
}
#[cfg(unix)]
fn project_slot_symlink(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let outside = dir.join("outside.toml");
    std::fs::write(&outside, "keep\n").unwrap();
    let link = dir.join(".grok").join("config.toml");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    (link, outside)
}
#[cfg(unix)]
fn dotfiles_config_symlink(
    dir: &std::path::Path,
    contents: Option<&str>,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = dir.join("dotfiles");
    std::fs::create_dir_all(&repo).unwrap();
    let target = repo.join("config.toml");
    if let Some(contents) = contents {
        std::fs::write(&target, contents).unwrap();
    }
    let link = dir.join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    (link, target)
}
#[cfg(unix)]
fn assert_still_symlink(path: &std::path::Path) {
    assert!(
        std::fs::symlink_metadata(path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
/// Project `.grok/config.toml` must replace a leaf symlink, not follow it.
#[cfg(unix)]
#[test]
fn atomic_replace_string_replaces_project_config_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let (link, outside) = project_slot_symlink(dir.path());
    atomic_replace_string(&link, "[mcp_servers]\n").unwrap();
    let meta = std::fs::symlink_metadata(&link).unwrap();
    assert!(
        !meta.file_type().is_symlink(),
        "project config symlink must be replaced: {:?}",
        meta.file_type()
    );
    assert_eq!("[mcp_servers]\n", std::fs::read_to_string(&link).unwrap());
    assert_eq!("keep\n", std::fs::read_to_string(&outside).unwrap());
}
/// No user grok home: persist must resolve the cwd `.grok/config.toml` as a
/// slot (replace), not follow an external referent.
#[cfg(unix)]
#[test]
fn no_home_cwd_config_resolves_slot_not_follow() {
    let tmp = tempfile::tempdir().unwrap();
    // Both bind policies resolve the parent chain.
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    let (link, outside) = project_slot_symlink(&dir);
    let followed = bind_user_config_dest_with(&link, true, true).unwrap();
    let slot = bind_user_config_dest_with(&link, true, false).unwrap();
    assert_eq!(
        outside,
        followed.as_path(),
        "with a user home, follow the referent"
    );
    assert_eq!(
        link,
        slot.as_path(),
        "without a user home, replace the slot inode"
    );
    xai_grok_config::fs_atomic::require_same_follow_destination(&link, slot.as_path())
        .expect_err("follow check rejects a slot bind");
    let dest = require_same_user_config_dest_with(&link, &slot, false).unwrap();
    atomic_write_resolved_string(&dest, "new\n").unwrap();
    assert_eq!("new\n", std::fs::read_to_string(&link).unwrap());
    assert_eq!("keep\n", std::fs::read_to_string(&outside).unwrap());
}
/// A 0600 referent must not be published via a 0644 temp (chmod-ignored).
#[cfg(unix)]
#[test]
fn atomic_write_string_preserves_0600_referent_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "old\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    atomic_write_string(&path, "new\n").unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o600, mode, "must not publish 0644 over a 0600 referent");
    assert_eq!("new\n", std::fs::read_to_string(&path).unwrap());
}
/// A retarget after bind refuses the write.
#[cfg(unix)]
#[test]
fn follow_bound_rmw_refuses_retarget_between_read_and_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("a.toml");
    let b = dir.path().join("b.toml");
    std::fs::write(&a, "from_a = true\n").unwrap();
    std::fs::write(&b, "from_b = true\n").unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let (dest, content) = read_follow_bound(&link).unwrap();
    assert_eq!("from_a = true\n", content);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&b, &link).unwrap();
    let err = atomic_write_follow_bound(&link, &dest, "from_a = true\nmerged = true\n")
        .expect_err("retarget");
    assert_eq!(std::io::ErrorKind::InvalidInput, err.kind());
    assert_eq!("from_a = true\n", std::fs::read_to_string(&a).unwrap());
    assert_eq!("from_b = true\n", std::fs::read_to_string(&b).unwrap());
}
/// Same-path inode replace after bind must refuse.
#[cfg(unix)]
#[test]
fn follow_bound_rmw_refuses_same_path_inode_replace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dest_file = dir.path().join("a.toml");
    std::fs::write(&dest_file, "from_a = true\n").unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&dest_file, &link).unwrap();
    let (dest, content) = read_follow_bound(&link).unwrap();
    assert_eq!("from_a = true\n", content);
    std::fs::remove_file(&dest_file).unwrap();
    std::fs::write(&dest_file, "from_b = true\n").unwrap();
    let err = atomic_write_follow_bound(&link, &dest, "from_a = true\nmerged = true\n")
        .expect_err("inode replace");
    assert_eq!(std::io::ErrorKind::InvalidInput, err.kind());
    assert_eq!(
        "from_b = true\n",
        std::fs::read_to_string(&dest_file).unwrap()
    );
}
/// Bind missing dest, then swap the parent directory for a symlink to B.
#[cfg(unix)]
#[test]
fn follow_bound_rmw_refuses_absent_dest_ancestor_retarget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("A");
    let b = dir.path().join("B");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let dest_path = a.join("config.toml");
    let bound = bind_user_config_dest_with(&dest_path, true, true).unwrap();
    std::fs::remove_dir(&a).unwrap();
    std::os::unix::fs::symlink(&b, &a).unwrap();
    let err = atomic_write_resolved_string(&bound, "from_a\n").expect_err("ancestor");
    assert_eq!(std::io::ErrorKind::InvalidInput, err.kind());
    assert!(!b.join("config.toml").exists(), "must not write B");
}
/// `config.toml` as a symlink into a repo file: tmp+rename must write the referent.
#[cfg(unix)]
#[test]
fn atomic_write_string_preserves_config_toml_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (link, target) =
        dotfiles_config_symlink(dir.path(), Some("[ui]\nshow_timestamps = false\n"));
    atomic_write_string(&link, "[ui]\nshow_timestamps = true\n").unwrap();
    assert_still_symlink(&link);
    assert_eq!(target, std::fs::read_link(&link).unwrap());
    assert_eq!(
        "[ui]\nshow_timestamps = true\n",
        std::fs::read_to_string(&target).unwrap()
    );
}
#[cfg(unix)]
#[test]
fn atomic_write_string_creates_dangling_symlink_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (link, target) = dotfiles_config_symlink(dir.path(), None);
    atomic_write_string(&link, "created\n").unwrap();
    assert_still_symlink(&link);
    assert_eq!("created\n", std::fs::read_to_string(&target).unwrap());
}
/// Trailing `/` on a dangling target must not create a regular sibling that later
/// reads through the symlink see as `ENOTDIR`.
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_trailing_slash_dangling_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing-target");
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink("missing-target/", &link).unwrap();
    let err = atomic_write_string(&link, "created\n").expect_err("ENOTDIR");
    assert_eq!(std::io::ErrorKind::NotADirectory, err.kind());
    assert!(!missing.exists(), "must not create a regular sibling");
    assert_still_symlink(&link);
}
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_trailing_dot_dangling_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing-target");
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink("missing-target/.", &link).unwrap();
    let err = atomic_write_string(&link, "created\n").expect_err("ENOTDIR");
    assert_eq!(std::io::ErrorKind::NotADirectory, err.kind());
    assert!(!missing.exists(), "must not create a regular sibling");
}
#[cfg(unix)]
#[test]
fn atomic_write_string_follows_relative_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("dotfiles");
    std::fs::create_dir_all(&repo).unwrap();
    let target = repo.join("config.toml");
    std::fs::write(&target, "before\n").unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink("dotfiles/config.toml", &link).unwrap();
    atomic_write_string(&link, "after\n").unwrap();
    assert_still_symlink(&link);
    assert_eq!("after\n", std::fs::read_to_string(&target).unwrap());
}
/// `file/../config.toml` must not resolve to the sibling (kernel `ENOTDIR`).
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_parent_through_regular_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("file");
    let victim = dir.path().join("config.toml");
    std::fs::write(&file, "file").unwrap();
    std::fs::write(&victim, "keep\n").unwrap();
    let err = atomic_write_string(&file.join("..").join("config.toml"), "clobber\n")
        .expect_err("ENOTDIR");
    assert_eq!(std::io::ErrorKind::NotADirectory, err.kind());
    assert_eq!("keep\n", std::fs::read_to_string(&victim).unwrap());
}
/// `missing/../config.toml` must not create `missing` then rename over the symlink.
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_parent_through_missing_then_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing");
    let target = dir.path().join("dotfiles.toml");
    let link = dir.path().join("config.toml");
    std::fs::write(&target, "keep\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let err = atomic_write_string(&missing.join("..").join("config.toml"), "clobber\n")
        .expect_err("ENOENT");
    assert_eq!(std::io::ErrorKind::NotFound, err.kind());
    assert!(!missing.exists(), "must not create_dir_all the missing hop");
    assert_still_symlink(&link);
    assert_eq!("keep\n", std::fs::read_to_string(&target).unwrap());
}
/// Directory squat at the destination: fail closed, do not replace with a file.
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_existing_directory_destination() {
    let dir = tempfile::tempdir().expect("tempdir");
    let squat = dir.path().join("config.toml");
    std::fs::create_dir(&squat).unwrap();
    let err = atomic_write_string(&squat, "clobber\n").expect_err("EISDIR");
    assert_eq!(std::io::ErrorKind::IsADirectory, err.kind());
    assert!(squat.is_dir(), "directory squat must remain a directory");
}
/// Trailing `/` or `/.` on the destination path itself (not a symlink target).
#[cfg(unix)]
#[test]
fn atomic_write_string_refuses_trailing_slash_on_destination() {
    let dir = tempfile::tempdir().expect("tempdir");
    let victim = dir.path().join("config.toml");
    std::fs::write(&victim, "keep\n").unwrap();
    let slash = {
        let mut p = victim.clone().into_os_string();
        p.push("/");
        std::path::PathBuf::from(p)
    };
    let err = atomic_write_string(&slash, "clobber\n").expect_err("ENOTDIR");
    assert_eq!(std::io::ErrorKind::NotADirectory, err.kind());
    assert_eq!("keep\n", std::fs::read_to_string(&victim).unwrap());
    let dot = {
        let mut p = victim.into_os_string();
        p.push("/.");
        std::path::PathBuf::from(p)
    };
    let err = atomic_write_string(&dot, "clobber\n").expect_err("ENOTDIR");
    assert_eq!(std::io::ErrorKind::NotADirectory, err.kind());
}
/// On Unix `\` is a valid filename character; save through `target\` must work.
#[cfg(unix)]
#[test]
fn atomic_write_string_follows_unix_backslash_filename_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target\\");
    std::fs::write(&target, "before\n").unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    atomic_write_string(&link, "after\n").unwrap();
    assert_still_symlink(&link);
    assert_eq!("after\n", std::fs::read_to_string(&target).unwrap());
}
/// Cancelling the `run_blocking` await must not drop the write guard before the worker finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_blocking_save_holds_write_guard_until_worker_finishes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    let guard = tokio::time::timeout(Duration::from_secs(5), lock_config_writes())
        .await
        .expect("first lock timed out")
        .expect("first lock");
    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let started_w = started.clone();
    let finished_w = finished.clone();
    let task = xai_spawn::spawn(async move {
        guard
            .run_blocking(move || {
                started_w.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(250));
                finished_w.store(true, Ordering::SeqCst);
                Ok::<(), std::io::Error>(())
            })
            .await
    });
    let wait_started = tokio::time::timeout(Duration::from_secs(2), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(wait_started.is_ok(), "blocking worker never started");
    task.abort();
    let _ = task.await;
    let _g2 = tokio::time::timeout(Duration::from_secs(2), lock_config_writes())
        .await
        .expect("second lock timed out")
        .expect("second lock");
    assert!(
        finished.load(Ordering::SeqCst),
        "second writer acquired locks before the detached save released them"
    );
}

#[test]
fn apply_memory_setting_writes_each_key_at_its_internal_path() {
    use super::super::settings_writes::{
        MemorySetting, MemorySettingValue as V, apply_memory_setting,
    };
    let mut root = TomlMap::new();
    apply_memory_setting(
        &mut root,
        MemorySetting::EmbeddingModel,
        &V::Text("ollama/nomic-embed-text".into()),
    )
    .unwrap();
    let embedding = &root["memory"]["embedding"];
    assert_eq!(embedding["model"].as_str(), Some("ollama/nomic-embed-text"));

    for setting in MemorySetting::ALL {
        assert_eq!(MemorySetting::from_key(setting.key()), Some(setting));
    }
    // Memory has no switch to write.
    for key in [
        "memory.enabled",
        "memory.v2.recall_enabled",
        "memory.v2.enabled",
    ] {
        assert_eq!(MemorySetting::from_key(key), None, "`{key}`");
    }
}

#[test]
fn apply_memory_setting_empty_values_remove_the_key_and_prune_empty_tables() {
    use super::super::settings_writes::{
        MemorySetting, MemorySettingValue as V, apply_memory_setting,
    };
    let mut root: TomlMap<String, TomlValue> = toml::from_str(
        "[memory]\n[memory.search]\nmax_results = 9\n[memory.embedding]\nmodel = \"m\"\ndimensions = 256\n",
    )
    .unwrap();
    apply_memory_setting(
        &mut root,
        MemorySetting::EmbeddingModel,
        &V::Text(String::new()),
    )
    .unwrap();
    assert!(
        !root["memory"].as_table().unwrap().contains_key("embedding"),
        "an emptied embedding table must go, with the size of the old model"
    );
    assert_eq!(
        root["memory"]["search"]["max_results"].as_integer(),
        Some(9)
    );

    let err =
        apply_memory_setting(&mut root, MemorySetting::EmbeddingModel, &V::Bool(true)).unwrap_err();
    assert!(err.to_string().contains("memory.embedding.model"), "{err}");
}

/// A picked model names its provider. The hand-written endpoint keys of the
/// model would send it somewhere else, so the same write removes them.
#[test]
fn a_picked_embedding_model_replaces_the_hand_written_endpoint_keys() {
    use super::super::settings_writes::{
        MemorySetting, MemorySettingValue as V, apply_memory_setting,
    };
    let mut root: TomlMap<String, TomlValue> = toml::from_str(
        "[memory.embedding]\nmodel = \"old\"\nbase_url = \"http://x/v1\"\napi_key_env = \"K\"\ndimensions = 256\nprovider = \"api\"\n",
    )
    .unwrap();
    apply_memory_setting(
        &mut root,
        MemorySetting::EmbeddingModel,
        &V::Text("gateway/text-embedding-3-small".into()),
    )
    .unwrap();
    let embedding = root["memory"]["embedding"].as_table().unwrap();
    assert_eq!(
        embedding["model"].as_str(),
        Some("gateway/text-embedding-3-small")
    );
    for key in ["base_url", "api_key_env", "dimensions"] {
        assert!(
            !embedding.contains_key(key),
            "`{key}` must go: {embedding:?}"
        );
    }
    assert_eq!(embedding["provider"].as_str(), Some("api"));

    // The automatic choice clears the model and the same keys.
    let mut only_endpoint: TomlMap<String, TomlValue> =
        toml::from_str("[memory.embedding]\nbase_url = \"http://x\"\n").unwrap();
    apply_memory_setting(
        &mut only_endpoint,
        MemorySetting::EmbeddingModel,
        &V::Text(String::new()),
    )
    .unwrap();
    assert!(only_endpoint.is_empty(), "{only_endpoint:?}");
}

/// The modal's writes land at the JSON paths that the session's memory config reads.
#[test]
fn memory_settings_saved_to_config_json_are_what_the_memory_config_reads() {
    use super::super::settings_writes::{
        MemorySetting, MemorySettingValue as V, read_memory_settings, write_memory_setting,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{ "memory": { "search": { "max_results": 9 } }, "ui": { "theme": "dark" } }"#,
    )
    .unwrap();
    write_memory_setting(
        &path,
        MemorySetting::EmbeddingModel,
        &V::Text("ollama/nomic-embed-text".into()),
        atomic_write_follow_bound,
    )
    .unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&text).expect("config.json stays JSON");
    assert_eq!(saved["memory"]["search"]["max_results"], 9);
    assert_eq!(
        saved["memory"]["embedding"]["model"],
        "ollama/nomic-embed-text"
    );
    assert_eq!(saved["ui"]["theme"], "dark");

    let tree = parse_existing_config(&path, &text).unwrap();
    let mirror = read_memory_settings(&tree);
    assert_eq!(
        mirror.embedding_model.as_deref(),
        Some("ollama/nomic-embed-text")
    );
    let config = crate::config::MemoryConfig::resolve(&tree, None);
    assert!(config.v2.can_recall());
    assert_eq!(
        config.embedding.model.as_deref(),
        Some("ollama/nomic-embed-text")
    );
    assert_eq!(config.embedding.base_url, None);
    assert!(
        !config.embedding.request_dimensions,
        "no size is asked for: the model returns its own"
    );

    write_memory_setting(
        &path,
        MemorySetting::EmbeddingModel,
        &V::Text(String::new()),
        atomic_write_follow_bound,
    )
    .unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(saved["memory"].get("embedding").is_none(), "{saved}");
}

#[test]
fn read_memory_settings_reads_back_what_apply_memory_setting_wrote() {
    use super::super::settings_writes::{
        MemorySetting, MemorySettingValue as V, MemorySettingsMirror, apply_memory_setting,
        read_memory_settings,
    };
    let mut root = TomlMap::new();
    assert_eq!(
        read_memory_settings(&TomlValue::Table(root.clone())),
        MemorySettingsMirror::default()
    );
    apply_memory_setting(
        &mut root,
        MemorySetting::EmbeddingModel,
        &V::Text("e".into()),
    )
    .unwrap();
    assert_eq!(
        read_memory_settings(&TomlValue::Table(root)),
        MemorySettingsMirror {
            embedding_model: Some("e".into()),
            embedding_base_url: None,
        }
    );
    // An endpoint written by hand in the file is read, so the modal can show it.
    let by_hand: TomlValue =
        toml::from_str("[memory.embedding]\nmodel = \"m\"\nbase_url = \"http://h/v1\"\n").unwrap();
    assert_eq!(
        read_memory_settings(&by_hand).embedding_base_url.as_deref(),
        Some("http://h/v1")
    );
}
