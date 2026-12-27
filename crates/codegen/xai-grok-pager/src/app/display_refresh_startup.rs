//! Display-refresh probe and motion cadence at TUI startup.
//!
//! Owns env cadence knobs, fail-closed probe planning (sync only when auto can change a clock), and paint-clock resolution.
//! Also owns the terminal and display-refresh telemetry `spawn_blocking`. Keeps the event loop free of this policy code.

use std::time::Duration;

use toml::Value as TomlValue;
use xai_grok_shell::util::config::{
    DISPLAY_REFRESH_DEFAULT_CADENCE_MS, MotionCadence, RemoteSettings, resolve_display_refresh,
    resolve_motion_cadence,
};

/// Inclusive bounds for motion cadence env knobs (`GROK_MIN_DRAW_MS`, `GROK_SCROLL_CADENCE_MS`).
const CADENCE_ENV_MIN_MS: u64 = 1;
const CADENCE_ENV_MAX_MS: u64 = 100;

/// Paint clocks. Resolved at startup, and again when the auto-cadence Settings row changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionClocks {
    pub min_draw_interval: Duration,
    pub scroll_cadence: Duration,
}

impl Default for MotionClocks {
    fn default() -> Self {
        let cadence = Duration::from_millis(DISPLAY_REFRESH_DEFAULT_CADENCE_MS);
        Self {
            min_draw_interval: cadence,
            scroll_cadence: cadence,
        }
    }
}

/// Pure parse for cadence ms: trimmed empty or invalid input falls back to `default_ms`; the result clamps to 1..=100.
fn parse_cadence_ms(raw: Option<&str>, default_ms: u64) -> u64 {
    raw.and_then(|v| {
        let t = v.trim();
        if t.is_empty() {
            None
        } else {
            t.parse::<u64>().ok()
        }
    })
    .unwrap_or(default_ms)
    .clamp(CADENCE_ENV_MIN_MS, CADENCE_ENV_MAX_MS)
}

const ENV_MIN_DRAW_MS: &str = "GROK_MIN_DRAW_MS";
const ENV_SCROLL_CADENCE_MS: &str = "GROK_SCROLL_CADENCE_MS";

/// The env cadence knobs. A clock is `Some` when its var is present.
/// An empty or invalid value still pins its clock, at the parse default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CadenceEnv {
    min_draw_ms: Option<u64>,
    scroll_ms: Option<u64>,
}

impl CadenceEnv {
    fn from_raw(min_draw: Option<&str>, scroll: Option<&str>, default_ms: u64) -> Self {
        let pin = |raw: Option<&str>| raw.map(|raw| parse_cadence_ms(Some(raw), default_ms));
        Self {
            min_draw_ms: pin(min_draw),
            scroll_ms: pin(scroll),
        }
    }

    /// A var that is not valid Unicode reads as absent.
    fn read(default_ms: u64) -> Self {
        #[cfg(test)]
        if let Some((min_draw, scroll)) = test_support::hooked_env() {
            return Self::from_raw(min_draw.as_deref(), scroll.as_deref(), default_ms);
        }
        let min_draw = std::env::var(ENV_MIN_DRAW_MS).ok();
        let scroll = std::env::var(ENV_SCROLL_CADENCE_MS).ok();
        Self::from_raw(min_draw.as_deref(), scroll.as_deref(), default_ms)
    }

    /// Auto-cadence sets a clock only when env leaves that clock free.
    fn leaves_a_clock_to_auto(self) -> bool {
        self.min_draw_ms.is_none() || self.scroll_ms.is_none()
    }
}

