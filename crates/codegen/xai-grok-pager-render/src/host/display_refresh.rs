//! One-shot primary-display refresh probe (OnceLock-cached).
//! Fail-closed: it never panics into callers, does no TTY IO, and never mutates the display mode.

use std::sync::OnceLock;
use std::time::Instant;

use super::{DisplayServer, HostOs, is_wsl};

/// Sane bounds; a reading outside them fails closed.
const MIN_HZ: u32 = 30;
const MAX_HZ: u32 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::AsRefStr)]
#[strum(serialize_all = "snake_case")]
pub enum DisplayRefreshSource {
    None,
    MacosCoreGraphics,
    WindowsEnumDisplaySettings,
    /// A Linux session with no display server.
    Linux,
    LinuxWayland,
    LinuxX11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayRefreshProbeResult {
    pub hz: Option<u32>,
    pub source: DisplayRefreshSource,
    /// Empty when ok; else a stable skip/error token.
    pub skip_reason: &'static str,
    pub duration_ms: u64,
}

impl DisplayRefreshProbeResult {
    /// `ok` | `skipped` | `error`
    pub fn outcome(self) -> &'static str {
        if self.hz.is_some() {
            "ok"
        } else if self.skip_reason == "error" {
            "error"
        } else {
            "skipped"
        }
    }
}

static CACHE: OnceLock<DisplayRefreshProbeResult> = OnceLock::new();

/// Probes once per process; never panics.
pub fn probe_display_refresh() -> DisplayRefreshProbeResult {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(canned) = test_support::hooked_probe() {
        return canned;
    }
    *CACHE.get_or_init(probe_uncached)
}

/// The probe result once some caller has probed. It never probes and never waits on a probe that runs.
fn cached_probe() -> Option<DisplayRefreshProbeResult> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(canned) = test_support::hooked_probe() {
        return Some(canned);
    }
    CACHE.get().copied()
}

/// Whether the auto-cadence setting has an effect here: the host has a display probe and the probe read a rate.
/// Startup runs the probe off the UI thread. Until it ends, and when the kill switch skips it, this is false.
pub fn display_refresh_probe_supported() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(supported) = test_support::hooked_supported() {
        return supported;
    }
    probe_supports_auto_cadence(
        host_has_probe(
            HostOs::current(),
            xai_grok_shared::clipboard::is_remote_session(),
            is_wsl(),
            DisplayServer::current(),
        ),
        cached_probe(),
    )
}

/// Pure form of the support check: only a probe with the `ok` outcome gives the cadence a rate.
fn probe_supports_auto_cadence(
    host_has_probe: bool,
    probe: Option<DisplayRefreshProbeResult>,
) -> bool {
    host_has_probe && probe.is_some_and(|probe| probe.outcome() == "ok")
}

