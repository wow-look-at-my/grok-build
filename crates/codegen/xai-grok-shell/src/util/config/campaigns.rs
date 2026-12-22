//! The campaign-governed `Config` fields: resolving them from the campaign overlay and dismissing a campaign when the user sets one.
//! The overlay itself (remote cache, dismiss state, effective config) lives in [`xai_grok_config::effective_config`].
//!
//! Design, invariants, and the "adding a second governed field" recipe are documented alongside this module.

use xai_grok_config::ConfigLayers;
use xai_grok_config::campaigns::{CampaignEntry, ids_touching_paths};
use xai_grok_config::config_override::{PatchPath, patch_touches_any};
use xai_grok_config::effective_config::{
    CampaignOverlay, CampaignSources, cached_remote_campaigns, dismiss_campaign_ids,
    remote_campaigns_from_settings, resolve_dismissable_campaigns, set_remote_campaigns,
};
use xai_grok_sampling_types::{RequestLane, RequestPriority};

/// The remote/override-aware effective config.
pub fn load_effective_config() -> std::io::Result<toml::Value> {
    load_effective_config_with_layers().map(|loaded| loaded.effective)
}

/// [`load_effective_config`] plus its inputs, for a caller that also reads the layers one by one.
pub fn load_effective_config_with_layers()
-> std::io::Result<xai_grok_config::effective_config::EffectiveConfigLayers> {
    let loaded = xai_grok_config::effective_config::load_effective_config_with_layers()?;
    allow_urls_written_in_config(&loaded.layers);
    apply_max_parallel_requests(&loaded.effective);
    apply_request_priorities(&loaded.effective);
    Ok(loaded)
}

/// Effective config with **disk campaigns only**: no remote cache, no `GROK_CAMPAIGNS_OVERRIDE`.
/// One-shot CLI entrypoints that never fetch remote settings use this.
/// Calling [`load_effective_config`] there would silently resolve against a never-seeded cache.
pub fn load_effective_config_disk_only() -> std::io::Result<toml::Value> {
    let layers = ConfigLayers::load()?;
    allow_urls_written_in_config(&layers);
    let effective = layers.effective_config_disk_only();
    apply_max_parallel_requests(&effective);
    apply_request_priorities(&effective);
    Ok(effective)
}

/// Every load of the config sets the process-wide request cap, so a startup
/// and a reload both apply `[ui].max_parallel_requests`.
fn apply_max_parallel_requests(effective: &toml::Value) {
    match max_parallel_requests(effective) {
        Ok(limit) => xai_grok_sampler::set_max_parallel_requests(limit),
        Err(value) => {
            static REPORTED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
            #[allow(clippy::disallowed_methods)]
            let mut reported = REPORTED
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if reported.as_deref() != Some(value.as_str()) {
                tracing::error!(
                    value = %value,
                    limit = xai_grok_sampler::request_slots::global().limit(),
                    "`ui.max_parallel_requests` must be a whole number, 0 or more; the cap keeps its current value"
                );
                *reported = Some(value);
            }
        }
    }
}

/// `[ui].max_parallel_requests`, or the default when unset.
fn max_parallel_requests(effective: &toml::Value) -> Result<u32, String> {
    let Some(value) = effective
        .get("ui")
        .and_then(|ui| ui.get("max_parallel_requests"))
    else {
        return Ok(crate::agent::config::UiConfig::MAX_PARALLEL_REQUESTS_DEFAULT);
    };
    value
        .as_integer()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| value.to_string())
}

/// Every load of the config sets the priority of each lane, so the next request of a running session takes a change.
fn apply_request_priorities(effective: &toml::Value) {
    for lane in RequestLane::ALL {
        match request_priority(effective, lane) {
            Ok(priority) => xai_grok_sampler::set_request_priority(lane, priority),
            Err(value) => tracing::error!(
                key = lane.setting_key(),
                value = %value,
                priority = xai_grok_sampler::request_priority(lane).as_canonical(),
                "a request priority in `ui` must be auto, flex, standard, priority or ultrafast; the priority keeps its current value"
            ),
        }
    }
}

