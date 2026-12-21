//! Linux display refresh probe: `wl_output` on Wayland, RandR on X11.

use std::time::Duration;

use super::DisplayServer;
use super::display_refresh::{
    X11Mode, select_wayland_refresh_hz, select_x11_refresh_hz, x11_mode_refresh_hz,
};

/// A probe that does not answer in this time reads as `timeout`.
const PROBE_WAIT: Duration = Duration::from_millis(500);

/// `None` for a session with no display server.
pub(super) fn probe(display: DisplayServer) -> Option<Result<u32, &'static str>> {
    match display {
        DisplayServer::Wayland => Some(with_deadline(probe_wayland)),
        DisplayServer::X11 => Some(with_deadline(probe_x11)),
        _ => None,
    }
}

/// The connect and the round trips have no timeout of their own, so they run on a worker thread.
/// A worker that misses the deadline stays parked and the caller gets `timeout`.
fn with_deadline(f: fn() -> Result<u32, &'static str>) -> Result<u32, &'static str> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("display-refresh-probe".to_owned())
        .spawn(move || {
            let result = std::panic::catch_unwind(f).unwrap_or(Err("error"));
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        return Err("error");
    }
    match rx.recv_timeout(PROBE_WAIT) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err("timeout"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("error"),
    }
}

/// The current mode of the primary output. With no primary output, the first CRTC that has a mode.
fn probe_x11() -> Result<u32, &'static str> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::randr::{ConnectionExt as _, ModeFlag};

    let (conn, screen_num) = x11rb::connect(None).map_err(|_| "x11_connect_failed")?;
    let root = conn.setup().roots.get(screen_num).ok_or("error")?.root;
    let resources = conn
        .randr_get_screen_resources_current(root)
        .map_err(|_| "x11_connect_failed")?
        .reply()
        .map_err(|_| "x11_randr_unavailable")?;
    let config_time = resources.config_timestamp;

    let primary_crtc = conn
        .randr_get_output_primary(root)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.output)
        .filter(|output| *output != 0)
        .and_then(|output| conn.randr_get_output_info(output, config_time).ok())
        .and_then(|cookie| cookie.reply().ok())
        .map(|info| info.crtc)
        .filter(|crtc| *crtc != 0);

    let mut active_modes = Vec::new();
    for crtc in primary_crtc
        .into_iter()
        .chain(resources.crtcs.iter().copied())
    {
        let Some(info) = conn
            .randr_get_crtc_info(crtc, config_time)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            continue;
        };
        if info.mode == 0 {
            continue;
        }
        let Some(mode) = resources.modes.iter().find(|mode| mode.id == info.mode) else {
            continue;
        };
        active_modes.push(x11_mode_refresh_hz(X11Mode {
            dot_clock: mode.dot_clock,
            htotal: mode.htotal,
            vtotal: mode.vtotal,
            double_scan: mode.mode_flags.contains(ModeFlag::DOUBLE_SCAN),
            interlace: mode.mode_flags.contains(ModeFlag::INTERLACE),
        }));
        // The first entry is the answer. The primary CRTC comes first.
        break;
    }
    select_x11_refresh_hz(&active_modes)
}

/// The current mode of each `wl_output`, keyed by the global name of the output.
#[derive(Default)]
struct WaylandOutputs {
    current_mhz: Vec<(u32, i32)>,
}

impl
    wayland_client::Dispatch<
        wayland_client::protocol::wl_registry::WlRegistry,
        wayland_client::globals::GlobalListContents,
    > for WaylandOutputs
{
    fn event(
        _state: &mut Self,
        _proxy: &wayland_client::protocol::wl_registry::WlRegistry,
        _event: wayland_client::protocol::wl_registry::Event,
        _data: &wayland_client::globals::GlobalListContents,
        _conn: &wayland_client::Connection,
        _qh: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

impl wayland_client::Dispatch<wayland_client::protocol::wl_output::WlOutput, u32>
    for WaylandOutputs
{
    fn event(
        state: &mut Self,
        _proxy: &wayland_client::protocol::wl_output::WlOutput,
        event: wayland_client::protocol::wl_output::Event,
        name: &u32,
        _conn: &wayland_client::Connection,
        _qh: &wayland_client::QueueHandle<Self>,
    ) {
        use wayland_client::WEnum;
        use wayland_client::protocol::wl_output::{Event, Mode};
        let Event::Mode { flags, refresh, .. } = event else {
            return;
        };
        if !matches!(flags, WEnum::Value(flags) if flags.contains(Mode::Current)) {
            return;
        }
        match state.current_mhz.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = refresh,
            None => state.current_mhz.push((*name, refresh)),
        }
    }
}

/// The current mode of the output the compositor advertises first. Wayland names no primary output.
fn probe_wayland() -> Result<u32, &'static str> {
    use wayland_client::protocol::wl_output::WlOutput;

    let conn =
        wayland_client::Connection::connect_to_env().map_err(|_| "wayland_connect_failed")?;
    let (globals, mut queue) =
        wayland_client::globals::registry_queue_init::<WaylandOutputs>(&conn)
            .map_err(|_| "wayland_connect_failed")?;
    let qh = queue.handle();
    let outputs: Vec<u32> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|global| global.interface == "wl_output")
            .map(|global| global.name)
            .collect()
    });
    for name in outputs {
        // The first version of `wl_output` already has the mode event.
        let _: WlOutput = globals.registry().bind(name, 1, &qh, name);
    }
    let mut state = WaylandOutputs::default();
    queue
        .roundtrip(&mut state)
        .map_err(|_| "wayland_connect_failed")?;
    select_wayland_refresh_hz(&state.current_mhz)
}
