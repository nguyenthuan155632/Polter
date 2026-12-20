//! The portal session: RemoteDesktop with ScreenCast sources and the clipboard, request and
//! response handling, and the signals that end a session.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::clipboard::ClipState;
use crate::dbus::{lock, Bus, BusError, Incoming, Message, Value, CALL_TIMEOUT};
use crate::ei::{self, Eis};
use crate::pipewire::{self, Capture};
use crate::{CaptureEvent, Error, Event, Options, Progress, Stream};

pub(crate) const DEST: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PATH: &str = "/org/freedesktop/portal/desktop";
pub(crate) const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
pub(crate) const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
pub(crate) const CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

pub(crate) const DEVICE_KEYBOARD: u32 = 1;
pub(crate) const DEVICE_POINTER: u32 = 2;
const SOURCE_MONITOR: u32 = 1;
const SOURCE_WINDOW: u32 = 2;
/// Logical size given to a window stream: its real size follows the window and comes with the
/// pictures, so pointer positions are bounded by the caller, not by this.
const WINDOW_REACH: u32 = 1 << 15;
const CURSOR_EMBEDDED: u32 = 2;
const CURSOR_METADATA: u32 = 4;
const PERSIST_UNTIL_REVOKED: u32 = 2;

/// How long to wait for the answer before telling the caller a question is probably shown.
const DIALOG_HINT_AFTER: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_millis(250);
/// Time the compositor gets to apply input before the session closes.
const INPUT_DRAIN: Duration = Duration::from_millis(250);

static TOKENS: AtomicU32 = AtomicU32::new(0);

fn token(kind: &str) -> String {
    let n = TOKENS.fetch_add(1, Ordering::SeqCst);
    format!("polter_{kind}_{}_{n}", std::process::id())
}

/// State the bus reader thread updates from signals.
pub(crate) struct Shared {
    responses: Mutex<HashMap<String, Sender<(u32, Value)>>>,
    pub(crate) session_path: Mutex<String>,
    closed: AtomicBool,
    /// Set once `open` returned the session; events before that are not reported.
    opened: AtomicBool,
    events: Box<dyn Fn(Event) + Send + Sync>,
    pub(crate) clip: ClipState,
    pub(crate) bus: OnceLock<Bus>,
    /// Running captures, ended when the session closes (the stream itself only pauses).
    captures: Mutex<Vec<Weak<pipewire::Inner>>>,
}

impl Shared {
    pub(crate) fn emit(&self, e: Event) {
        (self.events)(e);
    }

    pub(crate) fn mark_closed(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // Wake anyone waiting for a response.
            lock(&self.responses).clear();
            self.clip.wake();
            let captures = std::mem::take(&mut *lock(&self.captures));
            for c in captures.iter().filter_map(Weak::upgrade) {
                c.end(Error::SessionClosed);
            }
            if self.opened.load(Ordering::SeqCst) {
                self.emit(Event::Closed);
            }
        }
    }

    fn handle(self: &Arc<Self>, incoming: Incoming) {
        let msg = match incoming {
            Incoming::Signal(m) => m,
            Incoming::Call(_) => return,
            Incoming::Disconnected => {
                self.mark_closed();
                return;
            }
        };
        let path = msg.path.clone().unwrap_or_default();
        if msg.is(REQUEST, "Response") {
            let tx = lock(&self.responses).remove(&path);
            if let (Some(tx), Some(code)) = (tx, msg.arg(0).and_then(Value::as_u32)) {
                let results = msg
                    .arg(1)
                    .cloned()
                    .unwrap_or_else(|| Value::dict(Vec::<(String, Value)>::new()));
                let _ = tx.send((code, results));
            }
            return;
        }
        let ours = {
            let session = lock(&self.session_path);
            !session.is_empty() && *session == path
        };
        let session_arg = msg.arg(0).and_then(Value::as_str).map(String::from);
        let ours_by_arg = {
            let session = lock(&self.session_path);
            !session.is_empty() && session_arg.as_deref() == Some(session.as_str())
        };
        if msg.is(SESSION, "Closed") && ours {
            self.mark_closed();
        } else if msg.is("org.freedesktop.DBus", "NameOwnerChanged") {
            // The portal itself went away: every session it held is gone.
            let name = msg.arg(0).and_then(Value::as_str);
            let new_owner = msg.arg(2).and_then(Value::as_str);
            if name == Some(DEST) && new_owner == Some("") && !lock(&self.session_path).is_empty() {
                self.mark_closed();
            }
        } else if msg.is(CLIPBOARD, "SelectionOwnerChanged") && ours_by_arg {
            self.clip.owner_changed(self, msg.arg(1));
        } else if msg.is(CLIPBOARD, "SelectionTransfer") && ours_by_arg {
            let mime = msg.arg(1).and_then(Value::as_str).unwrap_or_default();
            if let Some(serial) = msg.arg(2).and_then(Value::as_u32) {
                self.clip.transfer(self, mime.to_string(), serial);
            }
        }
    }

    pub(crate) fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