/// Whether the auto-cadence setting can change a paint clock. False when env pins both clocks.
pub(crate) fn auto_cadence_has_a_clock() -> bool {
    CadenceEnv::read(DISPLAY_REFRESH_DEFAULT_CADENCE_MS).leaves_a_clock_to_auto()
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::RefCell;

    type RawEnv = (Option<String>, Option<String>);

    thread_local! {
        static ENV: RefCell<Option<RawEnv>> = const { RefCell::new(None) };
    }

    /// Make this thread read `GROK_MIN_DRAW_MS` and `GROK_SCROLL_CADENCE_MS` as these raw values. `None` reads the process env.
    pub(crate) fn set_cadence_env_hook(env: Option<(Option<&str>, Option<&str>)>) {
        let env = env.map(|(m, s)| (m.map(str::to_owned), s.map(str::to_owned)));
        ENV.with(|e| *e.borrow_mut() = env);
    }

    pub(super) fn hooked_env() -> Option<RawEnv> {
        ENV.with(|e| e.borrow().clone())
    }
}

/// How to obtain the display-refresh probe for telemetry (and optionally cadence).
enum ProbePlan {
    /// Kill switch: no FFI; emit skipped/disabled.
    Disabled,
    /// Auto-cadence needs Hz before paint clocks pin; probe on the main path.
    Sync(crate::host::DisplayRefreshProbeResult),
    /// Telemetry-only: probe in the background task (default path).
    Async,
}

struct StartupTel {
    plan: ProbePlan,
    auto_cadence_enabled: bool,
    cadence: MotionCadence,
}

/// Resolve policy, set the motion clocks, and spawn terminal and display-refresh telemetry off the first-paint path.
pub fn start(
    requirements: Option<&TomlValue>,
    user: Option<&TomlValue>,
    managed: Option<&TomlValue>,
    remote: Option<&RemoteSettings>,
) -> MotionClocks {
    let (clocks, tel) = resolve(requirements, user, managed, remote);
    spawn_terminal_and_display_refresh_telemetry(tel);
    clocks
}

/// The clocks for a running pager after the auto-cadence row changed.
/// `user_auto_cadence` replaces the user key, because the write of the new value is still pending.
pub fn resolve_live(user_auto_cadence: bool, remote: Option<&RemoteSettings>) -> MotionClocks {
    let requirements = xai_grok_shell::config::load_merged_requirements();
    let managed = xai_grok_shell::config::load_managed_config().ok();
    let mut user = xai_grok_shell::config::load_from_disk()
        .unwrap_or_else(|_| TomlValue::Table(Default::default()));
    set_user_auto_cadence(&mut user, user_auto_cadence);
    resolve(requirements.as_ref(), Some(&user), managed.as_ref(), remote).0
}

/// The clocks for a running pager after any display-refresh row changed.
/// `settings` is the running app's `UiConfig.display_refresh` with the committed value applied.
pub fn resolve_live_settings(
    settings: &xai_grok_shell::util::config::DisplayRefreshSettings,
    remote: Option<&RemoteSettings>,
) -> MotionClocks {
    let requirements = xai_grok_shell::config::load_merged_requirements();
    let managed = xai_grok_shell::config::load_managed_config().ok();
    let mut user = xai_grok_shell::config::load_from_disk()
        .unwrap_or_else(|_| TomlValue::Table(Default::default()));
    if let TomlValue::Table(root) = &mut user {
        if settings.is_default() {
            if let Some(TomlValue::Table(ui)) = root.get_mut("ui") {
                ui.remove("display_refresh");
            }
        } else {
            let ui = root
                .entry("ui".to_owned())
                .or_insert_with(|| TomlValue::Table(Default::default()));
            if let TomlValue::Table(ui) = ui
                && let Ok(value) = toml::Value::try_from(settings)
            {
                ui.insert("display_refresh".to_owned(), value);
            }
        }
    }
    resolve(requirements.as_ref(), Some(&user), managed.as_ref(), remote).0
}