/// The priority that `[ui]` names for `lane`, or `Auto` when unset.
fn request_priority(effective: &toml::Value, lane: RequestLane) -> Result<RequestPriority, String> {
    let Some(value) = effective
        .get("ui")
        .and_then(|ui| ui.get(lane.setting_key()))
    else {
        return Ok(RequestPriority::Auto);
    };
    value
        .as_str()
        .and_then(RequestPriority::from_canonical)
        .ok_or_else(|| value.to_string())
}

/// A URL the user or their admin wrote in a config file is an endpoint they
/// chose. Campaigns and remote settings are left out: nobody local wrote them.
fn allow_urls_written_in_config(layers: &ConfigLayers) {
    let mut origins = Vec::new();
    for layer in [&layers.user, &layers.managed, &layers.system_managed] {
        collect_url_origins(layer, &mut origins);
    }
    origins.sort();
    origins.dedup();
    xai_grok_extra_ca::endpoint_allowlist::set_config_urls(origins);
}

/// The origin of every `*url` string value in `value`, at any depth.
pub(crate) fn collect_url_origins(value: &toml::Value, out: &mut Vec<String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, v) in table {
                if let toml::Value::String(s) = v
                    && key.to_ascii_lowercase().ends_with("url")
                    && let Ok(url) = xai_grok_net::Url::parse(s.trim())
                    && matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                {
                    out.push(url.origin().ascii_serialization());
                } else {
                    collect_url_origins(v, out);
                }
            }
        }
        toml::Value::Array(items) => items.iter().for_each(|v| collect_url_origins(v, out)),
        _ => {}
    }
}

#[cfg(test)]
mod config_url_tests {
    use super::collect_url_origins;

    #[test]
    fn every_url_the_config_names_is_collected_as_an_origin() {
        let cfg: toml::Value = toml::from_str(
            r#"
            [model_providers.internal]
            base_url = "http://10.0.0.5:8080/v1"
            models_list_url = "https://list.internal/models"
            [model.x]
            api_base_url = "https://gw.internal:9443/api/v1"
            [endpoints]
            allowed_endpoints = ["ignored.example"]
            [mcp_servers.m]
            url = "https://mcp.internal/sse"
            command = "not-a-url"
            "#,
        )
        .unwrap();
        let mut out = Vec::new();
        collect_url_origins(&cfg, &mut out);
        out.sort();
        assert_eq!(
            out,
            [
                "http://10.0.0.5:8080",
                "https://gw.internal:9443",
                "https://list.internal",
                "https://mcp.internal",
            ]
        );
    }

    #[test]
    fn a_collected_origin_passes_the_allowlist_check() {
        let entries = vec!["http://10.0.0.5:8080".to_owned()];
        assert!(
            xai_grok_extra_ca::endpoint_allowlist::check_against(
                "http://10.0.0.5:8080/v1/chat/completions",
                &entries
            )
            .is_ok()
        );
        assert!(
            xai_grok_extra_ca::endpoint_allowlist::check_against(
                "https://cli-chat-proxy.grok.invalid/v1/chat/completions",
                &entries
            )
            .is_err()
        );
    }
}

/// The effective `models.default` while an **active** campaign drives it, plus the pre-campaign base value it overrode.
pub struct CampaignModelsDefault {
    /// The campaign-nudged default model.
    pub value: String,
    /// The pre-campaign base `models.default` (`None` when the user had none).
    pub pre_campaign: Option<String>,
}

