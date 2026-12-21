//! Linux clipboard watch for the clipboard-image tip.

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

    /// The watch lost its connection. The token keeps its count so a later watch never reuses one.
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

static LOG: Mutex<SelectionLog> = Mutex::new(SelectionLog::new());

/// The latest `(change token, has pasteable image)`. The first call starts the watch.
pub(crate) fn snapshot() -> (Option<u64>, bool) {
    start();
    LOG.lock().snapshot()
}

/// Start the watch thread. Later calls do nothing.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("clipboard-watch".to_owned())
            .spawn(run);
        if let Err(e) = spawned {
            tracing::debug!("clipboard watch did not start: {e}");
        }
    });
}

fn env_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Wayland data-control first. A compositor without it leaves the X11 selection, which XWayland mirrors.
fn run() {
    if env_present("WAYLAND_DISPLAY") && !env_present("GROK_CLIPBOARD_NO_DATA_CONTROL") {
        let ended = wayland::watch();
        tracing::debug!("clipboard watch (wayland) ended: {ended:#}");
        LOG.lock().clear();
    }
    if env_present("DISPLAY") {
        let ended = x11::watch();
        tracing::debug!("clipboard watch (x11) ended: {ended:#}");
        LOG.lock().clear();
    }
}

mod x11 {
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    use super::{FILE_LIST_TYPE, IMAGE_TYPE, LOG, offers_pasteable_image};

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

    /// Runs until the connection fails, and returns that failure.
    pub(super) fn watch() -> anyhow::Error {
        match watch_inner() {
            Ok(never) => match never {},
            Err(e) => e,
        }
    }

    fn watch_inner() -> anyhow::Result<std::convert::Infallible> {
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

        // The selection that exists at the start counts as the first change.
        let mut changed = true;
        loop {
            if changed {
                let (has_image, changed_again) = watch.classify()?;
                LOG.lock().record(has_image);
                changed = changed_again;
                continue;
            }
            if watch.is_owner_change(&watch.conn.wait_for_event()?) {
                changed = true;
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

    use wayland_client::backend::ObjectId;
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

    use super::{LOG, offers_pasteable_image};

    #[derive(Default)]
    struct Watch {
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

    /// Runs until the connection fails or the compositor ends the device, and returns the reason.
    pub(super) fn watch() -> anyhow::Error {
        match watch_inner() {
            Ok(()) => anyhow::anyhow!("the compositor ended the data-control device"),
            Err(e) => e,
        }
    }

    fn watch_inner() -> anyhow::Result<()> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<Watch>(&conn)?;
        let qh = queue.handle();
        let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=1, ())?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
        let _device = manager.get_data_device(&seat, &qh, ());
        let mut watch = Watch::default();
        while !watch.finished {
            queue.blocking_dispatch(&mut watch)?;
        }
        Ok(())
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
                    LOG.lock().record(has_image);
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
}
