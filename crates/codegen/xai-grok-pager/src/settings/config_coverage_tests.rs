//! Coverage of every config-file preference key by a `/settings` row.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use super::config_rows::{PAGER_LOCAL_ROWS, config_key_for, is_generic_row};
use super::registry::{SettingCategory, SettingKind, SettingsRegistry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exclusion {
    /// A credential, secret or key name.
    Credential,
    /// Connection, endpoint, proxy or telemetry transport plumbing.
    Connection,
    /// A list- or map-valued setting.
    Collection,
    /// A provider, model, auth, MCP or resource definition block.
    Definition,
    /// Admin policy or requirements-only.
    Policy,
    /// A deprecated alias or retired key.
    Deprecated,
    /// A key that loads and has no effect.
    NoOp,
    /// Bookkeeping state the app writes.
    Bookkeeping,
}

const EXCLUDED: &[(&str, Exclusion)] = &[
    ("ui.yolo", Exclusion::Deprecated),
    ("ui.ui_theme", Exclusion::Deprecated),
    ("ui.approval_mode", Exclusion::Deprecated),
    ("ui.selection_highlight_duration_ms", Exclusion::Deprecated),
    ("ui.screen_mode", Exclusion::NoOp),
    ("ui.double_click_action", Exclusion::Deprecated),
    ("ui.status_line.items", Exclusion::Collection),
    ("ui.dashboard.pinned", Exclusion::Collection),
    ("ui.dashboard.reorder", Exclusion::Collection),
    ("ui.tips.tips", Exclusion::Collection),
    ("ui.tips.exclude_default", Exclusion::Collection),
    ("ui.hints", Exclusion::Collection),
    ("ui.slash_command_tags", Exclusion::Collection),
    ("ui.voice.api_base", Exclusion::Connection),
    ("ui.voice.stt_ws_path", Exclusion::Connection),
    ("features.telemetry", Exclusion::Connection),
    ("features.codebase_indexing", Exclusion::Collection),
    ("tools.zdr_video_output_s3.bucket", Exclusion::Definition),
    ("tools.zdr_video_output_s3.endpoint", Exclusion::Definition),
    ("tools.zdr_video_output_s3.region", Exclusion::Definition),
    (
        "tools.zdr_video_output_s3.key_prefix",
        Exclusion::Definition,
    ),
    (
        "tools.zdr_video_output_s3.expires_secs",
        Exclusion::Definition,
    ),
    (
        "tools.zdr_video_output_s3.read_write.access_key_id",
        Exclusion::Definition,
    ),
    (
        "tools.zdr_video_output_s3.read_write.secret_access_key",
        Exclusion::Definition,
    ),
    (
        "tools.zdr_video_output_s3.read_only.access_key_id",
        Exclusion::Definition,
    ),
    (
        "tools.zdr_video_output_s3.read_only.secret_access_key",
        Exclusion::Definition,
    ),
    ("tools.web_search.api_key", Exclusion::Connection),
    ("tools.web_search.base_url", Exclusion::Connection),
    ("tools.web_search.mtls_cert_dir", Exclusion::Connection),
    ("tools.web_search.model", Exclusion::Connection),
    (
        "tools.web_search.max_completion_tokens",
        Exclusion::Connection,
    ),
    ("tools.web_search.temperature", Exclusion::Connection),
    ("tools.web_search.top_p", Exclusion::Connection),
    ("tools.web_search.api_backend", Exclusion::Connection),
    ("tools.web_search.auth_scheme", Exclusion::Connection),
    (
        "tools.web_search.request_compression",
        Exclusion::Connection,
    ),
    ("tools.web_search.extra_headers", Exclusion::Connection),
    (
        "tools.web_search.extra_response_includes",
        Exclusion::Connection,
    ),
    ("tools.web_search.query_params", Exclusion::Connection),
    ("tools.web_search.env_http_headers", Exclusion::Connection),
    ("tools.web_search.extra_body", Exclusion::Connection),
    ("tools.web_search.context_window", Exclusion::Connection),
    ("tools.web_search.max_request_bytes", Exclusion::Connection),
    ("tools.web_search.force_http1", Exclusion::Connection),
    ("tools.web_search.max_retries", Exclusion::Connection),
    (
        "tools.web_search.rate_limit_retry_threshold",
        Exclusion::Connection,
    ),
    ("tools.web_search.stream_tool_calls", Exclusion::Connection),
    ("tools.web_search.idle_timeout_secs", Exclusion::Connection),
    ("tools.web_search.reasoning_effort", Exclusion::Connection),
    ("tools.web_search.reasoning_summary", Exclusion::Connection),
    (
        "tools.web_search.chat_message_profile.accepts_model_id",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.chat_message_profile.accepts_reasoning_content",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.chat_message_profile.accepts_reasoning",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.origin_client.product",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.origin_client.version",
        Exclusion::Connection,
    ),
    ("tools.web_search.client_identifier", Exclusion::Connection),
    ("tools.web_search.deployment_id", Exclusion::Connection),
    ("tools.web_search.user_id", Exclusion::Connection),
    (
        "tools.web_search.conversation_group_id",
        Exclusion::Connection,
    ),
    ("tools.web_search.client_version", Exclusion::Connection),
    (
        "tools.web_search.supports_backend_search",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.compactions_remaining",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.compaction_at_tokens",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.doom_loop_recovery.max_threshold",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.doom_loop_recovery.max_retries",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.doom_loop_recovery.window_tokens",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.output_rate_floor.min_tokens_per_sec",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.output_rate_floor.window_secs",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.output_rate_floor.sustained_secs",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.output_rate_floor.max_retries",
        Exclusion::Connection,
    ),
    (
        "tools.web_search.output_rate_floor.ttft_timeout_secs",
        Exclusion::Connection,
    ),
    ("tools.web_search.request_lane", Exclusion::Connection),
    ("tools.web_search.allowed_domains", Exclusion::Connection),
    ("tools.web_search.excluded_domains", Exclusion::Connection),
    ("tools.web_fetch.proxy_endpoint", Exclusion::Connection),
    ("tools.web_fetch.allowed_domains", Exclusion::Collection),
    (
        "tools.shell_environment_policy.exclude",
        Exclusion::Collection,
    ),
    ("tools.shell_environment_policy.set", Exclusion::Collection),
    (
        "tools.shell_environment_policy.include_only",
        Exclusion::Collection,
    ),
    ("agents.subagents.models", Exclusion::Collection),
    ("agents.subagents.toggle", Exclusion::Collection),
    ("agents.subagents.roles", Exclusion::Collection),
    ("agents.subagents.personas", Exclusion::Collection),
    ("agents.goal.planner_model.model", Exclusion::Definition),
    (
        "agents.goal.planner_model.agent_type",
        Exclusion::Definition,
    ),
    ("agents.goal.strategist_model.model", Exclusion::Definition),
    (
        "agents.goal.strategist_model.agent_type",
        Exclusion::Definition,
    ),
    ("agents.goal.skeptic_models", Exclusion::Collection),
    ("agents.cursor_worker.worker_dirs", Exclusion::Collection),
    ("agents.cursor_worker.hub_url", Exclusion::Connection),
    ("models.allowed_models", Exclusion::Collection),
    ("models.hidden_models", Exclusion::Collection),
    ("models.disabled_models", Exclusion::Collection),
    ("models.favorite_models", Exclusion::Collection),
    (
        "models.force_reasoning_effort_models",
        Exclusion::Collection,
    ),
    ("models.extra_headers", Exclusion::Collection),
    ("models.providers", Exclusion::Definition),
    ("models.definitions", Exclusion::Definition),
    ("models.groups", Exclusion::Definition),
    ("models.auth_providers", Exclusion::Definition),
    ("models.pricing.catalog_url", Exclusion::Connection),
    (
        "session.repo_changes_dedup.untracked_exclude_globs",
        Exclusion::Collection,
    ),
    ("session.harness.block_for_upload", Exclusion::Deprecated),
    ("session.hub.url", Exclusion::Connection),
    ("cli.auto_update", Exclusion::NoOp),
    ("cli.dismissed_version", Exclusion::Bookkeeping),
    ("cli.installer", Exclusion::NoOp),
    ("cli.npm_registry", Exclusion::NoOp),
    ("cli.channel", Exclusion::NoOp),
    ("cli.minimum_version", Exclusion::NoOp),
    ("cli.maximum_version", Exclusion::NoOp),
    ("cli.required_minimum_version", Exclusion::NoOp),
    ("cli.required_maximum_version", Exclusion::NoOp),
    ("cli.nfs_worktree", Exclusion::Deprecated),
    ("memory.embedding.base_url", Exclusion::Connection),
    ("memory.embedding.api_key_env", Exclusion::Credential),
    ("mcp.servers", Exclusion::Definition),
    ("mcp.disabled_servers", Exclusion::Collection),
    ("mcp.disabled_tools", Exclusion::Collection),
    ("worktrees.pool.enabled", Exclusion::Deprecated),
    ("worktrees.pool.pool_size", Exclusion::Deprecated),
    ("worktrees.pool.file_count_threshold", Exclusion::Deprecated),
    ("worktrees.pool.parallelism", Exclusion::Deprecated),
    ("worktrees.auto_gc.max_age_by_kind", Exclusion::Collection),
    ("extensions.skills.paths", Exclusion::Definition),
    ("extensions.skills.ignore", Exclusion::Definition),
    ("extensions.skills.disabled", Exclusion::Definition),
    ("extensions.skills.server_skill_dirs", Exclusion::Definition),
    (
        "extensions.skills.bundled_skill_dirs",
        Exclusion::Definition,
    ),
    ("extensions.plugins.paths", Exclusion::Collection),
    ("extensions.plugins.disabled", Exclusion::Collection),
    ("extensions.plugins.enabled", Exclusion::Collection),
    ("extensions.marketplace.sources", Exclusion::Definition),
    (
        "extensions.marketplace.official_marketplace_auto_installed",
        Exclusion::Definition,
    ),
    (
        "extensions.marketplace.plugin_cta_marketplace",
        Exclusion::Definition,
    ),
    (
        "extensions.marketplace.default_skills_installs_purged",
        Exclusion::Definition,
    ),
    ("extensions.paths.extra_skill_dirs", Exclusion::Collection),
    ("extensions.paths.extra_rule_dirs", Exclusion::Collection),
];

const SCHEMA_TEXT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../schemas/config.schema.json"
));