pub(crate) fn bus_error(e: BusError) -> Error {
    match e {
        BusError::Connect(why) => Error::NoBus(why),
        BusError::Disconnected => Error::SessionClosed,
        BusError::Remote { name, message } if name.ends_with(".ServiceUnknown") => {
            Error::PortalMissing(format!("xdg-desktop-portal is not running ({message})"))
        }
        BusError::Remote { name, message } if name.ends_with(".UnknownMethod") => Error::Portal(
            format!("this portal version lacks a needed method ({message})"),
        ),
        other => Error::Portal(other.to_string()),
    }
}

/// A RemoteDesktop portal session with screen sources. Dropping it closes the session.
pub struct Session {
    pub(crate) bus: Bus,
    pub(crate) shared: Arc<Shared>,
    pub(crate) path: String,
    streams: Vec<Stream>,
    restore_token: Option<String>,
    persistent: bool,
    pub(crate) devices: u32,
    cursor_meta: bool,
    pub(crate) clipboard: bool,
    pub(crate) typing: Mutex<()>,
    /// When input was last sent, so closing can let it drain first.
    pub(crate) last_input: Mutex<Option<Instant>>,
    /// Input through EIS (GNOME), which then replaces the Notify methods.
    pub(crate) eis: Option<Eis>,
    /// Why input does not work: the portal switched it to EIS, and EIS could not be set up.
    pub(crate) input_broken: Option<Error>,
    /// Each stream's `mapping_id`, which names it among the regions of EIS devices.
    pub(crate) mapping_ids: HashMap<u32, String>,
    /// With EIS: Mutter's own session for scrolling as with fingers, opened on the first smooth
    /// scroll; `Some(None)` where Mutter offers none.
    pub(crate) finger_scroll: Mutex<Option<Option<crate::mutter::FingerScroll>>>,
}

impl Session {
    /// Opens a session; see the crate documentation.
    pub fn open(
        options: &Options,
        events: impl Fn(Event) + Send + Sync + 'static,
        mut progress: impl FnMut(Progress) -> bool,
    ) -> Result<Session, Error> {
        let shared = Arc::new(Shared {
            responses: Mutex::new(HashMap::new()),
            session_path: Mutex::new(String::new()),
            closed: AtomicBool::new(false),
            opened: AtomicBool::new(false),
            events: Box::new(events),
            clip: ClipState::default(),
            bus: OnceLock::new(),
            captures: Mutex::new(Vec::new()),
        });
        let handler_state = Arc::clone(&shared);
        let bus = Bus::session(Box::new(move |m| handler_state.handle(m))).map_err(bus_error)?;
        let _ = shared.bus.set(bus.clone());
        let opened = Self::negotiate(&bus, &shared, options, &mut progress);
        if opened.is_err() {
            // Ends the reader thread; it holds the only other reference to `shared`.
            bus.close();
        }
        opened
    }

