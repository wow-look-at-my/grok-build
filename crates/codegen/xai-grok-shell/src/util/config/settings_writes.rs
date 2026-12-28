// Process-wide cache for `[ui].follow_up_behavior == "steer"`.

use super::persist::{update_config, update_config_removing};
use crate::agent::config::Feature;
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::UNIX_EPOCH;
use xai_grok_config::fs_atomic::BoundDest;

// --------------------------------------------------------------------------- Settings helpers: typed disk-write wrappers for each setting
// All route through `update_config`, then `merge_section`, then `save_config` ---------------------------------------------------------------------------

// Process-wide cache for `[ui].follow_up_behavior == "steer"`. The shell agent is a separate process from the pager, so an in-process atomic updated in the pager never reaches the turn loop
// Key the cache on config.json mtime instead A live settings write invalidates on the next safe-point drain (cheap stat; full parse only when the file changed) 0 = unknown, 1 = queue, 2 = steer.
const FOLLOW_UP_CACHE_UNKNOWN: u8 = 0;
const FOLLOW_UP_CACHE_QUEUE: u8 = 1;
const FOLLOW_UP_CACHE_STEER: u8 = 2;
static FOLLOW_UP_STEER_CACHE: AtomicU8 = AtomicU8::new(FOLLOW_UP_CACHE_UNKNOWN);
static FOLLOW_UP_STEER_MTIME_NS: AtomicU64 = AtomicU64::new(0);

fn follow_up_config_mtime_ns() -> u64 {
    let path = crate::util::config::user_config_path();
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Update the hot-path Steer cache (same-process tests / after a local write).
pub fn set_follow_up_steer_cache(steer: bool) {
    FOLLOW_UP_STEER_CACHE.store(
        if steer {
            FOLLOW_UP_CACHE_STEER
        } else {
            FOLLOW_UP_CACHE_QUEUE
        },
        Ordering::Relaxed,
    );
    FOLLOW_UP_STEER_MTIME_NS.store(follow_up_config_mtime_ns(), Ordering::Relaxed);
}

/// Whether Steer is enabled in this process. Hits disk only when the cache is cold or the `config.json` mtime has changed since the last resolve.
/// That lets the pager toggle Follow-up behavior live without restarting the shell agent. A failed effective-config load does not pin Queue: the previous cache is kept, or a cold failure returns false for this call only.
/// The cold failure writes neither QUEUE nor the mtime.
pub async fn follow_up_steer_enabled() -> bool {
    let mtime = follow_up_config_mtime_ns();
    let cached_mtime = FOLLOW_UP_STEER_MTIME_NS.load(Ordering::Relaxed);
    let cached = FOLLOW_UP_STEER_CACHE.load(Ordering::Relaxed);
    // A missing `config.json` reads as the first mtime. That is a stable state too, so the cache holds until the file appears.
    if cached != FOLLOW_UP_CACHE_UNKNOWN && mtime == cached_mtime {
        return cached == FOLLOW_UP_CACHE_STEER;
    }
    let root = match crate::config::load_effective_config() {
        Ok(root) => root,
        Err(_) => {
            // Transient load failure: do not cache Queue against this mtime.
            if cached != FOLLOW_UP_CACHE_UNKNOWN {
                return cached == FOLLOW_UP_CACHE_STEER;
            }
            return false;
        }
    };
    let enabled = super::load::load_config_from_toml(&root)
        .ui
        .follow_up_steer_enabled();
    FOLLOW_UP_STEER_CACHE.store(
        if enabled {
            FOLLOW_UP_CACHE_STEER
        } else {
            FOLLOW_UP_CACHE_QUEUE
        },
        Ordering::Relaxed,
    );
    FOLLOW_UP_STEER_MTIME_NS.store(mtime, Ordering::Relaxed);
    enabled
}

// The same mtime-keyed cache, for `[ui].required_answer`.
const REQUIRED_ANSWER_UNKNOWN: u8 = 0;
const REQUIRED_ANSWER_OFF: u8 = 1;
const REQUIRED_ANSWER_ON: u8 = 2;
static REQUIRED_ANSWER_CACHE: AtomicU8 = AtomicU8::new(REQUIRED_ANSWER_UNKNOWN);
static REQUIRED_ANSWER_MTIME_NS: AtomicU64 = AtomicU64::new(0);

/// Set the required-answer cache (same-process tests).
pub fn set_required_answer_cache(enabled: bool) {
    REQUIRED_ANSWER_CACHE.store(
        if enabled {
            REQUIRED_ANSWER_ON
        } else {
            REQUIRED_ANSWER_OFF
        },
        Ordering::Relaxed,
    );
    REQUIRED_ANSWER_MTIME_NS.store(follow_up_config_mtime_ns(), Ordering::Relaxed);
}

/// Whether `[ui].required_answer` is on. A settings write in the pager reaches a running session, because the cache key is the `config.json` mtime.
/// A failed config load keeps the cached value, or the default when there is none.
pub fn required_answer_enabled() -> bool {
    let mtime = follow_up_config_mtime_ns();
    let cached = REQUIRED_ANSWER_CACHE.load(Ordering::Relaxed);
    if cached != REQUIRED_ANSWER_UNKNOWN
        && mtime == REQUIRED_ANSWER_MTIME_NS.load(Ordering::Relaxed)
    {
        return cached == REQUIRED_ANSWER_ON;
    }
    let Ok(root) = crate::config::load_effective_config() else {
        if cached != REQUIRED_ANSWER_UNKNOWN {
            return cached == REQUIRED_ANSWER_ON;
        }
        return crate::agent::config::UiConfig::REQUIRED_ANSWER_DEFAULT;
    };
    let enabled = super::load::load_config_from_toml(&root)
        .ui
        .required_answer_enabled();
    set_required_answer_cache(enabled);
    REQUIRED_ANSWER_MTIME_NS.store(mtime, Ordering::Relaxed);
    enabled
}

// The same mtime-keyed cache, for `[ui].peer_messaging`.
const PEER_MESSAGING_UNKNOWN: u8 = 0;
const PEER_MESSAGING_OFF: u8 = 1;
const PEER_MESSAGING_ON: u8 = 2;
static PEER_MESSAGING_CACHE: AtomicU8 = AtomicU8::new(PEER_MESSAGING_UNKNOWN);
static PEER_MESSAGING_MTIME_NS: AtomicU64 = AtomicU64::new(0);

/// Set the peer-messaging cache (same-process tests).
pub fn set_peer_messaging_cache(enabled: bool) {
    PEER_MESSAGING_CACHE.store(
        if enabled {
            PEER_MESSAGING_ON
        } else {
            PEER_MESSAGING_OFF
        },
        Ordering::Relaxed,
    );
    PEER_MESSAGING_MTIME_NS.store(follow_up_config_mtime_ns(), Ordering::Relaxed);
}

/// Whether `[ui].peer_messaging` is on. The cache key is the `config.json` mtime, so a settings write reaches a running session.
/// A failed config load keeps the cached value, or the default when there is none.
pub fn peer_messaging_enabled() -> bool {
    let mtime = follow_up_config_mtime_ns();
    let cached = PEER_MESSAGING_CACHE.load(Ordering::Relaxed);
    if cached != PEER_MESSAGING_UNKNOWN && mtime == PEER_MESSAGING_MTIME_NS.load(Ordering::Relaxed)
    {
        return cached == PEER_MESSAGING_ON;
    }
    let Ok(root) = crate::config::load_effective_config() else {
        if cached != PEER_MESSAGING_UNKNOWN {
            return cached == PEER_MESSAGING_ON;
        }
        return crate::agent::config::UiConfig::PEER_MESSAGING_DEFAULT;
    };
    let enabled = super::load::load_config_from_toml(&root)
        .ui
        .peer_messaging_enabled();
    set_peer_messaging_cache(enabled);
    PEER_MESSAGING_MTIME_NS.store(mtime, Ordering::Relaxed);
    enabled
}

// The same mtime-keyed cache, for whether `[ui].model_input_display` shows the rows at all.
const MODEL_INPUT_SUMMARIES_UNKNOWN: u8 = 0;
const MODEL_INPUT_SUMMARIES_OFF: u8 = 1;
const MODEL_INPUT_SUMMARIES_ON: u8 = 2;
static MODEL_INPUT_SUMMARIES_CACHE: AtomicU8 = AtomicU8::new(MODEL_INPUT_SUMMARIES_UNKNOWN);
static MODEL_INPUT_SUMMARIES_MTIME_NS: AtomicU64 = AtomicU64::new(0);

/// Whether a "Sent to the model" row gets a summary: true unless `[ui].model_input_display` is `hidden`.
/// The cache key is the `config.json` mtime, so a settings write reaches a running session.
/// A failed config load keeps the cached value, or true when there is none.
pub fn model_input_summaries_wanted() -> bool {
    let mtime = follow_up_config_mtime_ns();
    let cached = MODEL_INPUT_SUMMARIES_CACHE.load(Ordering::Relaxed);
    if cached != MODEL_INPUT_SUMMARIES_UNKNOWN
        && mtime == MODEL_INPUT_SUMMARIES_MTIME_NS.load(Ordering::Relaxed)
    {
        return cached == MODEL_INPUT_SUMMARIES_ON;
    }
    let Ok(root) = crate::config::load_effective_config() else {
        return cached != MODEL_INPUT_SUMMARIES_OFF;
    };
    let wanted = super::load::load_config_from_toml(&root)
        .ui
        .model_input_display
        .as_deref()
        != Some("hidden");
    MODEL_INPUT_SUMMARIES_CACHE.store(
        if wanted {
            MODEL_INPUT_SUMMARIES_ON
        } else {
            MODEL_INPUT_SUMMARIES_OFF
        },
        Ordering::Relaxed,
    );
    MODEL_INPUT_SUMMARIES_MTIME_NS.store(mtime, Ordering::Relaxed);
    wanted
}

/// Persist `[ui].required_answer` via `update_config`.
pub async fn set_required_answer(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.required_answer = Some(value)).await
}