/// Pure form of the host check. A Linux host needs a display server, and the probe skips WSL.
fn host_has_probe(os: HostOs, is_ssh: bool, is_wsl: bool, display: DisplayServer) -> bool {
    if precheck_skip(is_ssh, is_wsl).is_some() {
        return false;
    }
    match os {
        HostOs::Macos | HostOs::Windows => true,
        HostOs::Linux => matches!(display, DisplayServer::Wayland | DisplayServer::X11),
        HostOs::Other => false,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::{DisplayRefreshProbeResult, DisplayRefreshSource};
    use std::cell::Cell;

    thread_local! {
        static HOOK: Cell<Option<DisplayRefreshProbeResult>> = const { Cell::new(None) };
        static SUPPORTED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Make `display_refresh_probe_supported` on this thread answer `supported`. `None` reads the host again.
    pub fn set_display_refresh_probe_supported_hook(supported: Option<bool>) {
        SUPPORTED.with(|s| s.set(supported));
    }

    /// The canned support answer. A canned probe result counts as a host with a probe, supported when it read a rate.
    pub(super) fn hooked_supported() -> Option<bool> {
        SUPPORTED.with(Cell::get).or_else(|| {
            hooked_probe().map(|probe| super::probe_supports_auto_cadence(true, Some(probe)))
        })
    }

    /// Make the probe on this thread report a display that runs at `hz`.
    pub fn set_display_refresh_probe_hook(hz: u32) {
        set_display_refresh_probe_result_hook(DisplayRefreshProbeResult {
            hz: Some(hz),
            source: DisplayRefreshSource::None,
            skip_reason: "",
            duration_ms: 0,
        });
    }

    /// Make the probe on this thread report `result`, such as a skip with no rate.
    pub fn set_display_refresh_probe_result_hook(result: DisplayRefreshProbeResult) {
        HOOK.with(|h| h.set(Some(result)));
    }

    /// Remove the canned probe result and the canned support answer. Both read the host again.
    pub fn clear_display_refresh_probe_hook() {
        HOOK.with(|h| h.set(None));
        SUPPORTED.with(|s| s.set(None));
    }

    pub(super) fn hooked_probe() -> Option<DisplayRefreshProbeResult> {
        HOOK.with(Cell::get)
    }
}

fn probe_uncached() -> DisplayRefreshProbeResult {
    let start = Instant::now();
    let (hz, source, skip_reason) = probe_inner();
    DisplayRefreshProbeResult {
        hz,
        source,
        skip_reason,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

fn probe_inner() -> (Option<u32>, DisplayRefreshSource, &'static str) {
    let is_ssh = xai_grok_shared::clipboard::is_remote_session();
    let wsl = is_wsl();
    let os = HostOs::current();
    let display = DisplayServer::current();

    // Avoid FFI when env already forces a skip.
    let platform_hz = if precheck_skip(is_ssh, wsl).is_some() {
        None
    } else {
        match os {
            HostOs::Macos => Some(probe_macos()),
            HostOs::Windows => Some(probe_windows()),
            HostOs::Linux => probe_linux(display),
            HostOs::Other => None,
        }
    };

    decide(is_ssh, wsl, os, display, platform_hz)
}

/// Pure matrix used by production and tests; inject only the platform result.
fn decide(
    is_ssh: bool,
    is_wsl: bool,
    os: HostOs,
    display: DisplayServer,
    platform_hz: Option<Result<u32, &'static str>>,
) -> (Option<u32>, DisplayRefreshSource, &'static str) {
    if let Some(reason) = precheck_skip(is_ssh, is_wsl) {
        return (None, DisplayRefreshSource::None, reason);
    }
    match os {
        HostOs::Macos => {
            let source = DisplayRefreshSource::MacosCoreGraphics;
            match platform_hz.unwrap_or(Err("error")) {
                Ok(hz) => accept_hz(hz, source),
                Err(reason) => (None, source, reason),
            }
        }
        HostOs::Windows => {
            let source = DisplayRefreshSource::WindowsEnumDisplaySettings;
            match platform_hz.unwrap_or(Err("error")) {
                Ok(hz) => accept_hz(hz, source),
                Err(reason) => (None, source, reason),
            }
        }
        HostOs::Linux => {
            let source = match display {
                DisplayServer::Wayland => DisplayRefreshSource::LinuxWayland,
                DisplayServer::X11 => DisplayRefreshSource::LinuxX11,
                _ => return (None, DisplayRefreshSource::Linux, "no_display"),
            };
            match platform_hz.unwrap_or(Err("error")) {
                Ok(hz) => accept_hz(hz, source),
                Err(reason) => (None, source, reason),
            }
        }
        HostOs::Other => (None, DisplayRefreshSource::None, "unsupported"),
    }
}

#[cfg(target_os = "linux")]
fn probe_linux(display: DisplayServer) -> Option<Result<u32, &'static str>> {
    super::display_refresh_linux::probe(display)
}

#[cfg(not(target_os = "linux"))]
fn probe_linux(_display: DisplayServer) -> Option<Result<u32, &'static str>> {
    None
}

/// The timing of one RandR mode.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy)]
pub(super) struct X11Mode {
    pub dot_clock: u32,
    pub htotal: u16,
    pub vtotal: u16,
    pub double_scan: bool,
    pub interlace: bool,
}

/// Refresh rate of a RandR mode: the dot clock over the pixels of one frame.
/// A double-scan mode draws each line twice, and an interlaced mode draws half the lines for each field.
/// A mode with no timing (a virtual server) is `indeterminate`.
#[cfg(any(target_os = "linux", test))]
pub(super) fn x11_mode_refresh_hz(mode: X11Mode) -> Result<u32, &'static str> {
    let mut lines = f64::from(mode.vtotal);
    if mode.double_scan {
        lines *= 2.0;
    }
    if mode.interlace {
        lines /= 2.0;
    }
    let frame = f64::from(mode.htotal) * lines;
    if mode.dot_clock == 0 || frame <= 0.0 {
        return Err("indeterminate");
    }
    Ok((f64::from(mode.dot_clock) / frame).round() as u32)
}

/// The answer for X11: the first active mode. The probe lists the mode of the primary output first.
#[cfg(any(target_os = "linux", test))]
pub(super) fn select_x11_refresh_hz(
    active_modes: &[Result<u32, &'static str>],
) -> Result<u32, &'static str> {
    active_modes
        .first()
        .copied()
        .unwrap_or(Err("x11_no_output"))
}

/// The answer for Wayland from `(global name, refresh in mHz)` of each output's current mode.
/// The output with the lowest global name is the one the compositor advertises first. A refresh of zero is unknown.
#[cfg(any(target_os = "linux", test))]
pub(super) fn select_wayland_refresh_hz(current_mhz: &[(u32, i32)]) -> Result<u32, &'static str> {
    let Some((_, mhz)) = current_mhz.iter().min_by_key(|(name, _)| *name) else {
        return Err("wayland_no_output");
    };
    if *mhz <= 0 {
        return Err("indeterminate");
    }
    Ok((mhz.unsigned_abs() + 500) / 1000)
}