    fn negotiate(
        bus: &Bus,
        shared: &Arc<Shared>,
        options: &Options,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Session, Error> {
        bus.daemon(
            "AddMatch",
            vec![Value::str(&format!("type='signal',sender='{DEST}'"))],
        )
        .map_err(bus_error)?;
        bus.daemon(
            "AddMatch",
            vec![Value::str(&format!(
                "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{DEST}'"
            ))],
        )
        .map_err(bus_error)?;

        let rd_version = match property(bus, REMOTE_DESKTOP, "version") {
            Ok(v) => v.as_u32().unwrap_or(1),
            Err(BusError::Remote { name, message }) if !name.ends_with(".ServiceUnknown") => {
                return Err(Error::PortalMissing(format!(
                    "the portal has no RemoteDesktop interface for this desktop ({message})"
                )))
            }
            Err(e) => return Err(bus_error(e)),
        };
        let sc_version = property(bus, SCREEN_CAST, "version")
            .map_err(|_| Error::PortalMissing("the portal has no ScreenCast interface".into()))?
            .as_u32()
            .unwrap_or(1);
        let cursor_modes = property(bus, SCREEN_CAST, "AvailableCursorModes")
            .ok()
            .and_then(|v| v.as_u32())
            .unwrap_or(0);
        let source_types = property(bus, SCREEN_CAST, "AvailableSourceTypes")
            .ok()
            .and_then(|v| v.as_u32())
            .unwrap_or(SOURCE_MONITOR);
        if source_types & SOURCE_MONITOR == 0 {
            return Err(Error::PortalMissing(
                "the portal cannot share monitors on this desktop".into(),
            ));
        }
        let clip_version = property(bus, CLIPBOARD, "version")
            .ok()
            .and_then(|v| v.as_u32());

        // CreateSession: the session handle comes in the response.
        let results = request(
            bus,
            shared,
            REMOTE_DESKTOP,
            "CreateSession",
            vec![],
            vec![("session_handle_token", Value::str(&token("session")))],
            None,
            progress,
        )?;
        let path = results
            .get("session_handle")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Portal("CreateSession returned no session".into()))?
            .to_string();
        *lock(&shared.session_path) = path.clone();
        let session = Value::path(&path);
        let close_session = || {
            let _ = bus.call_no_reply(Message::call(DEST, &path, SESSION, "Close", vec![]));
        };
        let cursor = if cursor_modes & CURSOR_METADATA != 0 {
            Some(CURSOR_METADATA)
        } else if cursor_modes & CURSOR_EMBEDDED != 0 {
            Some(CURSOR_EMBEDDED)
        } else {
            None
        };
        let result = (|| {
            // Persistence needs RemoteDesktop version 2; older portals ask every time.
            let persistent = rd_version >= 2;
            let mut select = vec![("types", Value::U32(DEVICE_KEYBOARD | DEVICE_POINTER))];
            if persistent {
                select.push(("persist_mode", Value::U32(PERSIST_UNTIL_REVOKED)));
                if let Some(t) = options.restore_token.as_deref().filter(|t| !t.is_empty()) {
                    select.push(("restore_token", Value::str(t)));
                }
            }
            request(
                bus,
                shared,
                REMOTE_DESKTOP,
                "SelectDevices",
                vec![session.clone()],
                select,
                None,
                progress,
            )?;

            let mut sources = vec![
                ("types", Value::U32(SOURCE_MONITOR)),
                ("multiple", Value::Bool(true)),
            ];
            if let (Some(c), true) = (cursor, sc_version >= 2) {
                sources.push(("cursor_mode", Value::U32(c)));
            }
            request(
                bus,
                shared,
                SCREEN_CAST,
                "SelectSources",
                vec![session.clone()],
                sources,
                None,
                progress,
            )?;

            let mut clipboard = false;
            if options.clipboard && clip_version.is_some() {
                // Must come before Start. A refusal only means no clipboard.
                clipboard = bus
                    .call(
                        Message::call(
                            DEST,
                            PATH,
                            CLIPBOARD,
                            "RequestClipboard",
                            vec![session.clone(), Value::dict(Vec::<(String, Value)>::new())],
                        ),
                        CALL_TIMEOUT,
                    )
                    .is_ok();
            }

            let results = request(
                bus,
                shared,
                REMOTE_DESKTOP,
                "Start",
                vec![session.clone(), Value::str("")],
                vec![],
                Some(options.approval_timeout),
                progress,
            )?;
            let devices = results.get("devices").and_then(Value::as_u32).unwrap_or(0);
            let restore_token = results
                .get("restore_token")
                .and_then(Value::as_str)
                .map(String::from);
            clipboard = clipboard
                && results
                    .get("clipboard_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let streams = parse_streams(results.get("streams"));
            if streams.is_empty() {
                return Err(Error::Portal("no monitor was shared".into()));
            }
            let mapping_ids = mapping_ids(results.get("streams"));
            Ok((
                devices,
                restore_token,
                clipboard,
                streams,
                persistent,
                mapping_ids,
            ))
        })();
        let (devices, restore_token, clipboard, streams, persistent, mapping_ids) = match result {
            Ok(r) => r,
            Err(e) => {
                close_session();
                return Err(e);
            }
        };
        let mut s = Session {
            bus: bus.clone(),
            shared: Arc::clone(shared),
            path,
            streams,
            persistent: persistent && restore_token.is_some(),
            restore_token,
            devices,
            cursor_meta: cursor == Some(CURSOR_METADATA),
            clipboard,
            typing: Mutex::new(()),
            last_input: Mutex::new(None),
            eis: None,
            input_broken: None,
            mapping_ids,
            finger_scroll: Mutex::new(None),
        };
        if rd_version >= 2 && devices != 0 && eis_wanted() {
            s.connect_eis();
        }
        if s.eis.is_none() {
            s.warm_up_input();
        }
        s.probe_pixel_sizes();
        shared.opened.store(true, Ordering::SeqCst);
        if shared.closed() {
            return Err(Error::SessionClosed);
        }
        Ok(s)
    }

    /// Moves the session's input to EIS (`ConnectToEIS`), which tells the keyboard's lock
    /// state and keymap. Where the portal has no such method or refuses, the Notify methods
    /// stay; once the portal handed out the connection they no longer work, so a connection
    /// that cannot be set up leaves the session without input.
    fn connect_eis(&mut self) {
        let reply = self.bus.call(
            Message::call(
                DEST,
                PATH,
                REMOTE_DESKTOP,
                "ConnectToEIS",
                vec![
                    Value::path(&self.path),
                    Value::dict(Vec::<(String, Value)>::new()),
                ],
            ),
            CALL_TIMEOUT,
        );
        let fd = match reply {
            Ok(r) => r.fd(0),
            Err(_) => return,
        };
        let Some(fd) = fd else {
            self.input_broken = Some(Error::Portal(
                "the portal's input connection (EIS) came without a socket".into(),
            ));
            return;
        };
        let shared = Arc::clone(&self.shared);
        let bus = self.bus.clone();
        let path = self.path.clone();
        let on_lost = Box::new(move || {
            // The compositor dropped the input connection: the session cannot take input any
            // more, so it ends, and the next use opens a new one.
            if !shared.closed() {
                let _ = bus.call_no_reply(Message::call(DEST, &path, SESSION, "Close", vec![]));
                shared.mark_closed();
            }
        });
        match Eis::connect(fd, on_lost) {
            Ok(eis) => self.eis = Some(eis),
            Err(e) => {
                eprintln!("Input through EIS could not be set up: {e}");
                self.input_broken = Some(e);
            }
        }
    }

    /// Whether input goes through EIS.
    pub fn input_through_eis(&self) -> bool {
        self.eis.is_some()
    }

    /// Opens a session on one window that the user at the computer picks in the desktop's
    /// sharing dialog (ScreenCast source type WINDOW); the dialog is the only way to choose,
    /// so every open asks and nothing is remembered. The one stream follows the window's size
    /// and ends when the window closes.
    ///
    /// With `control` it is a RemoteDesktop session, so the pointer can be moved on the
    /// window's stream (GNOME: mutter maps the stream's coordinates into the window); without,
    /// a plain ScreenCast session that can only be watched (KDE Plasma starts no window
    /// streams in RemoteDesktop sessions).
    pub fn open_window(
        options: &Options,
        control: bool,
        events: impl Fn(Event) + Send + Sync + 'static,
        mut progress: impl FnMut(Progress) -> bool,
    ) -> Result<Session, Error> {
        let shared = Arc::new(Shared {
            responses: Mutex::new(HashMap::new()),
            session_path: Mutex::new(String::new()),
            closed: AtomicBool::new(false),
            opened: AtomicBool::new(false),
            events: Box::new(events),
            clip: ClipState::default(),
            bus: OnceLock::new(),
            captures: Mutex::new(Vec::new()),
        });
        let handler_state = Arc::clone(&shared);
        let bus = Bus::session(Box::new(move |m| handler_state.handle(m))).map_err(bus_error)?;
        let _ = shared.bus.set(bus.clone());
        let opened = Self::negotiate_window(&bus, &shared, options, control, &mut progress);
        if opened.is_err() {
            bus.close();
        }
        opened
    }

    fn negotiate_window(
        bus: &Bus,
        shared: &Arc<Shared>,
        options: &Options,
        control: bool,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Session, Error> {
        bus.daemon(
            "AddMatch",
            vec![Value::str(&format!("type='signal',sender='{DEST}'"))],
        )
        .map_err(bus_error)?;
        let sc_version = property(bus, SCREEN_CAST, "version")
            .map_err(|_| Error::PortalMissing("the portal has no ScreenCast interface".into()))?
            .as_u32()
            .unwrap_or(1);
        let source_types = property(bus, SCREEN_CAST, "AvailableSourceTypes")
            .ok()
            .and_then(|v| v.as_u32())
            .unwrap_or(SOURCE_MONITOR);
        if source_types & SOURCE_WINDOW == 0 {
            return Err(Error::PortalMissing(
                "the portal cannot share single windows on this desktop".into(),
            ));
        }
        let cursor_modes = property(bus, SCREEN_CAST, "AvailableCursorModes")
            .ok()
            .and_then(|v| v.as_u32())
            .unwrap_or(0);
        let cursor = if cursor_modes & CURSOR_METADATA != 0 {
            Some(CURSOR_METADATA)
        } else if cursor_modes & CURSOR_EMBEDDED != 0 {
            Some(CURSOR_EMBEDDED)
        } else {
            None
        };
        let iface = if control { REMOTE_DESKTOP } else { SCREEN_CAST };
        let results = request(
            bus,
            shared,
            iface,
            "CreateSession",
            vec![],
            vec![("session_handle_token", Value::str(&token("window")))],
            None,
            progress,
        )?;
        let path = results
            .get("session_handle")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Portal("CreateSession returned no session".into()))?
            .to_string();
        *lock(&shared.session_path) = path.clone();
        let session = Value::path(&path);
        let result = (|| {
            if control {
                request(
                    bus,
                    shared,
                    REMOTE_DESKTOP,
                    "SelectDevices",
                    vec![session.clone()],
                    vec![("types", Value::U32(DEVICE_KEYBOARD | DEVICE_POINTER))],
                    None,
                    progress,
                )?;
            }
            let mut sources = vec![
                ("types", Value::U32(SOURCE_WINDOW)),
                ("multiple", Value::Bool(false)),
            ];
            if let (Some(c), true) = (cursor, sc_version >= 2) {
                sources.push(("cursor_mode", Value::U32(c)));
            }
            request(
                bus,
                shared,
                SCREEN_CAST,
                "SelectSources",
                vec![session.clone()],
                sources,
                None,
                progress,
            )?;
            let results = request(
                bus,
                shared,
                iface,
                "Start",
                vec![session.clone(), Value::str("")],
                vec![],
                Some(options.approval_timeout),
                progress,
            )?;
            let devices = match control {
                true => results.get("devices").and_then(Value::as_u32).unwrap_or(0),
                false => 0,
            };
            let streams = window_streams(results.get("streams"));
            if streams.is_empty() {
                return Err(Error::Portal("no window was shared".into()));
            }
            Ok((devices, streams))
        })();
        let (devices, streams) = match result {
            Ok(r) => r,
            Err(e) => {
                let _ = bus.call_no_reply(Message::call(DEST, &path, SESSION, "Close", vec![]));
                return Err(e);
            }
        };
        let mut s = Session {
            bus: bus.clone(),
            shared: Arc::clone(shared),
            path,
            streams,
            persistent: false,
            restore_token: None,
            devices,
            cursor_meta: cursor == Some(CURSOR_METADATA),
            clipboard: false,
            typing: Mutex::new(()),
            last_input: Mutex::new(None),
            eis: None,
            input_broken: None,
            mapping_ids: HashMap::new(),
            finger_scroll: Mutex::new(None),
        };
        s.warm_up_input();
        s.probe_pixel_sizes();
        shared.opened.store(true, Ordering::SeqCst);
        if shared.closed() {
            return Err(Error::SessionClosed);
        }
        Ok(s)
    }

    /// The shared monitors (or, in a session of [`Session::open_window`], the one window).
    pub fn streams(&self) -> &[Stream] {
        &self.streams
    }

    /// Token to pass in [`Options::restore_token`] next time; save it after every open.
    pub fn restore_token(&self) -> Option<&str> {
        self.restore_token.as_deref()
    }

    /// Whether the desktop will remember the approval (portal with persistence support).
    pub fn persistent(&self) -> bool {
        self.persistent
    }

    /// Whether keyboard and pointer control were allowed.
    pub fn input_allowed(&self) -> bool {
        self.devices & (DEVICE_KEYBOARD | DEVICE_POINTER) != 0
    }

    /// Whether the cursor comes as metadata (else it is drawn into the frames).
    pub fn cursor_as_metadata(&self) -> bool {
        self.cursor_meta
    }

    /// Whether the desktop closed the session.
    pub fn is_closed(&self) -> bool {
        self.shared.closed()
    }

    pub(crate) fn check_open(&self) -> Result<(), Error> {
        if self.shared.closed() || self.bus.is_closed() || self.eis.as_ref().is_some_and(Eis::lost)
        {
            Err(Error::SessionClosed)
        } else {
            Ok(())
        }
    }

    pub(crate) fn stream(&self, id: u32) -> Result<&Stream, Error> {
        self.streams
            .iter()
            .find(|s| s.id == id)
            .ok_or(Error::UnknownStream(id))
    }

    /// Starts capturing a stream; see [`CaptureEvent`]. `sink` runs on PipeWire's thread.
    pub fn capture(
        &self,
        stream: u32,
        sink: impl FnMut(CaptureEvent) + Send + 'static,
    ) -> Result<Capture, Error> {
        self.check_open()?;
        self.stream(stream)?;
        let fd = self.open_pipewire()?;
        let capture = Capture::start(fd, stream, self.cursor_meta, Box::new(sink))?;
        let mut captures = lock(&self.shared.captures);
        captures.retain(|c| c.strong_count() > 0);
        captures.push(capture.handle());
        drop(captures);
        if self.shared.closed() {
            return Err(Error::SessionClosed);
        }
        Ok(capture)
    }

    /// As [`Session::capture`], also offering GPU buffers in the layouts of `offer` (see
    /// [`Capture::start_gpu`]).
    pub fn capture_gpu(
        &self,
        stream: u32,
        offer: crate::GpuOffer,
        sink: impl FnMut(CaptureEvent) + Send + 'static,
    ) -> Result<Capture, Error> {
        self.check_open()?;
        self.stream(stream)?;
        let fd = self.open_pipewire()?;
        let capture =
            Capture::start_gpu(fd, stream, self.cursor_meta, None, offer, Box::new(sink))?;
        let mut captures = lock(&self.shared.captures);
        captures.retain(|c| c.strong_count() > 0);
        captures.push(capture.handle());
        drop(captures);
        if self.shared.closed() {
            return Err(Error::SessionClosed);
        }
        Ok(capture)
    }

    fn open_pipewire(&self) -> Result<std::os::fd::OwnedFd, Error> {
        let reply = self
            .bus
            .call(
                Message::call(
                    DEST,
                    PATH,
                    SCREEN_CAST,
                    "OpenPipeWireRemote",
                    vec![
                        Value::path(&self.path),
                        Value::dict(Vec::<(String, Value)>::new()),
                    ],
                ),
                CALL_TIMEOUT,
            )
            .map_err(bus_error)?;
        reply
            .fd(0)
            .ok_or_else(|| Error::Portal("OpenPipeWireRemote returned no connection".into()))
    }

    /// Learns each stream's pixel size by briefly connecting to it. On failure the logical
    /// size stays, and frames carry the real size anyway.
    fn probe_pixel_sizes(&mut self) {
        let ids: Vec<u32> = self.streams.iter().map(|s| s.id).collect();
        for id in ids {
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            let Ok(fd) = self.open_pipewire() else {
                return;
            };
            let sink = move |e: CaptureEvent| {
                if let CaptureEvent::Resized { width, height, .. } = e {
                    let _ = lock(&tx).send((width, height));
                }
            };
            let Ok(capture) = Capture::start(fd, id, self.cursor_meta, Box::new(sink)) else {
                return;
            };
            let size = rx.recv_timeout(Duration::from_secs(3)).ok();
            drop(capture);
            if let (Some((w, h)), Some(s)) = (size, self.streams.iter_mut().find(|s| s.id == id)) {
                s.pixel_width = w;
                s.pixel_height = h;
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The portal answers input calls before the compositor has applied them, and closing
        // right away makes mutter drop the last events.
        if let Some(at) = *lock(&self.last_input) {
            let left = INPUT_DRAIN.saturating_sub(at.elapsed());
            std::thread::sleep(left);
        }
        if let Some(eis) = &self.eis {
            eis.close();
        }
        if !self.shared.closed() {
            let _ =
                self.bus
                    .call_no_reply(Message::call(DEST, &self.path, SESSION, "Close", vec![]));
        }
        self.bus.close();
    }
}

/// Reads a portal property.
fn property(bus: &Bus, iface: &str, name: &str) -> Result<Value, BusError> {
    let reply = bus.call(
        Message::call(
            DEST,
            PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![Value::str(iface), Value::str(name)],
        ),
        CALL_TIMEOUT,
    )?;
    reply
        .arg(0)
        .map(|v| v.inner().clone())
        .ok_or_else(|| BusError::Protocol("empty property reply".into()))
}

/// The object path a request with this token will have.
fn request_path(bus: &Bus, token: &str) -> String {
    let sender = bus.unique_name().trim_start_matches(':').replace('.', "_");
    format!("{PATH}/request/{sender}/{token}")
}

/// Calls a portal method that answers through a Request object, and waits for the response.
/// With `timeout`, the wait may be a question to the user: `progress` hears about it.
#[allow(clippy::too_many_arguments)]
fn request(
    bus: &Bus,
    shared: &Shared,
    iface: &str,
    method: &str,
    mut args: Vec<Value>,
    mut options: Vec<(&str, Value)>,
    timeout: Option<Duration>,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Value, Error> {
    let token = token("req");
    let expected = request_path(bus, &token);
    let (tx, rx) = mpsc::channel();
    lock(&shared.responses).insert(expected.clone(), tx.clone());
    options.push(("handle_token", Value::str(&token)));
    args.push(Value::dict(options));
    let reply = bus.call(Message::call(DEST, PATH, iface, method, args), CALL_TIMEOUT);
    let handle = match reply {
        Ok(r) => r
            .arg(0)
            .and_then(Value::as_str)
            .unwrap_or(&expected)
            .to_string(),
        Err(e) => {
            lock(&shared.responses).remove(&expected);
            return Err(bus_error(e));
        }
    };
    if handle != expected {
        // Old portals choose their own path; the response cannot have come yet in practice.
        let mut responses = lock(&shared.responses);
        responses.remove(&expected);
        responses.insert(handle.clone(), tx);
    } else {
        drop(tx);
    }
    let started = Instant::now();
    let limit = timeout.unwrap_or(CALL_TIMEOUT);
    let give_up = |why: Error| {
        lock(&shared.responses).remove(&handle);
        let _ = bus.call_no_reply(Message::call(DEST, &handle, REQUEST, "Close", vec![]));
        Err(why)
    };
    loop {
        match rx.recv_timeout(POLL) {
            Ok((0, results)) => return Ok(results),
            Ok((1, _)) => return Err(Error::Denied),
            Ok((_, _)) if method == "Start" => {
                return Err(Error::Portal(
                    "the desktop could not start screen sharing (its screen capture failed; on \
                     KDE Plasma this needs OpenGL compositing)"
                        .into(),
                ))
            }
            Ok((code, _)) => {
                return Err(Error::Portal(format!(
                    "{method} was ended by the desktop (response {code})"
                )))
            }
            Err(RecvTimeoutError::Disconnected) => return Err(Error::SessionClosed),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let waited = started.elapsed();
        if timeout.is_some() && waited >= DIALOG_HINT_AFTER {
            let seconds = waited.as_secs() as u32;
            if !progress(Progress::WaitingForApproval { seconds }) {
                return give_up(Error::NotApproved);
            }
        }
        if waited >= limit {
            return give_up(if timeout.is_some() {
                Error::NotApproved
            } else {
                Error::Portal(format!("{method} got no answer"))
            });
        }
    }
}

/// Parses the `streams` result of Start: `a(ua{sv})`.
fn parse_streams(v: Option<&Value>) -> Vec<Stream> {
    let mut out = Vec::new();
    for item in v.and_then(Value::as_array).unwrap_or_default() {
        let Some([node, props]) = item.as_struct() else {
            continue;
        };
        let Some(id) = node.as_u32() else {
            continue;
        };
        let pair = |key: &str| {
            props
                .get(key)
                .and_then(Value::as_struct)
                .and_then(|f| Some((f.first()?.as_i32()?, f.get(1)?.as_i32()?)))
        };
        let (x, y) = pair("position").unwrap_or((0, 0));
        let (w, h) = pair("size").unwrap_or((0, 0));
        let (w, h) = (w.max(0) as u32, h.max(0) as u32);
        out.push(Stream {
            id,
            name: format!("Screen {}", out.len() + 1),
            x,
            y,
            width: w,
            height: h,
            pixel_width: w,
            pixel_height: h,
        });
    }
    out
}

/// The `mapping_id` of each stream of a Start result that has one.
fn mapping_ids(v: Option<&Value>) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for item in v.and_then(Value::as_array).unwrap_or_default() {
        let Some([node, props]) = item.as_struct() else {
            continue;
        };
        let id = node.as_u32();
        let mapping = props.get("mapping_id").and_then(Value::as_str);
        if let (Some(id), Some(m)) = (id, mapping) {
            out.insert(id, m.to_string());
        }
    }
    out
}

/// Whether to move input to EIS: on GNOME, whose Notify methods can neither tell Caps Lock
/// nor type keysyms missing from the layout. KDE Plasma's Notify methods do both (KWin types
/// any keysym, and its key states are readable), so it keeps them. `POLTER_PORTAL_EIS=0`
/// keeps the Notify methods everywhere.
fn eis_wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| {
            let has = |name: &str| d.split(':').any(|p| p.eq_ignore_ascii_case(name));
            has("gnome") && !has("kde")
        });
        gnome && std::env::var("POLTER_PORTAL_EIS").as_deref() != Ok("0") && ei::keymaps_available()
    })
}