fn schema() -> &'static serde_json::Value {
    static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
    SCHEMA.get_or_init(|| serde_json::from_str(SCHEMA_TEXT).expect("config schema parses"))
}

fn resolve<'a>(
    schema: &'a serde_json::Value,
    node: &'a serde_json::Value,
    seen: &mut Vec<String>,
) -> Option<&'a serde_json::Value> {
    let Some(name) = node.get("$ref").and_then(|v| v.as_str()) else {
        return Some(node);
    };
    let name = name.strip_prefix("#/$defs/")?.to_owned();
    if seen.contains(&name) {
        return None;
    }
    seen.push(name.clone());
    let def = schema.get("$defs")?.get(&name)?;
    resolve(schema, def, seen)
}

fn walk_leaves(
    schema: &serde_json::Value,
    node: &serde_json::Value,
    path: &str,
    out: &mut Vec<String>,
) {
    let mut seen = Vec::new();
    let Some(node) = resolve(schema, node, &mut seen) else {
        return;
    };
    if let Some(branches) = node.get("anyOf").and_then(|v| v.as_array()) {
        let object_branch = branches.iter().find_map(|branch| {
            let mut seen = Vec::new();
            resolve(schema, branch, &mut seen).filter(|b| b.get("properties").is_some())
        });
        if let Some(branch) = object_branch {
            walk_leaves(schema, branch, path, out);
        } else {
            out.push(path.to_owned());
        }
        return;
    }
    if let Some(props) = node.get("properties").and_then(|v| v.as_object()) {
        for (key, child) in props {
            let child_path = format!("{path}.{key}");
            walk_leaves(schema, child, &child_path, out);
        }
        return;
    }
    out.push(path.to_owned());
}