/// `None` unless an active (non-dismissed, kill-switch-respecting, requirements-losing) campaign changes the effective `models.default`.
/// Session creation uses this to apply a campaign to `/new` even when remote settings arrived only after boot. The `ModelsManager`'s `current_model_id` was resolved pre-campaign.
/// `ModelsManager::apply_config` deliberately never re-targets it on a campaign-only flip, so `/new` re-evaluates here. Reading the dismiss state fresh makes a `/model` pick win instantly. [`persist_user_choice`] records the dismissal before the config write, so the very next `/new` resolves campaign-free.
pub fn campaign_driven_models_default() -> Option<CampaignModelsDefault> {
    let layers = ConfigLayers::load().ok()?;
    campaign_driven_models_default_from(
        &layers,
        &CampaignSources::from_process(cached_remote_campaigns()),
    )
}

/// Env-free resolution core of [`campaign_driven_models_default`] (unit-testable without touching `GROK_HOME` or the process-global cache).
fn campaign_driven_models_default_from(
    layers: &ConfigLayers,
    sources: &CampaignSources,
) -> Option<CampaignModelsDefault> {
    let CampaignOverlay {
        base,
        active,
        effective,
    } = CampaignOverlay::new(layers, sources);
    if active.is_empty() {
        return None;
    }
    let base_value = read_path(&base, MODELS_DEFAULT_PATH);
    let value = read_path(&effective, MODELS_DEFAULT_PATH);
    if value == base_value {
        return None;
    }
    Some(CampaignModelsDefault {
        value: as_string(value)?,
        pre_campaign: as_string(base_value),
    })
}

fn read_path(tree: &toml::Value, path: PatchPath) -> Option<toml::Value> {
    let mut cur = tree;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur.clone())
}

fn as_string(v: Option<toml::Value>) -> Option<String> {
    v.and_then(|v| v.as_str().map(str::to_owned))
}

/// Resolved campaign state for one [`CampaignField`] after the overlay.
struct CampaignFieldValue {
    /// Effective value (campaign value if it won, else the merged base value).
    value: Option<toml::Value>,
    /// Whether an active campaign actually changed the effective value.
    driven: bool,
    /// Pre-campaign value to recover to; `Some` only when `driven` and the base had one.
    recovery: Option<toml::Value>,
}

/// A config field a campaign may temporarily override until the user sets it. `apply_campaign_fields` drives every [`CAMPAIGN_FIELDS`] entry, so the resolve pass is one row here.
/// A field still needs its runtime state and a `persist_*` writer through [`persist_user_choice`]. It also needs any field-specific reaction (e.g. the model catalog-miss/live-session handling in `agent::remote_config`).
struct CampaignField {
    /// Path into the effective config; also the dismiss key shared with the writer.
    path: PatchPath,
    /// Store the resolved value, flag, and recovery onto the agent config.
    store: fn(&mut crate::agent::config::Config, CampaignFieldValue),
    /// Clear the campaign-driven flag and recovery (value untouched).
    /// Used when resolution fails so the runtime state is defined (fail closed, matching the apply path) instead of stale.
    reset: fn(&mut crate::agent::config::Config),
}

/// Path of the `models.default` campaign field, shared by the registry row and its dismiss writer so the two can't drift.
const MODELS_DEFAULT_PATH: PatchPath = &["models", "default"];

const CAMPAIGN_FIELDS: &[CampaignField] = &[CampaignField {
    path: MODELS_DEFAULT_PATH,
    store: |cfg, r| {
        cfg.models.default = as_string(r.value);
        cfg.models.default_is_campaign_driven = r.driven;
        cfg.models.pre_campaign_default = as_string(r.recovery);
    },
    reset: |cfg| {
        cfg.models.default_is_campaign_driven = false;
        cfg.models.pre_campaign_default = None;
    },
}];