/// The window streams of a Start result: those whose `source_type` says window, or that say
/// nothing. Their logical size is [`WINDOW_REACH`]; the pixel size is a first guess (GNOME
/// gives the monitor's size here) that the pictures correct.
fn window_streams(v: Option<&Value>) -> Vec<Stream> {
    let types: Vec<Option<u32>> = v
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let [_, props] = item.as_struct()? else {
                return None;
            };
            props.get("source_type").and_then(Value::as_u32)
        })
        .collect();
    parse_streams(v)
        .into_iter()
        .zip(types)
        .filter(|(_, kind)| kind.is_none_or(|k| k == SOURCE_WINDOW))
        .enumerate()
        .map(|(n, (s, _))| Stream {
            name: format!("Window {}", n + 1),
            x: 0,
            y: 0,
            width: WINDOW_REACH,
            height: WINDOW_REACH,
            ..s
        })
        .collect()
}

/// Whether the desktop's portal can share single windows (ScreenCast `AvailableSourceTypes`
/// has WINDOW). Asks the portal without opening a session.
pub(crate) fn window_sources_offered() -> bool {
    let Ok(bus) = Bus::session(Box::new(|_| {})) else {
        return false;
    };
    let offered = property(&bus, SCREEN_CAST, "AvailableSourceTypes")
        .ok()
        .and_then(|v| v.as_u32())
        .is_some_and(|types| types & SOURCE_WINDOW != 0);
    bus.close();
    offered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_window_streams_count_for_a_window_session() {
        let item = |node: u32, kind: Option<u32>| {
            let mut props = vec![(
                "size".to_string(),
                Value::Struct(vec![Value::I32(1920), Value::I32(1080)]),
            )];
            if let Some(kind) = kind {
                props.push(("source_type".to_string(), Value::U32(kind)));
            }
            Value::Struct(vec![Value::U32(node), Value::dict(props)])
        };
        let v = Value::Array(
            "(ua{sv})".into(),
            vec![item(45, Some(1)), item(46, Some(2)), item(47, None)],
        );
        let s = window_streams(Some(&v));
        assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![46, 47]);
        assert_eq!((s[0].width, s[0].pixel_width), (WINDOW_REACH, 1920));
        assert_eq!(s[1].name, "Window 2");
        assert!(window_streams(None).is_empty());
    }

    #[test]
    fn streams_parse_with_missing_fields() {
        let v = Value::Array(
            "(ua{sv})".into(),
            vec![
                Value::Struct(vec![
                    Value::U32(44),
                    Value::dict([
                        (
                            "position",
                            Value::Struct(vec![Value::I32(1920), Value::I32(0)]),
                        ),
                        (
                            "size",
                            Value::Struct(vec![Value::I32(1280), Value::I32(720)]),
                        ),
                        ("source_type", Value::U32(1)),
                    ]),
                ]),
                Value::Struct(vec![
                    Value::U32(45),
                    Value::dict(Vec::<(String, Value)>::new()),
                ]),
            ],
        );
        let s = parse_streams(Some(&v));
        assert_eq!(s.len(), 2);
        assert_eq!(
            (s[0].id, s[0].x, s[0].width, s[0].height),
            (44, 1920, 1280, 720)
        );
        assert_eq!(s[1].name, "Screen 2");
        assert_eq!(s[1].width, 0);
        assert!(parse_streams(None).is_empty());
    }
}