fn schema_leaves() -> Vec<String> {
    let schema = schema();
    let mut out = Vec::new();
    for section in [
        "ui",
        "features",
        "tools",
        "agents",
        "models",
        "session",
        "cli",
        "memory",
        "mcp",
        "sandbox",
        "worktrees",
        "extensions",
    ] {
        let Some(node) = schema.get("properties").and_then(|p| p.get(section)) else {
            continue;
        };
        walk_leaves(schema, node, section, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// Every preference leaf the schema lists has a `/settings` row, unless the
/// enumerated exclusion table leaves it out with its category.
#[test]
fn every_config_schema_preference_key_has_a_settings_row() {
    let leaves = schema_leaves();
    assert!(
        !leaves.is_empty(),
        "the schema walk found no config keys; the coverage test would pass vacuously"
    );
    let exclusions: BTreeMap<&str, Exclusion> = EXCLUDED.iter().copied().collect();
    assert_eq!(
        exclusions.len(),
        EXCLUDED.len(),
        "an excluded path is listed twice"
    );

    let registry = SettingsRegistry::defaults();
    let mut rows_by_key: BTreeMap<String, &str> = BTreeMap::new();
    for meta in registry.all() {
        if matches!(meta.kind, SettingKind::Group { .. }) {
            continue;
        }
        let Some(config_key) = config_key_for(meta.key) else {
            assert!(
                PAGER_LOCAL_ROWS.contains(&meta.key),
                "`{}` names no config-file key. Give the row its config key, or list it in PAGER_LOCAL_ROWS.",
                meta.key
            );
            continue;
        };
        if rows_by_key.insert(config_key.clone(), meta.key).is_some() {
            panic!("two rows name the same config key `{config_key}`");
        }
    }

    let mut missing = Vec::new();
    let mut seen_excluded = BTreeSet::new();
    for leaf in &leaves {
        if let Some((prefix, category)) = exclusions.iter().find(|(prefix, _)| {
            leaf.as_str() == **prefix || leaf.starts_with(&format!("{prefix}."))
        }) {
            let _ = prefix;
            let _ = category;
            seen_excluded.insert(prefix.to_string());
            continue;
        }
        let covered_by_model_group = xai_grok_models::slot_for_setting_key(leaf)
            .and_then(|slot| crate::settings::model_groups::group_holding_slot(slot.id))
            .and_then(|group| config_key_for(group.setting_key))
            .is_some_and(|key| rows_by_key.contains_key(&key));
        if !rows_by_key.contains_key(leaf) && !covered_by_model_group {
            missing.push(leaf.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "config preference keys with no /settings row: {missing:#?}\n\
         Add a row in settings/config_rows.rs, or exclude the path with its category in EXCLUDED."
    );
    for (path, _) in EXCLUDED {
        assert!(
            seen_excluded.contains(*path),
            "excluded path `{path}` does not name a schema key"
        );
    }

    // A row may not name a config key the schema does not accept.
    let leaf_set: BTreeSet<&str> = leaves.iter().map(String::as_str).collect();
    for meta in registry.all() {
        if matches!(meta.kind, SettingKind::Group { .. }) {
            continue;
        }
        let Some(config_key) = config_key_for(meta.key) else {
            continue;
        };
        let dynamic = config_key.starts_with("models.definitions.")
            || config_key.starts_with("models.groups.")
            || config_key.starts_with("agents.subagents.models.");
        if !leaf_set.contains(config_key.as_str())
            && !dynamic
            && config_key != "ui.notifications.keep_awake"
        {
            panic!(
                "`{}` names config key `{config_key}`, which is not a key of config.json's schema",
                meta.key
            );
        }
    }
}

/// The generic table rows and their groups register under the kinds the sheet expects,
/// and every group child is a registered value row.
#[test]
fn generic_rows_and_groups_are_registered() {
    let registry = SettingsRegistry::defaults();
    let groups = super::config_rows::group_rows();
    assert!(!groups.is_empty());
    for group in &groups {
        let meta = registry.find(group.key).expect("a group row is registered");
        let SettingKind::Group { children } = &meta.kind else {
            panic!("`{}` must be a group", group.key);
        };
        assert!(
            !children.is_empty(),
            "`{}` is a group with no rows",
            group.key
        );
        assert_eq_category(meta.category, group.category);
        for child in *children {
            let row = registry
                .find(child)
                .unwrap_or_else(|| panic!("`{}` child `{child}` is not registered", group.key));
            assert!(
                !matches!(row.kind, SettingKind::Group { .. }),
                "`{}` child `{child}` is a group",
                group.key
            );
            assert!(is_generic_row(child), "`{child}` is not a generic row");
        }
    }
}

fn assert_eq_category(left: SettingCategory, right: SettingCategory) {
    assert_eq!(left, right);
}
