//! Linux clipboard watch for the clipboard-image tip.

use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;

use parking_lot::Mutex;

/// The type the Linux paste path reads for an image.
const IMAGE_TYPE: &str = "image/png";
/// A copy from a file manager. Ctrl+V handles it as a path, not as an image.
const FILE_LIST_TYPE: &str = "text/uri-list";

/// Whether Ctrl+V pastes an image for a selection that offers `types`.
pub(crate) fn offers_pasteable_image<'a>(types: impl IntoIterator<Item = &'a str>) -> bool {
    let mut image = false;
    for offered in types {
        if offered == FILE_LIST_TYPE {
            return false;
        }
        image |= offered == IMAGE_TYPE;
    }
    image
}

/// The latest selection the watch saw. Each new selection gets a new token, so the same type list twice reads as copies.
#[derive(Debug, Default)]
pub(crate) struct SelectionLog {
    changes: u64,
    latest: Option<bool>,
}

impl SelectionLog {
    const fn new() -> Self {
        Self {
            changes: 0,
            latest: None,
        }
    }

    /// Record a new selection owner, or an empty selection.
    pub(crate) fn record(&mut self, has_image: bool) {
        self.changes += 1;
        self.latest = Some(has_image);
    }

    /// The watch stopped or lost its connection. The token keeps its count so a later watch never reuses one.
    pub(crate) fn clear(&mut self) {
        self.latest = None;
    }

    /// `(None, false)` until the watch has seen a selection.
    pub(crate) fn snapshot(&self) -> (Option<u64>, bool) {
        match self.latest {
            Some(has_image) => (Some(self.changes), has_image),
            None => (None, false),
        }
    }
}

/// What the newest watch found on this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capability {
    /// No watch has finished its connect yet.
    Unknown,
    /// A watch connected and found its protocol or extension.
    Available,
    /// No backend connected with its protocol, or the connection of the watch ended.
    Unavailable,
}

/// How a watch thread ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunEnd {
    /// No backend connected with its protocol.
    NoWatch,
    /// The connection of a working watch ended.
    Lost,
    /// The owner stopped the watch, or a check-only run found its answer.
    Stopped,
}

/// What the owner does after a change of the row.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Nothing,
    /// Start a thread with this generation.
    Spawn(u64),
    /// Signal the running thread to end.
    Stop,
}

/// The lifecycle of the watch thread, apart from the thread, so a test drives it with no display.
#[derive(Debug)]
pub(crate) struct Lifecycle {
    /// The row asks for the watch.
    wanted: bool,
    /// The generation of the thread that the owner has not stopped.
    running: Option<u64>,
    /// The generation of the newest thread. Only it reports the capability.
    latest: u64,
    capability: Capability,
}

impl Lifecycle {
    pub(crate) const fn new() -> Self {
        Self {
            wanted: false,
            running: None,
            latest: 0,
            capability: Capability::Unknown,
        }
    }

    pub(crate) fn capability(&self) -> Capability {
        self.capability
    }

    /// The row changed, or the app applied it at startup.
    /// A thread starts when the row wants one on a capable host, or when the capability is still unknown.
    /// A host found unavailable gets no new thread.
    pub(crate) fn set_wanted(&mut self, wanted: bool) -> Step {
        self.wanted = wanted;
        match self.running {
            Some(_) if wanted => Step::Nothing,
            Some(_) => {
                self.running = None;
                Step::Stop
            }
            None => {
                let spawn = match self.capability {
                    Capability::Unknown => true,
                    Capability::Available => wanted,
                    Capability::Unavailable => false,
                };
                if !spawn {
                    return Step::Nothing;
                }
                self.latest += 1;
                self.running = Some(self.latest);
                Step::Spawn(self.latest)
            }
        }
    }

    /// A thread connected and found its protocol. Returns whether it keeps on watching.
    pub(crate) fn found(&mut self, generation: u64) -> bool {
        if generation == self.latest {
            self.capability = Capability::Available;
        }
        self.may_record(generation)
    }

    /// Only the thread the row wants writes the selection log.
    pub(crate) fn may_record(&self, generation: u64) -> bool {
        self.wanted && self.running == Some(generation)
    }

    /// A thread ended. Returns whether the selection log was its log, so the owner clears it.
    pub(crate) fn ended(&mut self, generation: u64, end: RunEnd) -> bool {
        if generation != self.latest {
            return false;
        }
        if end != RunEnd::Stopped {
            self.capability = Capability::Unavailable;
        }
        if self.running == Some(generation) {
            self.running = None;
        }
        true
    }
}