/// Env override for `[ui].todo_structure`. A session that runs with no Settings sheet has no other switch.
pub const TODO_STRUCTURE_ENV: &str = "GROK_TODO_STRUCTURE";

/// `raw` as an on or off word. Any other text is no override.
fn parse_switch(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Whether structured todos are on, given the value `[ui].todo_structure` resolves to. [`TODO_STRUCTURE_ENV`] wins over the file.
pub fn resolve_todo_structure(configured: bool) -> bool {
    std::env::var(TODO_STRUCTURE_ENV)
        .ok()
        .and_then(|raw| parse_switch(&raw))
        .unwrap_or(configured)
}

/// Persist `[ui].todo_structure` via `update_config`.
pub async fn set_todo_structure(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.todo_structure = Some(value)).await
}

/// Persist `[ui].peer_messaging` via `update_config`.
pub async fn set_peer_messaging(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.peer_messaging = Some(value)).await
}

/// Persist `[ui].compact_mode` via `update_config`.
pub async fn set_compact_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.compact_mode = value).await
}

/// Persist `[ui].show_timestamps` via `update_config`.
/// `UiConfig::show_timestamps` is `Option<bool>` (pager-side `None` means "use default"), so we wrap.
pub async fn set_show_timestamps(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_timestamps = Some(value)).await
}

/// Persist `[ui].show_timeline` via `update_config`.
/// The `Option<bool>` shape matches `show_timestamps`.
pub async fn set_show_timeline(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_timeline = Some(value)).await
}

pub async fn set_page_flip_on_send(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.page_flip_on_send = Some(value)).await
}

pub async fn set_confirm_before_rewind(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.confirm_before_rewind = Some(value)).await
}

/// Persist `[ui].stop_gate_ci_failing` via `update_config`.
pub async fn set_stop_gate_ci_failing(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.stop_gate_ci_failing = Some(value)).await
}

/// Persist `[ui].split_and_tee_commands` via `update_config`.
pub async fn set_split_and_tee_commands(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.split_and_tee_commands = Some(value)).await
}

