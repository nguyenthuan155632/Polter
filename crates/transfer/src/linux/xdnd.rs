//! An XDND (version 5) drag source on X11: drops files into the window under a point without
//! a held mouse button. A hidden window owns `XdndSelection` and offers `text/uri-list`; the
//! target is the `XdndAware` window under the point (or its `XdndProxy`), which hears
//! `XdndEnter`, `XdndPosition` and `XdndDrop` and answers with `XdndStatus` and
//! `XdndFinished`. Every wait is bounded.

use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window, WindowClass,
    SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::NONE;

use super::backend::wait_readable;
use super::files::uri_list;
use crate::cancel::CancelToken;
use crate::drag::{judge_live_drag, DragLayout, DropVerdict, RunReport, SettledCallback};
use crate::geometry::{CGPoint, CGRect, CGSize};

/// The protocol version this source speaks.
pub(crate) const XDND_VERSION: u32 = 5;
/// The oldest target version this source talks to.
const OLDEST_VERSION: u32 = 3;
/// Pause before asking a refusing target again. File managers (libfm) refuse until they have
/// looked at the files, which takes a few hundred milliseconds.
const RETRY_PAUSE: Duration = Duration::from_millis(50);
/// Longest time a refusing target gets to change its mind.
const DECIDE_TIME: Duration = Duration::from_secs(1);
/// Longest single wait, so a cancel is noticed quickly.
const WAIT_SLICE: Duration = Duration::from_millis(50);
/// How long a target that has the drop but has not finished keeps the source alive.
const LINGER: Duration = Duration::from_secs(30);
/// Deepest window tree searched for the target.
const MAX_DEPTH: usize = 64;

fn err(e: impl std::fmt::Display) -> String {
    format!("X11 drag: {e}")
}

/// A message the source sends to the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// Starts the drag over the target.
    Enter,
    /// The pointer is at the drop point.
    Position,
    /// The drag left without dropping.
    Leave,
    /// The files are dropped.
    Drop,
}

/// A message the target sends back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Whether the target would take a drop at the last position.
    Status { accept: bool },
    /// The target is done with the drop; whether it took the files.
    Finished { accepted: bool },
}

/// The five data words of `XdndEnter` offering `types` (the first three; more are listed in
/// `XdndTypeList`).
pub(crate) fn enter_data(source: Window, version: u32, types: &[Atom]) -> [u32; 5] {
    let more = u32::from(types.len() > 3);
    let kind = |i: usize| types.get(i).copied().unwrap_or(NONE);
    [source, (version << 24) | more, kind(0), kind(1), kind(2)]
}

/// The five data words of `XdndPosition` at root `(x, y)`.
pub(crate) fn position_data(
    source: Window,
    x: i16,
    y: i16,
    time: Timestamp,
    action: Atom,
) -> [u32; 5] {
    let packed = (u32::from(x as u16) << 16) | u32::from(y as u16);
    [source, 0, packed, time, action]
}

/// The five data words of `XdndDrop`.
pub(crate) fn drop_data(source: Window, time: Timestamp) -> [u32; 5] {
    [source, 0, time, 0, 0]
}

/// The five data words of `XdndLeave`.
pub(crate) fn leave_data(source: Window) -> [u32; 5] {
    [source, 0, 0, 0, 0]
}

/// Whether an `XdndStatus` accepts the drop.
pub(crate) fn status_accepts(data: [u32; 5]) -> bool {
    data[1] & 1 != 0
}

/// Whether an `XdndFinished` from a target of `version` reports the drop as taken. Before
/// version 5 the message carries no answer, so finishing counts as taking it.
pub(crate) fn finished_accepts(data: [u32; 5], version: u32) -> bool {
    version < 5 || data[1] & 1 != 0
}

/// The version both sides speak, `None` when the target is too old.
pub(crate) fn agreed_version(target: u32) -> Option<u32> {
    (target >= OLDEST_VERSION).then(|| target.min(XDND_VERSION))
}

/// A root coordinate as the 16-bit value the protocol carries.
fn coordinate(value: f64) -> i16 {
    value
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// The wire under a drag: sends messages and waits for replies, serving the target's data
/// requests meanwhile.
pub(crate) trait XdndPeer {
    /// Sends one message; `false` when it could not.
    fn send(&mut self, message: Message) -> bool;
    /// The next reply before `deadline`, `None` when there is none yet.
    fn wait(&mut self, deadline: Instant) -> Option<Reply>;
}

/// Bounds of one drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// How long the target has to answer each position.
    pub(crate) status: Duration,
    /// How long a target that refuses is asked again.
    pub(crate) decide: Duration,
    /// How long the target has to finish after the drop.
    pub(crate) finish: Duration,
}