/// Resolve each [`CAMPAIGN_FIELDS`] entry's value, campaign-driven flag, and recovery value from the campaign overlay and store them onto `cfg`.
/// Pure given the resolved `base`/`effective`/`active`; the I/O lives in [`sync_campaign_fields`].
fn apply_campaign_fields(
    cfg: &mut crate::agent::config::Config,
    base: &toml::Value,
    effective: &toml::Value,
    active: &[CampaignEntry],
) {
    for field in CAMPAIGN_FIELDS {
        let value = read_path(effective, field.path);
        let base_value = read_path(base, field.path);
        // A campaign only *drives* a field when it actually changed the effective value
        // Requirements are re-merged after campaigns, so an admin pin wins and the campaign patch is a no-op (don't flag it)
        let driven = value != base_value
            && active
                .iter()
                .any(|e| patch_touches_any(&e.patch, &[field.path]));
        let recovery = if driven { base_value } else { None };
        (field.store)(
            cfg,
            CampaignFieldValue {
                value,
                driven,
                recovery,
            },
        );
    }
}

/// Seed the remote cache, then set every [`CAMPAIGN_FIELDS`] entry (value, flag, and recovery) from the campaign overlay.
/// Finally re-apply requirements so admin pins win.
pub fn sync_campaign_fields(cfg: &mut crate::agent::config::Config) {
    let remote = remote_campaigns_from_settings(cfg.remote_settings.as_ref());
    // Seed the process-global cache from the parse we already did (skip on `None` so a failed fetch can't clobber a previously-seeded cache)
    if cfg.remote_settings.is_some() {
        set_remote_campaigns(remote.clone());
    }
    let Ok(layers) = ConfigLayers::load() else {
        // Fail closed like the apply path: leave the field values as loaded but clear the campaign-driven flags/recovery so they can't go stale
        // A stale flag would mislabel a user value as campaign-driven, or vice versa disable the live-session guard for a campaign value
        tracing::warn!("campaigns: config layer load failed; clearing campaign-driven field state");
        for field in CAMPAIGN_FIELDS {
            (field.reset)(cfg);
        }
        return;
    };
    let overlay = CampaignOverlay::new(&layers, &CampaignSources::from_process(remote));
    apply_campaign_fields(cfg, &overlay.base, &overlay.effective, &overlay.active);
    let _ = crate::config::apply_requirements(cfg);
}

/// Dismiss any active campaign whose patch touches `path`, then persist the setting via `update_config`.
/// This is the single field-keyed chokepoint: a new campaign-governable field is one call here with no per-field dismiss wiring.
/// The dismiss is recorded **before** the config write so a crash between the two can't leave the campaign active over the user's just-saved value. If the dismiss lands but the write fails, the dismiss stands: failure leans toward not nudging.
pub(super) async fn persist_user_choice(
    path: PatchPath,
    write: impl FnOnce(&mut super::mcp::Config),
) -> anyhow::Result<()> {
    // Config-layer reads and the flock'd read-modify-write are blocking I/O; keep them off the async worker The task is awaited before the config write so the dismiss-before-write ordering above holds
    // A panicked/cancelled dismiss task must NOT abort the user's write Bookkeeping failure is logged and the write proceeds (the campaign may re-nudge; the pick is never lost)
    let dismissed = xai_spawn::spawn_blocking(move || {
        let ids = ids_touching_paths(&resolve_dismissable_campaigns(), &[path]);
        if !ids.is_empty() {
            tracing::info!(
                ?ids,
                ?path,
                "campaigns: dismissed after the user set the field"
            );
            dismiss_campaign_ids(ids);
        }
    })
    .await;
    if let Err(e) = dismissed {
        tracing::warn!(error = %e, "campaigns: dismiss bookkeeping task failed; persisting the choice anyway");
    }
    super::persist::update_config(write).await
}