fn precheck_skip(is_ssh: bool, is_wsl: bool) -> Option<&'static str> {
    if is_ssh {
        return Some("ssh");
    }
    if is_wsl {
        return Some("wsl");
    }
    None
}

fn accept_hz(
    hz: u32,
    source: DisplayRefreshSource,
) -> (Option<u32>, DisplayRefreshSource, &'static str) {
    if !(MIN_HZ..=MAX_HZ).contains(&hz) {
        return (None, source, "out_of_range");
    }
    (Some(hz), source, "")
}

#[cfg(target_os = "macos")]
fn probe_macos() -> Result<u32, &'static str> {
    // Fail-closed if FFI panics (abort builds still abort).
    match std::panic::catch_unwind(|| {
        // SAFETY: read-only CoreGraphics display query; no mode mutation.
        unsafe { macos_main_display_refresh_hz() }
    }) {
        Ok(inner) => inner,
        Err(_) => Err("error"),
    }
}

#[cfg(not(target_os = "macos"))]
fn probe_macos() -> Result<u32, &'static str> {
    Err("unsupported")
}

#[cfg(target_os = "macos")]
unsafe fn macos_main_display_refresh_hz() -> Result<u32, &'static str> {
    type CgDisplayModeRef = *mut core::ffi::c_void;
    type CgDirectDisplayId = u32;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> CgDirectDisplayId;
        fn CGDisplayCopyDisplayMode(display: CgDirectDisplayId) -> CgDisplayModeRef;
        fn CGDisplayModeGetRefreshRate(mode: CgDisplayModeRef) -> f64;
        fn CGDisplayModeRelease(mode: CgDisplayModeRef);
    }

    // SAFETY: stable public CG APIs; null mode handled; Release pairs with Copy.
    let display = unsafe { CGMainDisplayID() };
    let mode = unsafe { CGDisplayCopyDisplayMode(display) };
    if mode.is_null() {
        return Err("error");
    }
    let rate = unsafe { CGDisplayModeGetRefreshRate(mode) };
    unsafe { CGDisplayModeRelease(mode) };
    // 0.0 is documented indeterminate for some LCD/VRR panels, so it maps to a skip, not an error
    // Future primary-display fallback must be thread-safe; no AppKit/NSScreen here.
    if !rate.is_finite() || rate < 0.0 {
        return Err("error");
    }
    if rate == 0.0 {
        return Err("indeterminate");
    }
    Ok(rate.round() as u32)
}