struct WatchState {
    life: Lifecycle,
    log: SelectionLog,
    /// The owner end of the stop signal. Dropping it wakes the thread, which then ends.
    stop: Option<UnixStream>,
}

static STATE: Mutex<WatchState> = Mutex::new(WatchState {
    life: Lifecycle::new(),
    log: SelectionLog::new(),
    stop: None,
});

/// The latest `(change token, has pasteable image)`. `(None, false)` while no watch runs.
pub(crate) fn snapshot() -> (Option<u64>, bool) {
    STATE.lock().log.snapshot()
}

/// What the newest watch found. It never blocks on the display.
pub(crate) fn capability() -> Capability {
    STATE.lock().life.capability()
}

/// Start the watch when `wanted`, or stop it. The first call starts a check run even when not `wanted`.
pub(crate) fn set_wanted(wanted: bool) {
    let mut state = STATE.lock();
    match state.life.set_wanted(wanted) {
        Step::Nothing => {}
        Step::Stop => {
            state.stop = None;
            state.log.clear();
        }
        Step::Spawn(generation) => {
            let (keep, signal) = match UnixStream::pair() {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::debug!("clipboard watch did not start: {e}");
                    state.life.ended(generation, RunEnd::NoWatch);
                    return;
                }
            };
            let spawned = std::thread::Builder::new()
                .name("clipboard-watch".to_owned())
                .spawn(move || run(generation, &signal));
            match spawned {
                Ok(_) => state.stop = Some(keep),
                Err(e) => {
                    tracing::debug!("clipboard watch did not start: {e}");
                    state.life.ended(generation, RunEnd::NoWatch);
                }
            }
        }
    }
}

fn found(generation: u64) -> bool {
    STATE.lock().life.found(generation)
}

fn record(generation: u64, has_image: bool) {
    let mut state = STATE.lock();
    if state.life.may_record(generation) {
        state.log.record(has_image);
    }
}

fn clear(generation: u64) {
    let mut state = STATE.lock();
    if state.life.may_record(generation) {
        state.log.clear();
    }
}

fn env_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// How one backend ended.
enum BackendEnd {
    Stopped,
    Failed {
        /// The backend reached its protocol before the failure.
        ready: bool,
        error: anyhow::Error,
    },
}

fn run(generation: u64, stop: &UnixStream) {
    let end = run_backends(generation, stop);
    tracing::debug!("clipboard watch ended: {end:?}");
    let mut state = STATE.lock();
    if state.life.ended(generation, end) {
        state.log.clear();
    }
}

/// Wayland data-control first. A compositor without it leaves the X11 selection, which XWayland mirrors.
fn run_backends(generation: u64, stop: &UnixStream) -> RunEnd {
    let mut ready = false;
    if env_present("WAYLAND_DISPLAY") && !env_present("GROK_CLIPBOARD_NO_DATA_CONTROL") {
        match wayland::watch(generation, stop) {
            BackendEnd::Stopped => return RunEnd::Stopped,
            BackendEnd::Failed { ready: r, error } => {
                tracing::debug!("clipboard watch (wayland) ended: {error:#}");
                ready |= r;
                clear(generation);
            }
        }
    }
    if env_present("DISPLAY") {
        match x11::watch(generation, stop) {
            BackendEnd::Stopped => return RunEnd::Stopped,
            BackendEnd::Failed { ready: r, error } => {
                tracing::debug!("clipboard watch (x11) ended: {error:#}");
                ready |= r;
            }
        }
    }
    if ready { RunEnd::Lost } else { RunEnd::NoWatch }
}

/// Block until `fd` has input or the owner drops its end of `stop`. Returns false for the stop.
fn wait_readable(fd: BorrowedFd<'_>, stop: &UnixStream) -> std::io::Result<bool> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    let mut fds = [
        PollFd::new(fd, PollFlags::POLLIN),
        PollFd::new(stop.as_fd(), PollFlags::POLLIN),
    ];
    loop {
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => break,
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(fds[1].revents().is_none_or(|flags| flags.is_empty()))
}

mod x11 {
    use std::os::fd::AsFd as _;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    use super::{BackendEnd, FILE_LIST_TYPE, IMAGE_TYPE, offers_pasteable_image};

    /// How long the selection owner has to answer a `TARGETS` request.
    const TARGETS_WAIT: Duration = Duration::from_secs(1);
    const TARGETS_POLL: Duration = Duration::from_millis(5);