/// Persist `[ui].stop_gate_unfinished_todos` via `update_config`.
pub async fn set_stop_gate_unfinished_todos(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.stop_gate_unfinished_todos = Some(value)).await
}

pub async fn set_dashboard_preview(value: bool) -> Result<()> {
    rewrite_user_config_locked("dashboard preview", move |path| {
        write_dashboard_preview(
            path,
            value,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

pub(super) fn write_dashboard_preview(
    path: &Path,
    value: bool,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, "dashboard preview", write, |root| {
        let ui = root
            .entry("ui".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .with_context(|| format!("{} `ui` must be an object", path.display()))?;
        ui.insert("dashboard_preview".to_owned(), toml::Value::Boolean(value));
        Ok(())
    })
}

/// Persist `ui.notifications.keep_awake` (`never` | `while_running` | `always`).
/// `update_config` has no model of `ui.notifications`, so this rewrites the raw object.
pub async fn set_notifications_keep_awake(value: String) -> Result<()> {
    rewrite_user_config_locked("keep awake", move |path| {
        write_notifications_keep_awake(
            path,
            &value,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

/// Also removes `sleep_prevention`: the pager reads it as an alias of `keep_awake`, and both keys together fail the whole section.
pub(super) fn write_notifications_keep_awake(
    path: &Path,
    value: &str,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, "keep awake", write, |root| {
        let ui = root
            .entry("ui".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .with_context(|| format!("{} `ui` must be an object", path.display()))?;
        let notifications = ui
            .entry("notifications".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .with_context(|| format!("{} `ui.notifications` must be an object", path.display()))?;
        notifications.remove("sleep_prevention");
        notifications.insert(
            "keep_awake".to_owned(),
            toml::Value::String(value.to_owned()),
        );
        Ok(())
    })
}

/// Run a raw-table rewrite of the user `config.json` under the config write guard.
/// For keys `update_config` cannot express (a deletion, or a table `save_config_locked` does not merge).
async fn rewrite_user_config_locked(
    what: &'static str,
    rewrite: impl FnOnce(&Path) -> Result<()> + Send + 'static,
) -> Result<()> {
    let guard = crate::util::config::persist::lock_config_writes()
        .await
        .map_err(|error| anyhow::anyhow!("lock config.json to save {what}: {error}"))?;
    guard
        .run_blocking(move || rewrite(&crate::util::config::mcp::user_config_path()))
        .await
        .map_err(|error| anyhow::anyhow!("{what} persistence task failed: {error}"))?
}

/// Read `path`, hand its root table to `edit`, and publish the result with `write`; `what` names the setting in every error.
fn rewrite_user_config_table(
    path: &Path,
    what: &str,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
    edit: impl FnOnce(&mut toml::map::Map<String, toml::Value>) -> Result<()>,
) -> Result<()> {
    let (destination, content) = crate::util::config::persist::read_follow_bound(path)
        .map_err(|error| anyhow::anyhow!("read {} to save {what}: {error}", path.display()))?;
    let mut document =
        crate::util::config::persist::parse_existing_config(destination.as_path(), &content)
            .map_err(|error| anyhow::anyhow!("parse {} to save {what}: {error}", path.display()))?;
    let root = document
        .as_table_mut()
        .with_context(|| format!("{} must contain a JSON object", path.display()))?;
    edit(root)?;
    let content =
        crate::util::config::persist::render_existing_config(destination.as_path(), &document)
            .map_err(|error| anyhow::anyhow!("serialize {} for {what}: {error}", path.display()))?;
    write(path, &destination, &content)
        .map_err(|error| anyhow::anyhow!("write {} to save {what}: {error}", path.display()))
}

/// Persist `[ui].combine_queued_prompts` via `update_config`.
pub async fn set_combine_queued_prompts(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.combine_queued_prompts = Some(value)).await
}

/// Persist `[ui].follow_up_behavior` (`"queue"` | `"steer"`).
pub async fn set_follow_up_behavior(value: String) -> Result<()> {
    // Keep the hot-path cache in sync before the disk write returns.
    set_follow_up_steer_cache(value == "steer");
    update_config(|cfg| cfg.ui.follow_up_behavior = Some(value)).await
}

/// Persist `[ui.contextual_hints].undo` via `update_config`.
pub async fn set_contextual_hint_undo(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.undo = Some(value)).await
}

/// Persist `[ui.contextual_hints].plan_mode` via `update_config`.
pub async fn set_contextual_hint_plan_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.plan_mode = Some(value)).await
}

/// Persist `[ui.contextual_hints].image_input` via `update_config`.
pub async fn set_contextual_hint_image_input(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.image_input = Some(value)).await
}

/// Persist `[ui.contextual_hints].send_now` via `update_config`.
pub async fn set_contextual_hint_send_now(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.send_now = Some(value)).await
}

/// Persist `[ui.contextual_hints].small_screen` via `update_config`.
pub async fn set_contextual_hint_small_screen(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.small_screen = Some(value)).await
}

/// Persist `[ui.contextual_hints].word_select` via `update_config`.
pub async fn set_contextual_hint_word_select(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.word_select = Some(value)).await
}

/// Persist `[ui.contextual_hints].export_copy` via `update_config`.
pub async fn set_contextual_hint_export_copy(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.export_copy = Some(value)).await
}

/// Persist `[ui.contextual_hints].ssh_wrap` via `update_config`.
pub async fn set_contextual_hint_ssh_wrap(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.ssh_wrap = Some(value)).await
}

/// Persist `[ui].theme` via `update_config`.
/// Caller must pass the canonical theme name (`groknight`, `tokyonight`, `auto`, etc.).
pub async fn set_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.theme = Some(value)).await
}

/// Persist `[ui].auto_dark_theme` via `update_config`.
/// `UiConfig::auto_dark_theme` is `Option<String>` holding a canonical theme name.
/// The pager's `load_auto_theme_config` filter rejects `auto` at read time to prevent a circular reference.
pub async fn set_auto_dark_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.auto_dark_theme = Some(value)).await
}

/// Persist `[ui].auto_light_theme` via `update_config`.
/// The shape matches [`set_auto_dark_theme`].
pub async fn set_auto_light_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.auto_light_theme = Some(value)).await
}