/// Persist the default model (and optional reasoning effort) through [`persist_user_choice`].
/// Picking a model thus dismisses a campaign nudging `models.default`.
/// `None` clears the field.
pub async fn persist_models_default(
    value: Option<String>,
    reasoning_effort: Option<xai_grok_sampling_types::ReasoningEffort>,
) -> anyhow::Result<()> {
    let s = value.unwrap_or_default();
    if s.len() > super::settings_writes::MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!(
            "model name too long ({} > {} bytes)",
            s.len(),
            super::settings_writes::MAX_DEFAULT_MODEL_LEN
        );
    }
    persist_user_choice(MODELS_DEFAULT_PATH, move |cfg| {
        cfg.models.default = if s.is_empty() { None } else { Some(s) };
        if let Some(effort) = reasoning_effort {
            cfg.models.default_reasoning_effort = Some(effort);
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn max_parallel_requests_reads_the_ui_key() {
        let parse = |text: &str| max_parallel_requests(&toml::from_str(text).unwrap());
        assert_eq!(parse(""), Ok(7), "unset is the default of 7");
        assert_eq!(
            crate::agent::config::UiConfig::MAX_PARALLEL_REQUESTS_DEFAULT,
            xai_grok_sampler::DEFAULT_MAX_PARALLEL_REQUESTS,
            "the config default and the sampler's startup default must agree"
        );
        assert_eq!(parse("[ui]\nmax_parallel_requests = 3"), Ok(3));
        assert_eq!(parse("[ui]\nmax_parallel_requests = 0"), Ok(0));
        assert!(parse("[ui]\nmax_parallel_requests = -1").is_err());
        assert!(parse("[ui]\nmax_parallel_requests = \"4\"").is_err());
    }

    #[test]
    fn each_lane_reads_its_own_priority_key() {
        let parse = |text: &str, lane| request_priority(&toml::from_str(text).unwrap(), lane);
        let main_only = "[ui]\nrequest_priority = \"priority\"";
        assert_eq!(
            parse(main_only, RequestLane::Main),
            Ok(RequestPriority::Priority)
        );
        assert_eq!(
            parse(main_only, RequestLane::Background),
            Ok(RequestPriority::Auto),
            "an unset background priority does not take the main one"
        );
        assert_eq!(
            parse(
                "[ui]\nbackground_request_priority = \"flex\"",
                RequestLane::Background
            ),
            Ok(RequestPriority::Flex)
        );
        assert!(parse("[ui]\nrequest_priority = \"turbo\"", RequestLane::Main).is_err());
    }

    fn models_default_patch(default: &str) -> toml::Table {
        let mut models = toml::map::Map::new();
        models.insert("default".into(), toml::Value::String(default.into()));
        let mut t = toml::map::Map::new();
        t.insert("models".into(), toml::Value::Table(models));
        t
    }

    /// `campaign_driven_models_default_from` tracks remote entries and dismissals.
    /// It is `Some` while the campaign is active and `None` the instant its dismissal lands, so a `/new` right after a `/model` pick never re-nudges.
    #[test]
    fn campaign_driven_models_default_tracks_remote_and_dismissals() {
        let layers = ConfigLayers {
            user: toml::from_str("[models]\ndefault = \"config-model\"\n").unwrap(),
            ..Default::default()
        };
        let remote = vec![CampaignEntry {
            id: "t-models-nudge".into(),
            patch: models_default_patch("campaign-model"),
        }];
        let sources = |dismissed: HashSet<String>| CampaignSources {
            remote: remote.clone(),
            dismissed,
            ..CampaignSources::default()
        };

        let nudge = campaign_driven_models_default_from(&layers, &sources(HashSet::new()))
            .expect("active campaign drives the default");
        assert_eq!(nudge.value, "campaign-model");
        assert_eq!(nudge.pre_campaign.as_deref(), Some("config-model"));

        // A dismissal (what a `/model` pick records first) deactivates the nudge for the very next resolution
        let dismissed: HashSet<String> = ["t-models-nudge".to_string()].into_iter().collect();
        assert!(
            campaign_driven_models_default_from(&layers, &sources(dismissed)).is_none(),
            "a dismissed campaign must not nudge"
        );

        // A campaign that loses to a requirements pin never reports campaign-driven
        let mut pinned = layers.clone();
        pinned.user_requirements =
            Some(toml::from_str("[models]\ndefault = \"config-model\"\n").unwrap());
        assert!(
            campaign_driven_models_default_from(&pinned, &sources(HashSet::new())).is_none(),
            "a requirements-pinned default must not report campaign-driven"
        );
    }

    /// Contract: `persist_user_choice(["models","default"], ..)` dismisses only campaigns that touch that path, never a sibling-field campaign.
    /// The full wiring (set_default_model, then persist, then dismiss) is covered end to end by the pager `pty_e2e` campaign test.
    #[test]
    fn models_default_persist_targets_only_model_campaigns() {
        let model_campaign = CampaignEntry {
            id: "release".into(),
            patch: models_default_patch("new-model"),
        };
        let other_campaign = CampaignEntry {
            id: "other".into(),
            patch: toml::from_str::<toml::Table>("[features]\nweb_fetch = true\n").unwrap(),
        };
        let path: &[PatchPath] = &[&["models", "default"]];
        let ids = ids_touching_paths(&[model_campaign, other_campaign], path);
        assert_eq!(ids, vec!["release".to_string()]);
    }

    /// `apply_campaign_fields` flags a field campaign-driven only when the campaign actually changed the effective value.
    /// A campaign win sets the flag and recovery, but a requirements win (effective == base) does not (and stores no recovery).
    #[test]
    fn campaign_field_flags_campaign_win_not_requirements_win() {
        let active = vec![CampaignEntry {
            id: "release".into(),
            patch: models_default_patch("campaign-model"),
        }];
        let base: toml::Value = toml::from_str("[models]\ndefault = \"base-model\"\n").unwrap();

        // Campaign won the effective default.
        let mut cfg = crate::agent::config::Config::default();
        let won: toml::Value = toml::from_str("[models]\ndefault = \"campaign-model\"\n").unwrap();
        apply_campaign_fields(&mut cfg, &base, &won, &active);
        assert_eq!(cfg.models.default.as_deref(), Some("campaign-model"));
        assert!(cfg.models.default_is_campaign_driven);
        assert_eq!(
            cfg.models.pre_campaign_default.as_deref(),
            Some("base-model")
        );

        // Requirements re-merge clobbered the campaign back to the base value.
        let mut cfg = crate::agent::config::Config::default();
        apply_campaign_fields(&mut cfg, &base, &base, &active);
        assert_eq!(cfg.models.default.as_deref(), Some("base-model"));
        assert!(!cfg.models.default_is_campaign_driven);
        assert_eq!(cfg.models.pre_campaign_default, None);

        // No active campaign touching the field: never driven.
        let mut cfg = crate::agent::config::Config::default();
        apply_campaign_fields(&mut cfg, &base, &won, &[]);
        assert!(!cfg.models.default_is_campaign_driven);
        assert_eq!(cfg.models.pre_campaign_default, None);
    }

    /// Every registry row's `reset` clears the campaign-driven runtime state a prior `store` set.
    /// It runs on the resolution-failure path so flags can't go stale.
    #[test]
    fn campaign_field_reset_clears_driven_state() {
        let mut cfg = crate::agent::config::Config::default();
        for field in CAMPAIGN_FIELDS {
            (field.store)(
                &mut cfg,
                CampaignFieldValue {
                    value: Some(toml::Value::String("campaign-model".into())),
                    driven: true,
                    recovery: Some(toml::Value::String("base-model".into())),
                },
            );
        }
        assert!(cfg.models.default_is_campaign_driven);
        assert!(cfg.models.pre_campaign_default.is_some());

        for field in CAMPAIGN_FIELDS {
            (field.reset)(&mut cfg);
        }
        assert!(!cfg.models.default_is_campaign_driven);
        assert_eq!(cfg.models.pre_campaign_default, None);
        // The field *value* is left as loaded; reset only clears the metadata.
        assert_eq!(cfg.models.default.as_deref(), Some("campaign-model"));
    }
}