/// Write `[ui.display_refresh].auto_cadence_enabled` into a user config value.
fn set_user_auto_cadence(user: &mut TomlValue, enabled: bool) {
    let mut table = user;
    for key in ["ui", "display_refresh"] {
        let TomlValue::Table(map) = table else {
            return;
        };
        table = map
            .entry(key)
            .or_insert_with(|| TomlValue::Table(Default::default()));
    }
    if let TomlValue::Table(map) = table {
        map.insert(
            "auto_cadence_enabled".to_owned(),
            TomlValue::Boolean(enabled),
        );
    }
}

fn resolve(
    requirements: Option<&TomlValue>,
    user: Option<&TomlValue>,
    managed: Option<&TomlValue>,
    remote: Option<&RemoteSettings>,
) -> (MotionClocks, StartupTel) {
    let policy = resolve_display_refresh(requirements, user, managed, remote);
    let default_cadence_ms = DISPLAY_REFRESH_DEFAULT_CADENCE_MS;
    let env = CadenceEnv::read(default_cadence_ms);
    let need_probe_for_cadence =
        policy.probe_enabled && policy.auto_cadence_enabled && env.leaves_a_clock_to_auto();
    let plan = if !policy.probe_enabled {
        ProbePlan::Disabled
    } else if need_probe_for_cadence {
        ProbePlan::Sync(crate::host::probe_display_refresh())
    } else {
        ProbePlan::Async
    };
    let probe_hz = match &plan {
        ProbePlan::Sync(p) => p.hz,
        ProbePlan::Disabled | ProbePlan::Async => None,
    };
    let cadence = resolve_motion_cadence(&policy, probe_hz, env.min_draw_ms, env.scroll_ms);
    let clocks = MotionClocks {
        min_draw_interval: Duration::from_millis(cadence.min_draw_ms),
        scroll_cadence: Duration::from_millis(cadence.scroll_ms),
    };

    let tel = StartupTel {
        plan,
        auto_cadence_enabled: policy.auto_cadence_enabled,
        cadence,
    };
    (clocks, tel)
}