/// Maximum length (in bytes) accepted by [`set_default_model`].
/// It defends against callers bypassing catalog validation.
pub const MAX_DEFAULT_MODEL_LEN: usize = 256;

/// Persist `[models].default`. This is the only sanctioned writer of `models.default`. It routes through [`super::campaigns::persist_models_default`] so a user pick always dismisses an active campaign.
/// Do not persist `models.default` via raw `update_config`, or a campaign would keep overriding the user's choice. Caller must validate `value` against the model catalog first.
/// Empty string clears the field (falls back to remote/built-in default). Length over [`MAX_DEFAULT_MODEL_LEN`] returns `Err`.
pub async fn set_default_model(value: String) -> Result<()> {
    super::campaigns::persist_models_default(
        if value.is_empty() { None } else { Some(value) },
        None,
    )
    .await
}

/// Persist `[privacy].privacy_banner_acked` (RFC 3339 UTC dismiss time).
pub async fn set_privacy_banner_acked(acked_at_rfc3339: String) -> Result<()> {
    update_config(|cfg| {
        cfg.privacy.privacy_banner_acked = Some(acked_at_rfc3339);
    })
    .await
}

/// Persist `[telemetry].trace_upload`.
pub async fn set_trace_upload(value: bool) -> Result<()> {
    update_config(|cfg| {
        cfg.telemetry.trace_upload = Some(value);
    })
    .await
}

/// Persist `[features].feedback_trace_card`.
pub async fn set_feedback_trace_card(value: bool) -> Result<()> {
    update_config(|cfg| {
        cfg.features.feedback_trace_card = Some(value);
    })
    .await
}