    struct Watch {
        conn: RustConnection,
        window: Window,
        clipboard: Atom,
        targets: Atom,
        property: Atom,
        image: Atom,
        file_list: Atom,
    }

    /// Runs until the owner stops it or the connection fails.
    pub(super) fn watch(generation: u64, stop: &UnixStream) -> BackendEnd {
        let mut ready = false;
        match watch_inner(generation, stop, &mut ready) {
            Ok(()) => BackendEnd::Stopped,
            Err(error) => BackendEnd::Failed { ready, error },
        }
    }

    fn watch_inner(generation: u64, stop: &UnixStream, ready: &mut bool) -> anyhow::Result<()> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| anyhow::anyhow!("no screen"))?
            .root;
        let window = conn.generate_id()?;
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?;
        let atom = |name: &str| -> anyhow::Result<Atom> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        let watch = Watch {
            clipboard: atom("CLIPBOARD")?,
            targets: atom("TARGETS")?,
            property: atom("GROK_CLIPBOARD_TARGETS")?,
            image: atom(IMAGE_TYPE)?,
            file_list: atom(FILE_LIST_TYPE)?,
            window,
            conn,
        };
        watch.conn.xfixes_query_version(5, 0)?.reply()?;
        watch
            .conn
            .xfixes_select_selection_input(
                watch.window,
                watch.clipboard,
                SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE,
            )?
            .check()?;
        *ready = true;
        if !super::found(generation) {
            return Ok(());
        }

        // The selection that exists at the start counts as the first change.
        let mut changed = true;
        loop {
            if changed {
                let (has_image, changed_again) = watch.classify()?;
                super::record(generation, has_image);
                changed = changed_again;
                continue;
            }
            if let Some(event) = watch.conn.poll_for_event()? {
                changed = watch.is_owner_change(&event);
                continue;
            }
            if !super::wait_readable(watch.conn.stream().as_fd(), stop)? {
                return Ok(());
            }
        }
    }

    impl Watch {
        fn is_owner_change(&self, event: &Event) -> bool {
            matches!(event, Event::XfixesSelectionNotify(e) if e.selection == self.clipboard)
        }

        /// Ask the owner for its type list. Returns `(has image, the owner changed during the wait)`.
        /// An owner that does not answer in time reads as no image.
        fn classify(&self) -> anyhow::Result<(bool, bool)> {
            let owner = self
                .conn
                .get_selection_owner(self.clipboard)?
                .reply()?
                .owner;
            if owner == x11rb::NONE {
                return Ok((false, false));
            }
            self.conn.convert_selection(
                self.window,
                self.clipboard,
                self.targets,
                self.property,
                x11rb::CURRENT_TIME,
            )?;
            self.conn.flush()?;

            let deadline = Instant::now() + TARGETS_WAIT;
            let mut changed_again = false;
            loop {
                match self.conn.poll_for_event()? {
                    Some(Event::SelectionNotify(e))
                        if e.requestor == self.window
                            && e.selection == self.clipboard
                            && e.target == self.targets =>
                    {
                        if e.property == x11rb::NONE {
                            return Ok((false, changed_again));
                        }
                        return Ok((self.read_targets()?, changed_again));
                    }
                    Some(event) => changed_again |= self.is_owner_change(&event),
                    None if Instant::now() >= deadline => return Ok((false, changed_again)),
                    None => std::thread::sleep(TARGETS_POLL),
                }
            }
        }

        fn read_targets(&self) -> anyhow::Result<bool> {
            let reply = self
                .conn
                .get_property(true, self.window, self.property, AtomEnum::ANY, 0, 4096)?
                .reply()?;
            let Some(atoms) = reply.value32() else {
                return Ok(false);
            };
            Ok(offers_pasteable_image(atoms.filter_map(|atom| {
                if atom == self.image {
                    Some(IMAGE_TYPE)
                } else if atom == self.file_list {
                    Some(FILE_LIST_TYPE)
                } else {
                    None
                }
            })))
        }
    }
}

mod wayland {
    use std::collections::HashMap;
    use std::os::unix::net::UnixStream;