fn spawn_terminal_and_display_refresh_telemetry(tel: StartupTel) {
    xai_spawn::spawn_blocking(move || {
        let t = crate::terminal::terminal_context().telemetry_snapshot();
        let _span = tracing::info_span!(
            "terminal.detect",
            terminal.brand = %t.brand,
            terminal.multiplexer = %t.multiplexer,
            terminal.is_ssh = t.is_ssh,
            terminal.is_byobu = t.is_byobu,
            terminal.tmux_version = %t.tmux_version,
            terminal.term_var = %t.term_var,
            terminal.xtversion = %t.xtversion,
            terminal.term_version = %t.term_version,
            terminal.term_version_source = %t.term_version_source,
            terminal.kitty_event_types_withheld = t.kitty_event_types_withheld,
        )
        .entered();
        tracing::info!("terminal environment detected");
        xai_grok_telemetry::session_ctx::log_event(t.clone());

        let (outcome, hz, source, skip_reason, duration_ms) = match tel.plan {
            ProbePlan::Disabled => ("skipped", None, "none".into(), "disabled".into(), 0_u64),
            ProbePlan::Sync(p) => (
                p.outcome(),
                p.hz,
                p.source.to_string(),
                p.skip_reason.to_string(),
                p.duration_ms,
            ),
            ProbePlan::Async => {
                let p = crate::host::probe_display_refresh();
                (
                    p.outcome(),
                    p.hz,
                    p.source.to_string(),
                    p.skip_reason.to_string(),
                    p.duration_ms,
                )
            }
        };
        let c = tel.cadence;
        // OTLP path: numerics as i64 (u32/u64 fall back to strings and get dropped).
        let duration_ms_i = duration_ms as i64;
        let min_draw_i = c.min_draw_ms as i64;
        let scroll_i = c.scroll_ms as i64;
        let hz_i = hz.map(i64::from);
        tracing::info!(
            outcome,
            hz = hz_i,
            source = %source,
            skip_reason = %skip_reason,
            duration_ms = duration_ms_i,
            auto_cadence_enabled = tel.auto_cadence_enabled,
            auto_cadence_applied = c.auto_applied,
            effective_min_draw_ms = min_draw_i,
            effective_scroll_cadence_ms = scroll_i,
            auto_cadence_reason = c.reason,
            "display refresh probed"
        );
        xai_grok_telemetry::session_ctx::log_event(
            xai_grok_telemetry::events::DisplayRefreshProbe {
                terminal: t,
                outcome: outcome.to_string(),
                hz: hz_i,
                source,
                skip_reason,
                duration_ms: duration_ms_i,
                auto_cadence_enabled: tel.auto_cadence_enabled,
                auto_cadence_applied: c.auto_applied,
                effective_min_draw_ms: min_draw_i,
                effective_scroll_cadence_ms: scroll_i,
                auto_cadence_reason: c.reason.to_string(),
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cadence_ms_matrix() {
        assert_eq!(parse_cadence_ms(None, 16), 16, "unset → default");
        assert_eq!(parse_cadence_ms(Some(""), 16), 16, "empty → default");
        assert_eq!(parse_cadence_ms(Some("  "), 16), 16, "whitespace → default");
        assert_eq!(parse_cadence_ms(Some("nope"), 16), 16, "invalid → default");
        assert_eq!(parse_cadence_ms(Some("0"), 16), 1, "below min → clamp 1");
        assert_eq!(
            parse_cadence_ms(Some("101"), 16),
            100,
            "above max → clamp 100"
        );
        assert_eq!(parse_cadence_ms(Some("8"), 16), 8, "in range");
        assert_eq!(parse_cadence_ms(Some(" 8 "), 16), 8, "trim + in range");
        assert_eq!(parse_cadence_ms(Some("1"), 16), 1, "min inclusive");
        assert_eq!(parse_cadence_ms(Some("100"), 16), 100, "max inclusive");
    }

    /// The row has an effect exactly when turning auto on moves a clock, for a display that the probe reads at a set value Hz.
    #[test]
    fn auto_cadence_has_a_clock_only_when_env_leaves_one_free() {
        let cases: [(Option<&str>, Option<&str>, bool); 8] = [
            (None, None, true),
            (Some("10"), None, true),
            (None, Some("12"), true),
            (Some("nope"), None, true),
            (Some("10"), Some("12"), false),
            (Some("16"), Some("16"), false),
            (Some("nope"), Some(""), false),
            (Some(" "), Some("8"), false),
        ];
        let on = xai_grok_shell::util::config::DisplayRefreshPolicy::default();
        let off = xai_grok_shell::util::config::DisplayRefreshPolicy {
            auto_cadence_enabled: false,
            ..on
        };
        for (min_draw, scroll, has_a_clock) in cases {
            let env = CadenceEnv::from_raw(min_draw, scroll, DISPLAY_REFRESH_DEFAULT_CADENCE_MS);
            assert_eq!(
                env.leaves_a_clock_to_auto(),
                has_a_clock,
                "{min_draw:?} {scroll:?}"
            );
            let clocks = |policy| {
                let c = resolve_motion_cadence(&policy, Some(120), env.min_draw_ms, env.scroll_ms);
                (c.min_draw_ms, c.scroll_ms)
            };
            assert_eq!(
                clocks(on) != clocks(off),
                has_a_clock,
                "{min_draw:?} {scroll:?}"
            );
        }
    }

    /// The hook stands in for the process env.
    #[test]
    fn auto_cadence_has_a_clock_reads_the_env_hook() {
        test_support::set_cadence_env_hook(Some((Some("10"), Some("12"))));
        assert!(!auto_cadence_has_a_clock());
        test_support::set_cadence_env_hook(Some((Some("10"), None)));
        assert!(auto_cadence_has_a_clock());
        test_support::set_cadence_env_hook(Some((None, None)));
        assert!(auto_cadence_has_a_clock());
        test_support::set_cadence_env_hook(None);
    }
}