/// Persist `models.definitions."<model_key>".context_window` in the user `config.json`.
/// `None` removes the key, and a block left empty goes with it.
pub async fn set_model_context_window(model_key: String, tokens: Option<u64>) -> Result<()> {
    if model_key.trim().is_empty() || model_key.len() > MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!("invalid model id {model_key:?}");
    }
    if tokens == Some(0) {
        anyhow::bail!("a context window must be at least 1 token");
    }
    rewrite_user_config_locked("context window", move |path| {
        write_model_context_window(
            path,
            &model_key,
            tokens,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

pub(super) fn write_model_context_window(
    path: &Path,
    model_key: &str,
    tokens: Option<u64>,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, "context window", write, |root| {
        apply_model_context_window(root, model_key, tokens).with_context(|| {
            format!(
                "{} `models.definitions` must be an object of objects",
                path.display()
            )
        })
    })
}

/// The TOML edit of [`write_model_context_window`], apart from the disk.
pub(crate) fn apply_model_context_window(
    root: &mut toml::map::Map<String, toml::Value>,
    model_key: &str,
    tokens: Option<u64>,
) -> Result<()> {
    let Some(tokens) = tokens else {
        let Some(models) = root.get_mut("model").and_then(toml::Value::as_table_mut) else {
            return Ok(());
        };
        if let Some(block) = models
            .get_mut(model_key)
            .and_then(toml::Value::as_table_mut)
        {
            block.remove("context_window");
            if block.is_empty() {
                models.remove(model_key);
            }
        }
        if models.is_empty() {
            root.remove("model");
        }
        return Ok(());
    };
    let value = i64::try_from(tokens).context("context window does not fit in a TOML integer")?;
    let models = root
        .entry("model".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("`models.definitions` is not an object")?;
    let block = models
        .entry(model_key.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .with_context(|| format!("`models.definitions.{model_key}` is not an object"))?;
    block.insert("context_window".to_owned(), toml::Value::Integer(value));
    Ok(())
}

/// Persist or remove a registry `features` key in the user `config.json`.
/// `None` deletes the key so the remote and default tiers apply again.
pub async fn set_feature_override(feature: Feature, value: Option<bool>) -> Result<()> {
    rewrite_user_config_locked(feature.path(), move |path| {
        write_feature_override(
            path,
            feature,
            value,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

pub(super) fn write_feature_override(
    path: &Path,
    feature: Feature,
    value: Option<bool>,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, feature.path(), write, |root| {
        match value {
            Some(flag) => {
                let features = root
                    .entry("features".to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .with_context(|| format!("{} `features` must be an object", path.display()))?;
                features.insert(feature.key().to_owned(), toml::Value::Boolean(flag));
            }
            None => {
                let table = root.get_mut("features").and_then(toml::Value::as_table_mut);
                if let Some(features) = table {
                    features.remove(feature.key());
                    if features.is_empty() {
                        root.remove("features");
                    }
                }
            }
        }
        Ok(())
    })
}

/// Persist one harness model slot into `[models]` via `update_config`. An
/// empty `value` clears the slot, and the slot goes back to what it falls
/// back to. `slot_id` must be one [`xai_grok_models::HARNESS_MODEL_SLOTS`]
/// lists; any other id is an error rather than a silently ignored write. The
/// caller validates the model against the catalog.
pub async fn set_harness_model(slot_id: &str, value: String) -> Result<()> {
    if value.len() > MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!(
            "model name too long ({} > {} bytes)",
            value.len(),
            MAX_DEFAULT_MODEL_LEN
        );
    }
    if xai_grok_models::slot_by_id(slot_id).is_none() {
        anyhow::bail!("unknown harness model slot '{slot_id}'");
    }
    // Clearing a slot has to REMOVE its key.
    let removals: Vec<(&str, &str)> = if value.is_empty() {
        vec![("models", slot_id)]
    } else {
        Vec::new()
    };
    let slot_id = slot_id.to_owned();
    update_config_removing(&removals, move |cfg| {
        let value = (!value.is_empty()).then_some(value);
        apply_harness_model(&mut cfg.models, &slot_id, value);
    })
    .await
}

/// Write one slot's model into `[models]`. `None` clears the field. Split out
/// of [`set_harness_model`] so the writer is exercised without the disk. A
/// test walks the slot table through this and reads the result back with
/// `Config::resolve_harness_model`.
pub(crate) fn apply_harness_model(
    m: &mut crate::agent::config::ModelsConfig,
    slot_id: &str,
    value: Option<String>,
) {
    match slot_id {
        "web_search" => m.web_search = value,
        "image_description" => m.image_description = value,
        "session_summary" => m.session_summary = value,
        "prompt_suggestion" => m.prompt_suggestion = value,
        "permission_classifier" => m.permission_classifier = value,
        "laziness_classifier" => m.laziness_classifier = value,
        "memory_recall" => m.memory_recall = value,
        "compaction" => m.compaction = value,
        "recap" => m.recap = value,
        "turn_summary" => m.turn_summary = value,
        "thinking_summary" => m.thinking_summary = value,
        "model_input_summary" => m.model_input_summary = value,
        "side_note" => m.side_note = value,
        "todo_capture" => m.todo_capture = value,
        "memory_flush" => m.memory_flush = value,
        "goal_planner" => m.goal_planner = value,
        "goal_strategist" => m.goal_strategist = value,
        "goal_skeptic" => m.goal_skeptic = value,
        "goal_summarizer" => m.goal_summarizer = value,
        // Unreachable: the id was checked against the slot table above.
        other => tracing::error!(slot = other, "harness model slot has no config field"),
    }
}

/// Persist the model of one model group into `[model_groups.<id>] model`. An
/// empty `value` removes the key. A non-empty write also removes the
/// `[models]` entry of each member, so no hidden per-slot pin stays behind.
pub async fn set_model_group_model(group_id: &str, value: String) -> Result<()> {
    if value.len() > MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!(
            "model name too long ({} > {} bytes)",
            value.len(),
            MAX_DEFAULT_MODEL_LEN
        );
    }
    let group_id = group_id.to_owned();
    rewrite_user_config_locked("model group", move |path| {
        rewrite_user_config_table(
            path,
            "model group",
            crate::util::config::persist::atomic_write_follow_bound,
            |root| apply_model_group_model(root, &group_id, &value),
        )
    })
    .await
}

/// The edit behind [`set_model_group_model`], on the parsed root table.
pub(crate) fn apply_model_group_model(
    root: &mut toml::map::Map<String, toml::Value>,
    group_id: &str,
    value: &str,
) -> Result<()> {
    let user: std::collections::BTreeMap<String, xai_grok_models::ModelGroupConfig> = root
        .get("model_groups")
        .cloned()
        .map(toml::Value::try_into)
        .transpose()
        .context("`models.groups` is invalid")?
        .unwrap_or_default();
    let groups = xai_grok_models::resolve_model_groups(&user).map_err(anyhow::Error::msg)?;
    let group = groups
        .iter()
        .find(|g| g.id == group_id)
        .with_context(|| format!("unknown model group '{group_id}'"))?;
    if value.is_empty() {
        let Some(all) = root
            .get_mut("model_groups")
            .and_then(toml::Value::as_table_mut)
        else {
            return Ok(());
        };
        if let Some(table) = all.get_mut(group_id).and_then(toml::Value::as_table_mut) {
            table.remove("model");
            if table.is_empty() {
                all.remove(group_id);
            }
        }
        if all.is_empty() {
            root.remove("model_groups");
        }
        return Ok(());
    }
    let table = root
        .entry("model_groups".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("`models.groups` must be an object")?
        .entry(group_id.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .with_context(|| format!("`models.groups.{group_id}` must be an object"))?;
    table.insert("model".to_owned(), toml::Value::String(value.to_owned()));
    if let Some(models) = root.get_mut("models").and_then(toml::Value::as_table_mut) {
        for member in &group.members {
            models.remove(*member);
        }
    }
    Ok(())
}

/// Persist one subagent type's model into `[subagents.models].<type>`. An
/// empty `value` removes the key and any table it leaves empty.
pub async fn set_subagent_model(agent_type: &str, value: String) -> Result<()> {
    if value.len() > MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!(
            "model name too long ({} > {} bytes)",
            value.len(),
            MAX_DEFAULT_MODEL_LEN
        );
    }
    if agent_type.trim().is_empty() {
        anyhow::bail!("subagent type must not be empty");
    }
    let agent_type = agent_type.to_owned();
    rewrite_user_config_locked("subagent model", move |path| {
        rewrite_user_config_table(
            path,
            "subagent model",
            crate::util::config::persist::atomic_write_follow_bound,
            |root| apply_subagent_model(root, &agent_type, &value),
        )
    })
    .await
}

/// The edit behind [`set_subagent_model`], on the parsed root table.
pub(crate) fn apply_subagent_model(
    root: &mut toml::map::Map<String, toml::Value>,
    agent_type: &str,
    value: &str,
) -> Result<()> {
    if value.is_empty() {
        let Some(subagents) = root
            .get_mut("subagents")
            .and_then(toml::Value::as_table_mut)
        else {
            return Ok(());
        };
        if let Some(models) = subagents
            .get_mut("models")
            .and_then(toml::Value::as_table_mut)
        {
            models.remove(agent_type);
            if models.is_empty() {
                subagents.remove("models");
            }
        }
        if subagents.is_empty() {
            root.remove("subagents");
        }
        return Ok(());
    }
    root.entry("subagents".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("`agents.subagents` must be an object")?
        .entry("models".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("`agents.subagents.models` must be an object")?
        .insert(agent_type.to_owned(), toml::Value::String(value.to_owned()));
    Ok(())
}

/// Bounds for [`set_max_thoughts_width`].
/// They mirror the pager's registry consts; a CI test pins the agreement.
const MAX_THOUGHTS_WIDTH_SHELL_MIN: i64 = 40;
const MAX_THOUGHTS_WIDTH_SHELL_MAX: i64 = 500;

/// Persist `[ui].max_thoughts_width` via `update_config`.
/// Defensively clamps to `[40, 500]` at the shell boundary.
pub async fn set_max_thoughts_width(value: i64) -> Result<()> {
    let clamped = value.clamp(MAX_THOUGHTS_WIDTH_SHELL_MIN, MAX_THOUGHTS_WIDTH_SHELL_MAX) as u16;
    update_config(|cfg| cfg.ui.max_thoughts_width = clamped).await
}

/// `value` raised to `min` and held inside `u32`. There is no other limit.
fn to_u32_at_least(value: i64, min: u32) -> u32 {
    value.clamp(i64::from(min), i64::from(u32::MAX)) as u32
}

/// Persist `[ui].min_output_tokens_per_sec`; `0` is off.
pub async fn set_min_output_tokens_per_sec(value: i64) -> Result<()> {
    let value = to_u32_at_least(value, 0);
    update_config(|cfg| cfg.ui.min_output_tokens_per_sec = Some(value)).await
}

/// Persist `[ui].output_rate_sustained_secs`.
pub async fn set_output_rate_sustained_secs(value: i64) -> Result<()> {
    use xai_grok_sampling_types::OutputRateFloorPolicy as Policy;
    let min = Policy::MIN_SUSTAINED_SECS as u32;
    let value = to_u32_at_least(value, min);
    update_config(|cfg| cfg.ui.output_rate_sustained_secs = Some(value)).await
}

/// Persist `[ui].output_rate_window_secs`.
pub async fn set_output_rate_window_secs(value: i64) -> Result<()> {
    use xai_grok_sampling_types::OutputRateFloorPolicy as Policy;
    let value = to_u32_at_least(value, Policy::MIN_WINDOW_SECS as u32);
    update_config(|cfg| cfg.ui.output_rate_window_secs = Some(value)).await
}

/// Persist `[ui].output_rate_max_retries`; a negative value is unlimited
pub async fn set_output_rate_max_retries(value: i64) -> Result<()> {
    let value = output_rate_max_retries_from_setting(value);
    update_config(|cfg| cfg.ui.output_rate_max_retries = Some(value)).await
}

/// The settings modal's integer for the retry budget: `-1` is unlimited.
pub fn output_rate_max_retries_from_setting(value: i64) -> u32 {
    use xai_grok_config_types::retry_budget::UNLIMITED;
    if value < 0 {
        return UNLIMITED;
    }
    value.min(i64::from(UNLIMITED - 1)) as u32
}

/// The inverse of [`output_rate_max_retries_from_setting`].
pub fn output_rate_max_retries_to_setting(value: u32) -> i64 {
    if value == xai_grok_config_types::retry_budget::UNLIMITED {
        return -1;
    }
    i64::from(value)
}

/// Persist `[ui].ttft_timeout_secs`; `0` is off.
pub async fn set_ttft_timeout_secs(value: i64) -> Result<()> {
    let value = to_u32_at_least(value, 0);
    update_config(|cfg| cfg.ui.ttft_timeout_secs = Some(value)).await
}

/// Persist `[ui].thinking_summary_history_window_secs`; `0` drops the time half
/// of the history selection.
pub async fn set_thinking_summary_history_window_secs(value: i64) -> Result<()> {
    let value = to_u32_at_least(value, 0);
    update_config(|cfg| cfg.ui.thinking_summary_history_window_secs = Some(value)).await
}

/// Persist `[ui].thinking_summary_history_min_count`; `0` drops the count half.
pub async fn set_thinking_summary_history_min_count(value: i64) -> Result<()> {
    let value = to_u32_at_least(value, 0);
    update_config(|cfg| cfg.ui.thinking_summary_history_min_count = Some(value)).await
}

/// Persist `[ui].scroll_speed` via `update_config`.
/// Defensively clamps to `[1, 100]` at the shell boundary.
pub async fn set_scroll_speed(value: i64) -> Result<()> {
    let clamped = value.clamp(1, 100) as u8;
    update_config(|cfg| cfg.ui.scroll_speed = Some(clamped)).await
}

/// Persist `[ui].scroll_mode` (`auto` | `wheel` | `trackpad`) via `update_config`.
pub async fn set_scroll_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.scroll_mode = Some(value)).await
}

/// Persist `[ui].invert_scroll` via `update_config`.
pub async fn set_invert_scroll(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.invert_scroll = Some(value)).await
}

/// Persist `[ui.display_refresh].auto_cadence_enabled` via `update_config`.
/// It writes only the nested field and does not replace the whole `display_refresh` object.
pub async fn set_display_refresh_auto_cadence(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.display_refresh.auto_cadence_enabled = Some(value)).await
}

/// Persist `[ui].scroll_lines` via `update_config`.
/// Defensively clamps to `[1, 10]` at the shell boundary.
pub async fn set_scroll_lines(value: i64) -> Result<()> {
    let clamped = value.clamp(1, 10) as u8;
    update_config(|cfg| cfg.ui.scroll_lines = Some(clamped)).await
}

/// Persist `[ui].remember_tool_approvals` via `update_config`.
pub async fn set_remember_tool_approvals(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.remember_tool_approvals = Some(value)).await
}

/// Persist `[ui].show_thinking_blocks` via `update_config`.
pub async fn set_show_thinking_blocks(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_thinking_blocks = Some(value)).await
}

/// Persist `[ui].thinking_summaries` via `update_config`. The config watcher
/// applies it to every running session.
pub async fn set_thinking_summaries(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.thinking_summaries = Some(value)).await
}

/// Persist `[ui].prompt_suggestions` via `update_config`.
pub async fn set_prompt_suggestions(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.prompt_suggestions = Some(value)).await
}

/// Persist `[toolset.ask_user_question].timeout_enabled` via `update_config` (the user tier of the shell's tiered resolver).
/// The effective value is re-resolved at agent build.
pub async fn set_ask_user_question_timeout_enabled(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ask_user_question.timeout_enabled = Some(value)).await
}