/// How a drag ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionEnd {
    /// The verdict before accounting for a drop still in progress.
    pub(crate) played: DropVerdict,
    /// `XdndDrop` was sent (or may have been).
    pub(crate) dropped: bool,
    /// The target sent `XdndFinished`.
    pub(crate) finished: bool,
}

impl SessionEnd {
    fn new(played: DropVerdict, dropped: bool, finished: bool) -> Self {
        Self {
            played,
            dropped,
            finished,
        }
    }

    /// The verdict for the caller: a drop the target has not finished is indeterminate unless
    /// the caller cancelled, as on macOS.
    pub(crate) fn verdict(&self) -> DropVerdict {
        judge_live_drag(self.played, self.dropped, self.finished)
    }
}

/// Waits for a reply until `deadline`, in short slices; `Err` when cancelled.
fn next_reply(
    peer: &mut dyn XdndPeer,
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<Option<Reply>, ()> {
    loop {
        if cancel.is_cancelled() {
            return Err(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        if let Some(reply) = peer.wait(deadline.min(now + WAIT_SLICE)) {
            return Ok(Some(reply));
        }
    }
}

/// Plays one drag: enter, positions until the target accepts, then drop and wait for the
/// target to finish. A target that keeps refusing or never answers gets `XdndLeave`.
pub(crate) fn run_session(
    peer: &mut dyn XdndPeer,
    limits: Limits,
    cancel: &CancelToken,
) -> SessionEnd {
    if cancel.is_cancelled() {
        return SessionEnd::new(DropVerdict::Cancelled, false, false);
    }
    if !peer.send(Message::Enter) {
        return SessionEnd::new(DropVerdict::Rejected, false, false);
    }
    let leave = |peer: &mut dyn XdndPeer, verdict| {
        peer.send(Message::Leave);
        SessionEnd::new(verdict, false, false)
    };

    let refuse_until = Instant::now() + limits.decide;
    let mut first = true;
    loop {
        if !first && cancel.sleep(RETRY_PAUSE).is_err() {
            return leave(peer, DropVerdict::Cancelled);
        }
        first = false;
        if !peer.send(Message::Position) {
            return leave(peer, DropVerdict::Rejected);
        }
        let deadline = Instant::now() + limits.status;
        let answer = loop {
            match next_reply(peer, deadline, cancel) {
                Err(()) => return leave(peer, DropVerdict::Cancelled),
                Ok(Some(Reply::Status { accept })) => break Some(accept),
                // A finish before any drop is stale; keep waiting for the status.
                Ok(Some(Reply::Finished { .. })) => continue,
                Ok(None) => break None,
            }
        };
        match answer {
            Some(true) => break,
            Some(false) if Instant::now() < refuse_until => continue,
            // A target that does not answer at all is not asked again.
            Some(false) | None => return leave(peer, DropVerdict::Rejected),
        }
    }
    if cancel.is_cancelled() {
        return leave(peer, DropVerdict::Cancelled);
    }

    if !peer.send(Message::Drop) {
        // The message may have left before the connection failed.
        return SessionEnd::new(DropVerdict::Indeterminate, true, false);
    }
    let deadline = Instant::now() + limits.finish;
    loop {
        match next_reply(peer, deadline, cancel) {
            Err(()) => return SessionEnd::new(DropVerdict::Cancelled, true, false),
            Ok(Some(Reply::Finished { accepted })) => {
                let verdict = if accepted {
                    DropVerdict::Dropped
                } else {
                    DropVerdict::Rejected
                };
                return SessionEnd::new(verdict, true, true);
            }
            Ok(Some(Reply::Status { .. })) => continue,
            Ok(None) => return SessionEnd::new(DropVerdict::Indeterminate, true, false),
        }
    }
}

struct Atoms {
    aware: Atom,
    proxy: Atom,
    enter: Atom,
    position: Atom,
    status: Atom,
    leave: Atom,
    drop: Atom,
    finished: Atom,
    selection: Atom,
    type_list: Atom,
    action_copy: Atom,
    uri_list: Atom,
    targets: Atom,
    stamp: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let names = [
            "XdndAware",
            "XdndProxy",
            "XdndEnter",
            "XdndPosition",
            "XdndStatus",
            "XdndLeave",
            "XdndDrop",
            "XdndFinished",
            "XdndSelection",
            "XdndTypeList",
            "XdndActionCopy",
            "text/uri-list",
            "TARGETS",
            "POLTER_STAMP",
        ];
        let cookies = names
            .iter()
            .map(|n| conn.intern_atom(false, n.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        let mut atoms = Vec::with_capacity(names.len());
        for cookie in cookies {
            atoms.push(cookie.reply().map_err(err)?.atom);
        }
        Ok(Self {
            aware: atoms[0],
            proxy: atoms[1],
            enter: atoms[2],
            position: atoms[3],
            status: atoms[4],
            leave: atoms[5],
            drop: atoms[6],
            finished: atoms[7],
            selection: atoms[8],
            type_list: atoms[9],
            action_copy: atoms[10],
            uri_list: atoms[11],
            targets: atoms[12],
            stamp: atoms[13],
        })
    }
}

/// The window a drag talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The `XdndAware` window under the point, named in every message.
    pub(crate) window: Window,
    /// Where messages go: the window, or its proxy.
    pub(crate) deliver_to: Window,
    /// The version both sides speak.
    pub(crate) version: u32,
}

/// One 32-bit value of a window property of `kind`, `None` when it is missing.
fn property32(conn: &RustConnection, window: Window, name: Atom, kind: Atom) -> Option<u32> {
    let reply = conn
        .get_property(false, window, name, kind, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let value = reply.value32()?.next();
    value
}

/// The window that takes the messages for `window`: its valid `XdndProxy`, else itself.
fn proxy_of(conn: &RustConnection, atoms: &Atoms, window: Window) -> Window {
    let kind = AtomEnum::WINDOW.into();
    match property32(conn, window, atoms.proxy, kind) {
        // A proxy is valid only when it names itself as its own proxy.
        Some(proxy)
            if proxy != NONE && property32(conn, proxy, atoms.proxy, kind) == Some(proxy) =>
        {
            proxy
        }
        _ => window,
    }
}

/// The `XdndAware` window at root `(x, y)`, descending from the top-level window there;
/// `None` when no window there takes drops.
fn find_target(
    conn: &RustConnection,
    atoms: &Atoms,
    root: Window,
    x: i16,
    y: i16,
) -> Option<Target> {
    let mut window = root;
    for _ in 0..MAX_DEPTH {
        let child = conn
            .translate_coordinates(root, window, x, y)
            .ok()?
            .reply()
            .ok()?
            .child;
        if child == NONE {
            return None;
        }
        window = child;
        let deliver_to = proxy_of(conn, atoms, window);
        if let Some(version) = property32(conn, deliver_to, atoms.aware, AtomEnum::ATOM.into()) {
            return Some(Target {
                window,
                deliver_to,
                version: agreed_version(version)?,
            });
        }
    }
    None
}

/// The live drag source: a connection, a hidden window that owns `XdndSelection`, the
/// target, and the file list it serves.
struct Source {
    conn: RustConnection,
    atoms: Atoms,
    window: Window,
    root: Window,
    since: Timestamp,
    target: Option<Target>,
    point: (i16, i16),
    data: Vec<u8>,
}

impl Source {
    fn open(display: Option<&str>, files: &[PathBuf]) -> Result<Self, String> {
        let (conn, screen_num) = x11rb::connect(display).map_err(err)?;
        let root = conn.setup().roots[screen_num].root;
        let atoms = Atoms::intern(&conn)?;
        let window = conn.generate_id().map_err(err)?;
        conn.create_window(
            0,
            window,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(err)?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.aware,
            AtomEnum::ATOM,
            &[XDND_VERSION],
        )
        .map_err(err)?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.type_list,
            AtomEnum::ATOM,
            &[atoms.uri_list],
        )
        .map_err(err)?;
        let mut source = Self {
            conn,
            atoms,
            window,
            root,
            since: x11rb::CURRENT_TIME,
            target: None,
            point: (0, 0),
            data: uri_list(files).into_bytes(),
        };
        source.since = source.now_stamp()?;
        source
            .conn
            .set_selection_owner(window, source.atoms.selection, source.since)
            .map_err(err)?;
        let owner = source
            .conn
            .get_selection_owner(source.atoms.selection)
            .map_err(err)?
            .reply()
            .map_err(err)?
            .owner;
        if owner != window {
            return Err(err("could not own the drag selection"));
        }
        Ok(source)
    }

    /// A server timestamp, from a property change on our window.
    fn now_stamp(&mut self) -> Result<Timestamp, String> {
        let (window, stamp) = (self.window, self.atoms.stamp);
        self.conn
            .change_property8(PropMode::APPEND, window, stamp, AtomEnum::STRING, &[])
            .map_err(err)?;
        self.conn.flush().map_err(err)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let xfd = self.conn.stream().as_raw_fd();
        loop {
            while let Some(event) = self.conn.poll_for_event().map_err(err)? {
                if let Event::PropertyNotify(p) = event {
                    if p.window == window && p.atom == stamp {
                        return Ok(p.time);
                    }
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(x11rb::CURRENT_TIME);
            }
            wait_readable(&[xfd], (deadline - now).as_millis().clamp(1, 1000) as i32);
        }
    }

    fn aim(&mut self, x: i16, y: i16) -> Option<Target> {
        self.point = (x, y);
        self.target = find_target(&self.conn, &self.atoms, self.root, x, y);
        self.target
    }

    fn reply_to(&self, request: &SelectionRequestEvent, property: Atom) {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        let _ = self
            .conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, event);
        let _ = self.conn.flush();
    }

    /// Answers a request for the drag data: `TARGETS` or the uri list.
    fn serve(&self, request: &SelectionRequestEvent) {
        if request.selection != self.atoms.selection || request.owner != self.window {
            return self.reply_to(request, NONE);
        }
        // Obsolete clients leave the property empty and mean the target.
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let done = if request.target == self.atoms.targets {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &[self.atoms.targets, self.atoms.uri_list],
                )
                .is_ok()
        } else if request.target == self.atoms.uri_list
            && self.data.len() + 64 <= self.conn.maximum_request_bytes()
        {
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    self.atoms.uri_list,
                    &self.data,
                )
                .is_ok()
        } else {
            false
        };
        self.reply_to(request, if done { property } else { NONE });
    }

    /// A reply in a client message to our window, or `None` for anything else.
    fn reply_in(&self, event: &ClientMessageEvent) -> Option<Reply> {
        if event.window != self.window || event.format != 32 {
            return None;
        }
        let data = event.data.as_data32();
        let version = self.target.map_or(XDND_VERSION, |t| t.version);
        if event.type_ == self.atoms.status {
            Some(Reply::Status {
                accept: status_accepts(data),
            })
        } else if event.type_ == self.atoms.finished {
            Some(Reply::Finished {
                accepted: finished_accepts(data, version),
            })
        } else {
            None
        }
    }

    /// Leaves the drag selection and removes the window. Ends with a round trip: messages
    /// still unread by the server when the connection closes can be lost.
    fn close(&self) {
        let _ = self
            .conn
            .set_selection_owner(NONE, self.atoms.selection, self.since);
        let _ = self.conn.destroy_window(self.window);
        if let Ok(cookie) = self.conn.get_input_focus() {
            let _ = cookie.reply();
        }
    }
}

impl XdndPeer for Source {
    fn send(&mut self, message: Message) -> bool {
        let Some(target) = self.target else {
            return false;
        };
        let (kind, data) = match message {
            Message::Enter => (
                self.atoms.enter,
                enter_data(self.window, target.version, &[self.atoms.uri_list]),
            ),
            Message::Position => (
                self.atoms.position,
                position_data(
                    self.window,
                    self.point.0,
                    self.point.1,
                    self.since,
                    self.atoms.action_copy,
                ),
            ),
            Message::Leave => (self.atoms.leave, leave_data(self.window)),
            Message::Drop => (self.atoms.drop, drop_data(self.window, self.since)),
        };
        let event = ClientMessageEvent::new(32, target.window, kind, data);
        self.conn
            .send_event(false, target.deliver_to, EventMask::NO_EVENT, event)
            .is_ok()
            && self.conn.flush().is_ok()
    }

    fn wait(&mut self, deadline: Instant) -> Option<Reply> {
        let xfd = self.conn.stream().as_raw_fd();
        loop {
            loop {
                let event = match self.conn.poll_for_event() {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(_) => {
                        // The connection is gone; nothing more will come.
                        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                        return None;
                    }
                };
                match event {
                    Event::SelectionRequest(request) => self.serve(&request),
                    Event::ClientMessage(message) => {
                        if let Some(reply) = self.reply_in(&message) {
                            return Some(reply);
                        }
                    }
                    _ => {}
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let _ = self.conn.flush();
            wait_readable(&[xfd], (deadline - now).as_millis().clamp(1, 1000) as i32);
        }
    }
}

/// Whether the desktop is an X11 session, where this source works.
pub(crate) fn available() -> bool {
    polter_desktop::detect() == polter_desktop::Desktop::X11
}

/// The global bounds of X11 output `display_id`, empty when there is no such output.
pub(crate) fn screen_rect(display_id: u32) -> CGRect {
    let outputs = polter_desktop::outputs_of(&polter_desktop::Desktop::X11).unwrap_or_default();
    outputs
        .iter()
        .find(|o| o.id == display_id)
        .map_or(CGRect::ZERO, |o| {
            CGRect::new(
                CGPoint::new(f64::from(o.x), f64::from(o.y)),
                CGSize::new(f64::from(o.width), f64::from(o.height)),
            )
        })
}

/// Whether a source still serving a drop has stopped, and who to tell when it does.
#[derive(Default)]
struct Settle {
    done: bool,
    then: Option<SettledCallback>,
}

/// Drops `files` into the window at `geometry.dest_quartz` (root coordinates). Waits at most
/// `limit_secs` for each answer; a drop the target has not finished keeps serving its data
/// on a thread until it does (or [`LINGER`] passes), holding the drag slot meanwhile.
pub(crate) fn drag_files(
    files: &[PathBuf],
    geometry: &DragLayout,
    limit_secs: f64,
    cancel: &CancelToken,
) -> RunReport {
    drag_files_on(None, files, geometry, limit_secs, cancel)
}

/// [`drag_files`] on X display `display` (`None` for `DISPLAY`).
fn drag_files_on(
    display: Option<&str>,
    files: &[PathBuf],
    geometry: &DragLayout,
    limit_secs: f64,
    cancel: &CancelToken,
) -> RunReport {
    if cancel.is_cancelled() {
        return RunReport::new(DropVerdict::Cancelled);
    }
    if files.is_empty() {
        return RunReport::new(DropVerdict::Rejected);
    }
    let Ok(mut source) = Source::open(display, files) else {
        return RunReport::new(DropVerdict::Rejected);
    };
    let (x, y) = (
        coordinate(geometry.dest_quartz.x),
        coordinate(geometry.dest_quartz.y),
    );
    if source.aim(x, y).is_none() {
        source.close();
        return RunReport::new(DropVerdict::Rejected);
    }
    let wait = Duration::from_secs_f64(limit_secs.clamp(0.1, 30.0));
    let limits = Limits {
        status: wait,
        decide: wait.min(DECIDE_TIME),
        finish: wait,
    };
    let end = run_session(&mut source, limits, cancel);
    let verdict = end.verdict();
    if !end.dropped || end.finished {
        source.close();
        return RunReport::new(verdict);
    }

    // The target has the drop but has not finished: keep serving it.
    let settle = Arc::new(Mutex::new(Settle::default()));
    let worker = settle.clone();
    let spawned = std::thread::Builder::new()
        .name("xdnd-linger".into())
        .spawn(move || {
            let deadline = Instant::now() + LINGER;
            while Instant::now() < deadline {
                if let Some(Reply::Finished { .. }) = source.wait(deadline) {
                    break;
                }
            }
            source.close();
            let then = {
                let mut s = worker.lock().unwrap_or_else(|e| e.into_inner());
                s.done = true;
                s.then.take()
            };
            if let Some(then) = then {
                then();
            }
        });
    if spawned.is_err() {
        return RunReport::new(verdict);
    }
    RunReport::with_settle(
        verdict,
        Box::new(move |on_settled| {
            let mut s = settle.lock().unwrap_or_else(|e| e.into_inner());
            if s.done {
                drop(s);
                on_settled();
            } else {
                s.then = Some(on_settled);
            }
        }),
    )
}

#[cfg(test)]
#[path = "xdnd_tests.rs"]
mod tests;