#[cfg(target_os = "windows")]
fn probe_windows() -> Result<u32, &'static str> {
    match std::panic::catch_unwind(|| {
        // SAFETY: read-only EnumDisplayDevices/Settings for primary only.
        unsafe { windows_primary_display_refresh_hz() }
    }) {
        Ok(inner) => inner,
        Err(_) => Err("error"),
    }
}

#[cfg(not(target_os = "windows"))]
fn probe_windows() -> Result<u32, &'static str> {
    Err("unsupported")
}

/// Primary monitor Hz (matches macOS `CGMainDisplayID`).
/// A null device name to `EnumDisplaySettingsW` selects the *current* adapter, which can differ from the primary on multi-monitor machines.
#[cfg(target_os = "windows")]
unsafe fn windows_primary_display_refresh_hz() -> Result<u32, &'static str> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
        EnumDisplayDevicesW, EnumDisplaySettingsW,
    };

    // Bound device enumeration so a broken driver cannot spin forever.
    for i in 0u32..32 {
        // SAFETY: zeroed DISPLAY_DEVICEW with cb set is the documented pattern.
        let mut device: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: null parent = desktop adapters; i indexes adapters.
        let ok = unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut device, 0) };
        if ok == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE == 0 {
            continue;
        }

        // SAFETY: zeroed DEVMODEW with dmSize set; DeviceName is the primary.
        let mut devmode: DEVMODEW = unsafe { std::mem::zeroed() };
        devmode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        let ok = unsafe {
            EnumDisplaySettingsW(
                device.DeviceName.as_ptr(),
                ENUM_CURRENT_SETTINGS,
                &mut devmode,
            )
        };
        if ok == 0 {
            return Err("error");
        }
        let hz = devmode.dmDisplayFrequency;
        // 0/1 often mean "default hardware rate", so fail closed
        if hz < 2 {
            return Err("error");
        }
        return Ok(hz);
    }
    Err("error")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the real OS probe end to end; it must not panic (the FFI is wrapped and fails closed).
    /// The outcome may be ok/skipped/error depending on host; we only require process survival and a valid outcome token.
    #[test]
    fn probe_display_refresh_never_panics() {
        let r = probe_display_refresh();
        assert!(
            matches!(r.outcome(), "ok" | "skipped" | "error"),
            "unexpected outcome {:?}",
            r.outcome()
        );
        if let Some(hz) = r.hz {
            assert!((MIN_HZ..=MAX_HZ).contains(&hz), "hz out of bounds: {hz}");
            assert_eq!(r.outcome(), "ok");
            assert!(r.skip_reason.is_empty());
        } else {
            assert!(!r.skip_reason.is_empty() || r.outcome() == "error");
        }
        // Second call hits the OnceLock cache and still must not panic
        let r2 = probe_display_refresh();
        assert_eq!(r.hz, r2.hz);
        assert_eq!(r.outcome(), r2.outcome());
    }

    #[test]
    fn only_a_local_host_with_a_display_has_a_probe() {
        let any = DisplayServer::Unknown;
        assert!(host_has_probe(HostOs::Macos, false, false, any));
        assert!(host_has_probe(HostOs::Windows, false, false, any));
        assert!(!host_has_probe(HostOs::Macos, true, false, any));
        assert!(!host_has_probe(HostOs::Windows, true, false, any));
        assert!(!host_has_probe(HostOs::Other, false, false, any));
        for display in [DisplayServer::Wayland, DisplayServer::X11] {
            assert!(host_has_probe(HostOs::Linux, false, false, display));
            assert!(!host_has_probe(HostOs::Linux, true, false, display), "ssh");
            assert!(!host_has_probe(HostOs::Linux, false, true, display), "wsl");
        }
        assert!(!host_has_probe(HostOs::Linux, false, false, any));
    }

    #[test]
    fn x11_mode_rate_is_the_dot_clock_over_the_frame() {
        let mode = |dot_clock, htotal, vtotal| X11Mode {
            dot_clock,
            htotal,
            vtotal,
            double_scan: false,
            interlace: false,
        };
        assert_eq!(x11_mode_refresh_hz(mode(148_500_000, 2200, 1125)), Ok(60));
        assert_eq!(x11_mode_refresh_hz(mode(148_352_000, 2200, 1125)), Ok(60));
        assert_eq!(x11_mode_refresh_hz(mode(325_080_000, 2080, 1111)), Ok(141));
        assert_eq!(
            x11_mode_refresh_hz(X11Mode {
                interlace: true,
                ..mode(74_250_000, 2200, 1125)
            }),
            Ok(60)
        );
        assert_eq!(
            x11_mode_refresh_hz(X11Mode {
                double_scan: true,
                ..mode(25_175_000, 800, 262)
            }),
            Ok(60)
        );
        assert_eq!(x11_mode_refresh_hz(mode(0, 0, 0)), Err("indeterminate"));
        assert_eq!(
            x11_mode_refresh_hz(mode(0, 2200, 1125)),
            Err("indeterminate")
        );
        assert_eq!(
            x11_mode_refresh_hz(mode(148_500_000, 0, 1125)),
            Err("indeterminate")
        );
    }

    #[test]
    fn x11_takes_the_first_active_mode() {
        assert_eq!(select_x11_refresh_hz(&[]), Err("x11_no_output"));
        assert_eq!(select_x11_refresh_hz(&[Ok(144), Ok(60)]), Ok(144));
        assert_eq!(
            select_x11_refresh_hz(&[Err("indeterminate"), Ok(60)]),
            Err("indeterminate")
        );
    }

    #[test]
    fn wayland_takes_the_first_advertised_output() {
        assert_eq!(select_wayland_refresh_hz(&[]), Err("wayland_no_output"));
        assert_eq!(select_wayland_refresh_hz(&[(7, 59_940)]), Ok(60));
        assert_eq!(select_wayland_refresh_hz(&[(7, 143_981)]), Ok(144));
        assert_eq!(
            select_wayland_refresh_hz(&[(9, 60_000), (4, 120_000)]),
            Ok(120)
        );
        assert_eq!(
            select_wayland_refresh_hz(&[(4, 0), (9, 60_000)]),
            Err("indeterminate")
        );
        assert_eq!(select_wayland_refresh_hz(&[(4, -1)]), Err("indeterminate"));
    }

    #[test]
    fn linux_reports_the_probed_rate_per_display_server() {
        for (display, source) in [
            (DisplayServer::Wayland, DisplayRefreshSource::LinuxWayland),
            (DisplayServer::X11, DisplayRefreshSource::LinuxX11),
        ] {
            assert_eq!(
                decide(false, false, HostOs::Linux, display, Some(Ok(144))),
                (Some(144), source, "")
            );
            assert_eq!(
                decide(false, false, HostOs::Linux, display, Some(Err("timeout"))),
                (None, source, "timeout")
            );
            assert_eq!(
                decide(false, false, HostOs::Linux, display, Some(Ok(1000))),
                (None, source, "out_of_range")
            );
            assert_eq!(
                decide(false, false, HostOs::Linux, display, None),
                (None, source, "error")
            );
        }
    }

    /// The hook sets the support answer. A canned probe result also reads as supported.
    #[test]
    fn the_support_hook_sets_both_states() {
        use super::test_support::{
            clear_display_refresh_probe_hook, set_display_refresh_probe_hook,
            set_display_refresh_probe_supported_hook,
        };
        set_display_refresh_probe_supported_hook(Some(false));
        assert!(!display_refresh_probe_supported());
        set_display_refresh_probe_supported_hook(Some(true));
        assert!(display_refresh_probe_supported());
        set_display_refresh_probe_supported_hook(None);
        set_display_refresh_probe_hook(120);
        assert!(display_refresh_probe_supported());
        super::test_support::set_display_refresh_probe_result_hook(DisplayRefreshProbeResult {
            hz: None,
            source: DisplayRefreshSource::LinuxX11,
            skip_reason: "indeterminate",
            duration_ms: 0,
        });
        assert!(
            !display_refresh_probe_supported(),
            "a canned probe with no rate"
        );
        clear_display_refresh_probe_hook();
        assert_eq!(
            display_refresh_probe_supported(),
            probe_supports_auto_cadence(
                host_has_probe(
                    HostOs::current(),
                    xai_grok_shared::clipboard::is_remote_session(),
                    is_wsl(),
                    DisplayServer::current(),
                ),
                CACHE.get().copied(),
            )
        );
    }

    /// Only a probe that read a rate lists the auto-cadence row, on every OS. A probe that has not ended reads as none.
    #[test]
    fn the_auto_cadence_needs_a_probe_that_read_a_rate() {
        let platforms = [
            (HostOs::Macos, DisplayServer::Unknown),
            (HostOs::Windows, DisplayServer::Unknown),
            (HostOs::Linux, DisplayServer::X11),
            (HostOs::Linux, DisplayServer::Wayland),
        ];
        let failures = [
            "indeterminate",
            "error",
            "timeout",
            "x11_connect_failed",
            "x11_randr_unavailable",
            "x11_no_output",
            "wayland_connect_failed",
            "wayland_no_output",
        ];
        let result = |(hz, source, skip_reason)| DisplayRefreshProbeResult {
            hz,
            source,
            skip_reason,
            duration_ms: 0,
        };
        for (os, display) in platforms {
            let ok = result(decide(false, false, os, display, Some(Ok(144))));
            assert_eq!(ok.outcome(), "ok");
            assert!(probe_supports_auto_cadence(true, Some(ok)), "{os:?} ok");
            assert!(
                !probe_supports_auto_cadence(false, Some(ok)),
                "{os:?} no host probe"
            );
            for reason in failures {
                let failed = result(decide(false, false, os, display, Some(Err(reason))));
                assert_ne!(failed.outcome(), "ok");
                assert!(
                    !probe_supports_auto_cadence(true, Some(failed)),
                    "{os:?} {reason}"
                );
            }
            for platform_hz in [None, Some(Ok(1000)), Some(Ok(15))] {
                let skipped = result(decide(false, false, os, display, platform_hz));
                assert!(
                    !probe_supports_auto_cadence(true, Some(skipped)),
                    "{os:?} {platform_hz:?}"
                );
            }
            for (ssh, wsl) in [(true, false), (false, true)] {
                let skipped = result(decide(ssh, wsl, os, display, Some(Ok(60))));
                assert!(!probe_supports_auto_cadence(true, Some(skipped)));
            }
        }
        let no_display = result(decide(
            false,
            false,
            HostOs::Linux,
            DisplayServer::Unknown,
            None,
        ));
        assert!(!probe_supports_auto_cadence(true, Some(no_display)));
        let other = result(decide(
            false,
            false,
            HostOs::Other,
            DisplayServer::Unknown,
            None,
        ));
        assert!(!probe_supports_auto_cadence(true, Some(other)));
        assert!(
            !probe_supports_auto_cadence(true, None),
            "no probe has ended yet"
        );
    }

    #[test]
    fn ssh_skips_before_platform() {
        let (hz, source, reason) = decide(
            true,
            false,
            HostOs::Macos,
            DisplayServer::Unknown,
            Some(Ok(120)),
        );
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::None);
        assert_eq!(reason, "ssh");
    }

    #[test]
    fn wsl_skips() {
        let (hz, source, reason) =
            decide(false, true, HostOs::Linux, DisplayServer::X11, Some(Ok(60)));
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::None);
        assert_eq!(reason, "wsl");
    }

    #[test]
    fn linux_no_display() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Linux,
            DisplayServer::Unknown,
            Some(Ok(60)),
        );
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::Linux);
        assert_eq!(reason, "no_display");
    }

    #[test]
    fn host_os_other_unsupported() {
        let (hz, source, reason) =
            decide(false, false, HostOs::Other, DisplayServer::Unknown, None);
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::None);
        assert_eq!(reason, "unsupported");
    }

    #[test]
    fn out_of_range_low() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Macos,
            DisplayServer::Unknown,
            Some(Ok(15)),
        );
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::MacosCoreGraphics);
        assert_eq!(reason, "out_of_range");
    }

    #[test]
    fn out_of_range_high() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Windows,
            DisplayServer::Unknown,
            Some(Ok(1000)),
        );
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::WindowsEnumDisplaySettings);
        assert_eq!(reason, "out_of_range");
    }

    #[test]
    fn ok_120_macos() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Macos,
            DisplayServer::Unknown,
            Some(Ok(120)),
        );
        assert_eq!(hz, Some(120));
        assert_eq!(source, DisplayRefreshSource::MacosCoreGraphics);
        assert_eq!(reason, "");
    }

    #[test]
    fn ok_144_windows() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Windows,
            DisplayServer::Unknown,
            Some(Ok(144)),
        );
        assert_eq!(hz, Some(144));
        assert_eq!(source, DisplayRefreshSource::WindowsEnumDisplaySettings);
        assert_eq!(reason, "");
    }

    #[test]
    fn backend_error() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Macos,
            DisplayServer::Unknown,
            Some(Err("error")),
        );
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::MacosCoreGraphics);
        assert_eq!(reason, "error");
    }

    #[test]
    fn indeterminate_is_skipped_not_error() {
        let (hz, source, reason) = decide(
            false,
            false,
            HostOs::Macos,
            DisplayServer::Unknown,
            Some(Err("indeterminate")),
        );
        assert_eq!(
            (hz, source, reason),
            (
                None,
                DisplayRefreshSource::MacosCoreGraphics,
                "indeterminate"
            )
        );
        assert_eq!(
            DisplayRefreshProbeResult {
                hz: None,
                source,
                skip_reason: reason,
                duration_ms: 0,
            }
            .outcome(),
            "skipped"
        );
    }

    #[test]
    fn missing_platform_hz_is_error() {
        let (hz, source, reason) =
            decide(false, false, HostOs::Macos, DisplayServer::Unknown, None);
        assert_eq!(hz, None);
        assert_eq!(source, DisplayRefreshSource::MacosCoreGraphics);
        assert_eq!(reason, "error");
    }

    #[test]
    fn boundary_hz_accepted() {
        for hz_in in [30u32, 500] {
            let (hz, _, reason) = decide(
                false,
                false,
                HostOs::Macos,
                DisplayServer::Unknown,
                Some(Ok(hz_in)),
            );
            assert_eq!(hz, Some(hz_in));
            assert_eq!(reason, "");
        }
    }

    #[test]
    fn source_strum_snake_case_stable() {
        assert_eq!(DisplayRefreshSource::None.as_ref(), "none");
        assert_eq!(
            DisplayRefreshSource::MacosCoreGraphics.as_ref(),
            "macos_core_graphics"
        );
        assert_eq!(
            DisplayRefreshSource::WindowsEnumDisplaySettings.as_ref(),
            "windows_enum_display_settings"
        );
        assert_eq!(DisplayRefreshSource::Linux.as_ref(), "linux");
        assert_eq!(DisplayRefreshSource::Linux.to_string(), "linux");
        assert_eq!(DisplayRefreshSource::LinuxWayland.as_ref(), "linux_wayland");
        assert_eq!(DisplayRefreshSource::LinuxX11.as_ref(), "linux_x11");
    }

    #[test]
    fn outcome_tokens() {
        let ok = DisplayRefreshProbeResult {
            hz: Some(120),
            source: DisplayRefreshSource::MacosCoreGraphics,
            skip_reason: "",
            duration_ms: 1,
        };
        assert_eq!(ok.outcome(), "ok");

        let skipped = DisplayRefreshProbeResult {
            hz: None,
            source: DisplayRefreshSource::None,
            skip_reason: "ssh",
            duration_ms: 0,
        };
        assert_eq!(skipped.outcome(), "skipped");

        let err = DisplayRefreshProbeResult {
            hz: None,
            source: DisplayRefreshSource::MacosCoreGraphics,
            skip_reason: "error",
            duration_ms: 2,
        };
        assert_eq!(err.outcome(), "error");
    }
}