/// Persist `[ui].group_tool_verbs` via `update_config`.
pub async fn set_group_tool_verbs(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.group_tool_verbs = Some(value)).await
}

/// Persist `[ui].collapsed_edit_blocks` via `update_config`.
pub async fn set_collapsed_edit_blocks(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.collapsed_edit_blocks = Some(value)).await
}

/// Persist `[ui].keep_text_selection` (`flash` | `hold` | `word_select`).
/// Clears the legacy `selection_highlight_duration_ms` and the retired `double_click_action` keys it supersedes so the two can never drift.
/// This makes any Settings write a one-shot disk migration away from the legacy keys.
pub async fn set_keep_text_selection(value: String) -> Result<()> {
    update_config(|cfg| {
        cfg.ui.keep_text_selection = Some(value);
        cfg.ui.selection_highlight_duration_ms = None;
        cfg.ui.double_click_action = None;
    })
    .await
}

/// Persist `[ui].render_mermaid` via `update_config`.
/// Value is one of the canonical strings `auto` | `on` | `off`.
pub async fn set_render_mermaid(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.render_mermaid = Some(value)).await
}

/// Persist `[ui].model_input_display` via `update_config`.
/// Value is one of the canonical strings `hidden` | `collapsed` | `expanded`.
pub async fn set_model_input_display(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.model_input_display = Some(value)).await
}