    use wayland_client::backend::{ObjectId, WaylandError};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
    use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
        self, ZwlrDataControlDeviceV1,
    };
    use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::{
        self, ZwlrDataControlManagerV1,
    };
    use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::{
        self, ZwlrDataControlOfferV1,
    };

    use super::{BackendEnd, offers_pasteable_image};

    struct Watch {
        generation: u64,
        /// Each live offer with the types it has listed so far.
        offers: HashMap<ObjectId, (ZwlrDataControlOfferV1, Vec<String>)>,
        selection: Option<ObjectId>,
        finished: bool,
    }

    impl Watch {
        fn drop_offer(&mut self, id: &ObjectId) {
            if let Some((offer, _)) = self.offers.remove(id) {
                offer.destroy();
            }
        }
    }

    /// Runs until the owner stops it, the connection fails, or the compositor ends the device.
    pub(super) fn watch(generation: u64, stop: &UnixStream) -> BackendEnd {
        let mut ready = false;
        match watch_inner(generation, stop, &mut ready) {
            Ok(()) => BackendEnd::Stopped,
            Err(error) => BackendEnd::Failed { ready, error },
        }
    }

    fn watch_inner(generation: u64, stop: &UnixStream, ready: &mut bool) -> anyhow::Result<()> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<Watch>(&conn)?;
        let qh = queue.handle();
        let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=1, ())?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
        let _device = manager.get_data_device(&seat, &qh, ());
        *ready = true;
        if !super::found(generation) {
            return Ok(());
        }
        let mut watch = Watch {
            generation,
            offers: HashMap::new(),
            selection: None,
            finished: false,
        };
        while !watch.finished {
            queue.dispatch_pending(&mut watch)?;
            queue.flush()?;
            let Some(guard) = queue.prepare_read() else {
                continue;
            };
            if !super::wait_readable(guard.connection_fd(), stop)? {
                return Ok(());
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("the compositor ended the data-control device")
    }

    impl Dispatch<ZwlrDataControlDeviceV1, ()> for Watch {
        fn event(
            state: &mut Self,
            _proxy: &ZwlrDataControlDeviceV1,
            event: zwlr_data_control_device_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
            use zwlr_data_control_device_v1::Event;
            match event {
                Event::DataOffer { id } => {
                    state.offers.insert(id.id(), (id, Vec::new()));
                }
                Event::Selection { id } => {
                    let new = id.map(|offer| offer.id());
                    let has_image = new
                        .as_ref()
                        .and_then(|id| state.offers.get(id))
                        .is_some_and(|(_, types)| {
                            offers_pasteable_image(types.iter().map(String::as_str))
                        });
                    super::record(state.generation, has_image);
                    if let Some(old) = std::mem::replace(&mut state.selection, new) {
                        state.drop_offer(&old);
                    }
                }
                Event::PrimarySelection { id: Some(offer) } => state.drop_offer(&offer.id()),
                Event::Finished => state.finished = true,
                _ => {}
            }
        }

        event_created_child!(Watch, ZwlrDataControlDeviceV1, [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
        ]);
    }

    impl Dispatch<ZwlrDataControlOfferV1, ()> for Watch {
        fn event(
            state: &mut Self,
            proxy: &ZwlrDataControlOfferV1,
            event: zwlr_data_control_offer_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
            if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
                && let Some((_, types)) = state.offers.get_mut(&proxy.id())
            {
                types.push(mime_type);
            }
        }
    }

    impl Dispatch<ZwlrDataControlManagerV1, ()> for Watch {
        fn event(
            _state: &mut Self,
            _proxy: &ZwlrDataControlManagerV1,
            _event: zwlr_data_control_manager_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for Watch {
        fn event(
            _state: &mut Self,
            _proxy: &wl_seat::WlSeat,
            _event: wl_seat::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Watch {
        fn event(
            _state: &mut Self,
            _proxy: &wl_registry::WlRegistry,
            _event: wl_registry::Event,
            _data: &GlobalListContents,
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_type_with_no_file_list_is_pasteable() {
        assert!(offers_pasteable_image(["TARGETS", "image/png"]));
        assert!(offers_pasteable_image([
            "text/html",
            "image/png",
            "image/bmp"
        ]));
        assert!(!offers_pasteable_image(["UTF8_STRING", "text/plain"]));
        assert!(
            !offers_pasteable_image(["image/bmp"]),
            "the paste path reads PNG"
        );
        assert!(!offers_pasteable_image(["image/png", "text/uri-list"]));
        assert!(!offers_pasteable_image(["text/uri-list", "image/png"]));
        assert!(!offers_pasteable_image([]));
    }

    #[test]
    fn each_selection_gets_a_new_token() {
        let mut log = SelectionLog::default();
        assert_eq!(log.snapshot(), (None, false), "nothing seen yet");
        log.record(true);
        let first = log.snapshot();
        assert_eq!(first, (Some(1), true));
        log.record(true);
        let second = log.snapshot();
        assert!(second.1);
        assert_ne!(first.0, second.0, "the same types again is a new copy");
        log.record(false);
        assert_eq!(log.snapshot(), (Some(3), false));
    }

    #[test]
    fn a_lost_connection_reads_as_unavailable_and_keeps_the_count() {
        let mut log = SelectionLog::default();
        log.record(true);
        log.clear();
        assert_eq!(log.snapshot(), (None, false));
        log.record(true);
        assert_eq!(log.snapshot(), (Some(2), true));
    }

    #[test]
    fn a_host_with_no_protocol_or_extension_is_unavailable() {
        let mut life = Lifecycle::new();
        assert_eq!(life.capability(), Capability::Unknown);
        assert_eq!(life.set_wanted(true), Step::Spawn(1));
        assert!(life.ended(1, RunEnd::NoWatch));
        assert_eq!(life.capability(), Capability::Unavailable);
        assert_eq!(
            life.set_wanted(true),
            Step::Nothing,
            "an unavailable host starts no new watch"
        );
    }

    #[test]
    fn a_watch_that_found_its_protocol_is_available_and_records() {
        let mut life = Lifecycle::new();
        assert_eq!(life.set_wanted(true), Step::Spawn(1));
        assert!(!life.may_record(2));
        assert!(life.found(1), "the wanted watch keeps on watching");
        assert_eq!(life.capability(), Capability::Available);
        assert!(life.may_record(1));
        assert!(life.ended(1, RunEnd::Lost));
        assert_eq!(life.capability(), Capability::Unavailable);
        assert!(!life.may_record(1));
    }

    #[test]
    fn the_row_off_stops_the_watch_and_the_row_on_starts_a_new_one() {
        let mut life = Lifecycle::new();
        assert_eq!(life.set_wanted(true), Step::Spawn(1));
        assert!(life.found(1));
        assert_eq!(life.set_wanted(false), Step::Stop);
        assert!(!life.may_record(1), "a stopped watch records nothing");
        assert_eq!(life.set_wanted(false), Step::Nothing);
        assert!(life.ended(1, RunEnd::Stopped));
        assert_eq!(
            life.capability(),
            Capability::Available,
            "a stop keeps the row listed"
        );
        assert_eq!(life.set_wanted(true), Step::Spawn(2));
        assert!(life.found(2));
        assert!(life.may_record(2));
    }

    #[test]
    fn a_quick_toggle_leaves_the_old_thread_without_a_say() {
        let mut life = Lifecycle::new();
        assert_eq!(life.set_wanted(true), Step::Spawn(1));
        assert_eq!(life.set_wanted(false), Step::Stop);
        assert_eq!(life.set_wanted(true), Step::Spawn(2));
        assert!(!life.found(1), "the stopped thread ends at its check");
        assert_eq!(life.capability(), Capability::Unknown);
        assert!(!life.ended(1, RunEnd::NoWatch), "the log is not its log");
        assert_eq!(life.capability(), Capability::Unknown);
        assert!(life.found(2));
        assert_eq!(life.capability(), Capability::Available);
    }

    #[test]
    fn the_row_off_at_startup_runs_one_check_that_ends_at_its_answer() {
        let mut life = Lifecycle::new();
        assert_eq!(life.set_wanted(false), Step::Spawn(1));
        assert!(!life.found(1), "a check-only run does not watch");
        assert!(!life.may_record(1));
        assert!(life.ended(1, RunEnd::Stopped));
        assert_eq!(life.capability(), Capability::Available);
        assert_eq!(life.set_wanted(false), Step::Nothing, "the answer is known");
        assert_eq!(life.set_wanted(true), Step::Spawn(2));
    }

    #[test]
    fn the_row_on_during_the_check_keeps_the_check_thread_watching() {
        let mut life = Lifecycle::new();
        assert_eq!(life.set_wanted(false), Step::Spawn(1));
        assert_eq!(life.set_wanted(true), Step::Nothing);
        assert!(life.found(1));
        assert!(life.may_record(1));
    }

    #[test]
    fn the_stop_signal_wakes_the_wait() {
        let (watched, mut peer) = UnixStream::pair().expect("socket pair");
        let (keep, signal) = UnixStream::pair().expect("socket pair");
        std::io::Write::write_all(&mut peer, b"x").expect("write");
        assert!(
            wait_readable(watched.as_fd(), &signal).expect("poll"),
            "input on the watched descriptor"
        );
        drop(keep);
        let (idle, _idle_peer) = UnixStream::pair().expect("socket pair");
        assert!(
            !wait_readable(idle.as_fd(), &signal).expect("poll"),
            "the dropped owner end reads as a stop"
        );
    }
}