/// Persist `[ui].copy_format` via `update_config`.
/// Value is one of the canonical strings `markdown` | `text`.
pub async fn set_copy_format(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.copy_format = Some(value)).await
}

/// Persist the request priority of `lane` in `[ui]`.
pub async fn set_request_priority(
    lane: xai_grok_sampling_types::RequestLane,
    priority: xai_grok_sampling_types::RequestPriority,
) -> Result<()> {
    use xai_grok_sampling_types::RequestLane;
    let value = Some(priority.as_canonical().to_owned());
    update_config(|cfg| match lane {
        RequestLane::Main => cfg.ui.request_priority = value,
        RequestLane::Background => cfg.ui.background_request_priority = value,
    })
    .await
}

/// Persist `[ui].hunk_tracker_mode` via `update_config`.
/// Value is one of the canonical strings `agent_only` | `all_dirty` | `off`.
/// Restart-required: the mode is read once at connect time.
pub async fn set_hunk_tracker_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.hunk_tracker_mode = Some(value)).await
}

/// Persist `[ui].voice_capture_mode` via `update_config`.
/// Value is one of the canonical strings `toggle` | `hold`.
pub async fn set_voice_capture_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_capture_mode = Some(value)).await
}

/// Persist `[ui].voice_stt_language` via `update_config`.
/// Value is a canonical language code from the settings catalog (`en`, `es`, …) or `auto` (system locale, falling back to English).
pub async fn set_voice_stt_language(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_stt_language = Some(value)).await
}

/// Persist `[ui].voice_keybind_enabled` via `update_config`.
/// When `false` the Ctrl+Space / F8 voice chord is ignored (`/voice` still works).
pub async fn set_voice_keybind_enabled(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_keybind_enabled = Some(value)).await
}

/// Persist `[ui].default_selected_permission` via `update_config`.
/// Value is one of the canonical strings from `DEFAULT_SELECTED_PERMISSION_CHOICES` (`default` | `allow_once` | `allow_always` | `reject`).
/// `default` is the "no preselection" sentinel.
pub async fn set_default_selected_permission(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.default_selected_permission = Some(value)).await
}

/// Persist `[ui].cancel_subagents_on_turn_cancel` via `update_config`.
/// Canonical values: `ask` (clear / prompt each time), `always_stop`, `always_continue`.
pub async fn set_cancel_subagents_on_turn_cancel(value: String) -> Result<()> {
    update_config(|cfg| {
        cfg.ui.cancel_subagents_on_turn_cancel = if value == "ask" { None } else { Some(value) };
    })
    .await
}

/// Persist `[cli].show_tips` via `update_config`.
/// Restart-required: `resolve_tips` reads this once at startup.
pub async fn set_show_tips(value: bool) -> Result<()> {
    update_config(|cfg| cfg.cli.show_tips = Some(value)).await
}

/// A memory option that the settings modal edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySetting {
    /// The embedding model, as `<provider id>/<slug>`. Its provider gives the endpoint and the key.
    EmbeddingModel,
}

/// The `memory.embedding` keys that route a model by hand.
const EMBEDDING_ROUTE_KEYS: [&str; 3] = ["base_url", "api_key_env", "dimensions"];

impl MemorySetting {
    pub const ALL: [MemorySetting; 1] = [MemorySetting::EmbeddingModel];

    /// The settings key, which is the JSON config path.
    pub fn key(self) -> &'static str {
        match self {
            MemorySetting::EmbeddingModel => "memory.embedding.model",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.key() == key)
    }

    /// The internal table path of the key, and the key name in the last table.
    fn location(self) -> (&'static [&'static str], &'static str) {
        match self {
            MemorySetting::EmbeddingModel => (&["memory", "embedding"], "model"),
        }
    }
}

/// A value for a [`MemorySetting`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemorySettingValue {
    Bool(bool),
    Text(String),
}

/// The memory options as the config holds them. `None` means the key is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySettingsMirror {
    pub embedding_model: Option<String>,
    /// An endpoint that the config file names by hand. The settings modal shows it and never edits it.
    pub embedding_base_url: Option<String>,
}

/// Read the memory options from a config root in the internal layout.
pub fn read_memory_settings(root: &toml::Value) -> MemorySettingsMirror {
    let embedding = root
        .get("memory")
        .and_then(|memory| memory.get("embedding"));
    let text = |key: &str| {
        embedding
            .and_then(|table| table.get(key))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    MemorySettingsMirror {
        embedding_model: text("model"),
        embedding_base_url: text("base_url"),
    }
}

/// Persist a memory option in the user `config.json`.
pub async fn set_memory_setting(setting: MemorySetting, value: MemorySettingValue) -> Result<()> {
    rewrite_user_config_locked(setting.key(), move |path| {
        write_memory_setting(
            path,
            setting,
            &value,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

pub(super) fn write_memory_setting(
    path: &Path,
    setting: MemorySetting,
    value: &MemorySettingValue,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, setting.key(), write, |root| {
        apply_memory_setting(root, setting, value)
    })
}

/// The TOML edit of [`set_memory_setting`], apart from the disk.
/// A removal also removes the tables that it leaves empty.
pub(crate) fn apply_memory_setting(
    root: &mut toml::map::Map<String, toml::Value>,
    setting: MemorySetting,
    value: &MemorySettingValue,
) -> Result<()> {
    let new_value = match (setting, value) {
        (MemorySetting::EmbeddingModel, MemorySettingValue::Text(text)) => {
            let text = text.trim();
            (!text.is_empty()).then(|| toml::Value::String(text.to_owned()))
        }
        (setting, value) => {
            anyhow::bail!("`{}` does not take the value {value:?}", setting.key())
        }
    };
    let (tables, key) = setting.location();
    if setting == MemorySetting::EmbeddingModel {
        for route_key in EMBEDDING_ROUTE_KEYS {
            remove_and_prune(root, tables, route_key);
        }
    }
    match new_value {
        Some(new_value) => {
            let mut table = root;
            for name in tables {
                table = table
                    .entry((*name).to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .with_context(|| format!("`{name}` is not an object"))?;
            }
            table.insert(key.to_owned(), new_value);
        }
        None => remove_and_prune(root, tables, key),
    }
    Ok(())
}

/// Remove `key` under the `tables` path, then each table on that path that is left empty.
fn remove_and_prune(root: &mut toml::map::Map<String, toml::Value>, tables: &[&str], key: &str) {
    let Some((first, rest)) = tables.split_first() else {
        root.remove(key);
        return;
    };
    let Some(child) = root.get_mut(*first).and_then(toml::Value::as_table_mut) else {
        return;
    };
    remove_and_prune(child, rest, key);
    if child.is_empty() {
        root.remove(*first);
    }
}

/// Persist `enabled` on the hop `hop_id` of `models.providers."<provider_id>".hops` in the user `config.json`.
pub async fn set_hop_enabled(provider_id: String, hop_id: String, enabled: bool) -> Result<()> {
    rewrite_user_config_locked("hop toggle", move |path| {
        write_hop_enabled(
            path,
            &provider_id,
            &hop_id,
            enabled,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

pub(super) fn write_hop_enabled(
    path: &Path,
    provider_id: &str,
    hop_id: &str,
    enabled: bool,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, "hop toggle", write, |root| {
        apply_hop_enabled(root, provider_id, hop_id, enabled)
            .with_context(|| format!("in {}", path.display()))
    })
}

/// The TOML edit of [`write_hop_enabled`], apart from the disk. A hop the user
/// config does not hold is an error: a toggle that wrote nothing reads as done.
pub(crate) fn apply_hop_enabled(
    root: &mut toml::map::Map<String, toml::Value>,
    provider_id: &str,
    hop_id: &str,
    enabled: bool,
) -> Result<()> {
    let hops = root
        .get_mut("model_providers")
        .and_then(|providers| providers.get_mut(provider_id))
        .and_then(|provider| provider.get_mut("hops"))
        .and_then(toml::Value::as_array_mut)
        .with_context(|| {
            format!("`models.providers.{provider_id}.hops` is not in the user config")
        })?;
    let hop = hops
        .iter_mut()
        .filter_map(toml::Value::as_table_mut)
        .find(|hop| hop.get("id").and_then(toml::Value::as_str) == Some(hop_id))
        .with_context(|| format!("`models.providers.{provider_id}.hops` has no hop `{hop_id}`"))?;
    if hop.get("optional").and_then(toml::Value::as_bool) != Some(true) {
        anyhow::bail!("hop `{hop_id}` is not optional, so it cannot be turned off");
    }
    hop.insert("enabled".to_owned(), toml::Value::Boolean(enabled));
    Ok(())
}

/// One value that a `/settings` row writes to its own key in `config.json`.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigSettingValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// Delete the key, so the documented default applies.
    Remove,
}

/// Persist a config-file setting at the JSON path `json_path`.
/// The file layout and every sibling key stay as they are.
pub async fn set_config_setting(json_path: &'static str, value: ConfigSettingValue) -> Result<()> {
    rewrite_user_config_locked("config setting", move |path| {
        write_config_setting(
            path,
            json_path,
            &value,
            crate::util::config::persist::atomic_write_follow_bound,
        )
    })
    .await
}

/// The disk half of [`set_config_setting`], with the writer injected.
pub(super) fn write_config_setting(
    path: &Path,
    json_path: &str,
    value: &ConfigSettingValue,
    write: impl FnOnce(&Path, &BoundDest, &str) -> std::io::Result<()>,
) -> Result<()> {
    rewrite_user_config_table(path, "config setting", write, |root| {
        apply_config_setting(root, json_path, value)
    })
}

/// The TOML edit of [`set_config_setting`], on the parsed internal root table.
/// A removal also removes each table it leaves empty.
pub(crate) fn apply_config_setting(
    root: &mut toml::map::Map<String, toml::Value>,
    json_path: &str,
    value: &ConfigSettingValue,
) -> Result<()> {
    let internal = xai_grok_config::layout::json_path_to_internal(json_path);
    let path: Vec<&str> = internal.split('.').filter(|s| !s.is_empty()).collect();
    if path.is_empty() {
        anyhow::bail!("config setting path `{json_path}` is empty");
    }
    if matches!(value, ConfigSettingValue::Remove) {
        remove_config_path(root, &path);
        return Ok(());
    }
    let leaf = match value {
        ConfigSettingValue::Bool(b) => toml::Value::Boolean(*b),
        ConfigSettingValue::Int(i) => toml::Value::Integer(*i),
        ConfigSettingValue::Float(f) => toml::Value::Float(*f),
        ConfigSettingValue::Text(s) => toml::Value::String(s.clone()),
        ConfigSettingValue::Remove => unreachable!("handled above"),
    };
    let (last, parents) = path
        .split_last()
        .context("a config setting path has a leaf")?;
    let mut table = root;
    for segment in parents {
        table = table
            .entry((*segment).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .with_context(|| format!("`{json_path}`: `{segment}` is not an object"))?;
    }
    table.insert((*last).to_owned(), leaf);
    Ok(())
}

/// Remove the value at `path`, then each table along the path that the removal emptied.
fn remove_config_path(root: &mut toml::map::Map<String, toml::Value>, path: &[&str]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        root.remove(*first);
        return;
    }
    let Some(child) = root.get_mut(*first).and_then(toml::Value::as_table_mut) else {
        return;
    };
    remove_config_path(child, rest);
    if child.is_empty() {
        root.remove(*first);
    }
}
