//! The windows of an X11 session, as window sharing needs them, through an EWMH window
//! manager: its client list and stacking order, `_NET_WM_STATE`, desktops, the work area,
//! `_NET_MOVERESIZE_WINDOW` and `_NET_ACTIVE_WINDOW`.
//!
//! A window is the client window the manager lists (its XID). Its frame is the client's own
//! area in root coordinates, without the manager's title bar and borders, and without the
//! invisible shadow a client-side decorated (GTK) window keeps around itself and names in
//! `_GTK_FRAME_EXTENTS`: one point is one pixel, and the capture and the input map that
//! rectangle.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use polter_desktop::Output;
use x11rb::connection::Connection;
use x11rb::cookie::Cookie;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
    GetPropertyReply, MapState, PropMode, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::window::{Rect, WindowInfo, WindowSystem, SMALLEST_LISTED};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        UTF8_STRING,
        WM_STATE,
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_ACTIVE_WINDOW,
        _NET_CURRENT_DESKTOP,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_WORKAREA,
        _NET_MOVERESIZE_WINDOW,
        _NET_FRAME_EXTENTS,
        _GTK_FRAME_EXTENTS,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_DESKTOP,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_SHADED,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_ABOVE,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_COMBO,
        _NET_WM_WINDOW_TYPE_DND,
        _POLTER_TIME,
    }
}

/// `_NET_WM_DESKTOP` of a window shown on every desktop.
const STICKY: u32 = 0xFFFF_FFFF;
/// ICCCM `WM_STATE` of a minimised window.
const ICONIC_STATE: u32 = 3;
/// Source indication of the requests sent: a pager, which window managers always obey.
const SOURCE_PAGER: u32 = 2;
/// `_NET_WM_STATE` client message action that removes a state.
const STATE_REMOVE: u32 = 0;
/// Longest wait for the window manager to carry out a move, resize or un-maximise.
const SETTLE_LIMIT: Duration = Duration::from_millis(600);
/// Wait between two readings of a window that is being moved.
const SETTLE_PAUSE: Duration = Duration::from_millis(15);
/// Longest wait for the server time.
const TIME_LIMIT: Duration = Duration::from_millis(200);
/// How long a reading of the outputs stays good.
const OUTPUTS_FOR: Duration = Duration::from_secs(2);
/// Longest property read, in 32-bit units.
const PROPERTY_LIMIT: u32 = 1 << 16;
/// Steps followed along `WM_TRANSIENT_FOR`.
const TRANSIENT_DEPTH: usize = 8;

/// What kind of window a client is, as far as sharing goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An app's main window.
    Normal,
    /// A dialog, toolbar or utility window: never listed, but it can be in front.
    Dialog,
    /// A dock, the desktop, a menu, a tooltip or a notification: never in the way.
    Other,
}

/// One client window as read from the server.
#[derive(Debug, Clone)]
struct Probe {
    id: Window,
    viewable: bool,
    frame: Rect,
    states: Vec<Atom>,
    desktop: Option<u32>,
    kind: Kind,
    pid: i32,
    iconic: bool,
    /// `WM_CLASS`: instance and class.
    class: (String, String),
    /// Title; private, never logged. Empty unless asked for.
    title: String,
}

impl Probe {
    fn has(&self, state: Atom) -> bool {
        self.states.contains(&state)
    }
}

/// The window system of an X11 session with an EWMH window manager.
pub(crate) struct X11Windows {
    conn: RustConnection,
    screen: usize,
    root: Window,
    atoms: Atoms,
    /// An unmapped window of this process, whose property changes give the server time.
    clock: Window,
    /// One reader of the server time at once (its answer is an event).
    time_lock: Mutex<()>,
    outputs: Mutex<Option<(Instant, Vec<Output>)>>,
    own_pid: i32,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Text of a `WM_NAME`-like property: Latin-1 when typed `STRING`, else UTF-8.
fn decode_text(bytes: &[u8], latin1: bool) -> String {
    let bytes = bytes.split(|&b| b == 0).next().unwrap_or_default();
    if latin1 {
        bytes.iter().map(|&b| char::from(b)).collect()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `WM_CLASS`: the instance and the class, NUL separated.
fn decode_class(bytes: &[u8]) -> (String, String) {
    let mut parts = bytes
        .split(|&b| b == 0)
        .map(|part| decode_text(part, true).trim().to_string());
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().unwrap_or_default();
    (instance, class)
}

fn output_rect(output: &Output) -> Rect {
    Rect::new(
        f64::from(output.x),
        f64::from(output.y),
        f64::from(output.width),
        f64::from(output.height),
    )
}

fn intersection(a: &Rect, b: &Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    (right > x && bottom > y).then(|| Rect::new(x, y, right - x, bottom - y))
}

/// The output holding most of `frame`; the primary one (else the first) when none does.
fn display_of(frame: &Rect, outputs: &[Output]) -> u32 {
    let overlap =
        |o: &Output| intersection(frame, &output_rect(o)).map_or(0.0, |r| r.width * r.height);
    outputs
        .iter()
        .map(|o| (o, overlap(o)))
        .filter(|(_, area)| *area > 0.0)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(o, _)| o)
        .or_else(|| outputs.iter().find(|o| o.primary))
        .or_else(|| outputs.first())
        .map_or(0, |o| o.id)
}

/// A window on desktop `desktop` is shown while `current` is.
fn on_desktop(desktop: Option<u32>, current: Option<u32>) -> bool {
    match (desktop, current) {
        (Some(desktop), Some(current)) => desktop == STICKY || desktop == current,
        _ => true,
    }
}

/// The part of a client area `area` a person sees: all of it less the shadow `extents`
/// (left, right, top, bottom from `_GTK_FRAME_EXTENTS`), or all of it when the extents are not
/// four values or would leave nothing. The capture leaves out the same part.
fn shown_part(area: Rect, extents: &[u32]) -> Rect {
    let &[left, right, top, bottom] = extents else {
        return area;
    };
    let [left, right, top, bottom] = [left, right, top, bottom].map(f64::from);
    let (width, height) = (area.width - left - right, area.height - top - bottom);
    if width < 1.0 || height < 1.0 {
        return area;
    }
    Rect::new(area.x + left, area.y + top, width, height)
}

fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() < 0.5
        && (a.y - b.y).abs() < 0.5
        && (a.width - b.width).abs() < 0.5
        && (a.height - b.height).abs() < 0.5
}

type PropertyCookie<'a> = Cookie<'a, RustConnection, GetPropertyReply>;

impl X11Windows {
    /// Connects to `display` (`$DISPLAY` when `None`); `None` without an X server or without
    /// a window manager that keeps the EWMH client list.
    pub(crate) fn connect(display: Option<&str>) -> Option<X11Windows> {
        let (conn, screen) = x11rb::connect(display).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
        let clock = conn.generate_id().ok()?;
        conn.create_window(
            0,
            clock,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .ok()?
        .check()
        .ok()?;
        let system = X11Windows {
            conn,
            screen,
            root,
            atoms,
            clock,
            time_lock: Mutex::new(()),
            outputs: Mutex::new(None),
            own_pid: i32::try_from(std::process::id()).unwrap_or(0),
        };
        (system.manager_running() && system.supports(system.atoms._NET_CLIENT_LIST))
            .then_some(system)
    }

    /// A window manager names its check window on the root, and the window names itself.
    fn manager_running(&self) -> bool {
        let check = self.atoms._NET_SUPPORTING_WM_CHECK;
        let Some(&manager) = self.values(self.root, check).first() else {
            return false;
        };
        self.values(manager, check).first() == Some(&manager)
    }

    fn supports(&self, atom: Atom) -> bool {
        self.values(self.root, self.atoms._NET_SUPPORTED)
            .contains(&atom)
    }

    fn property(&self, window: Window, atom: Atom) -> Option<PropertyCookie<'_>> {
        self.conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, PROPERTY_LIMIT)
            .ok()
    }

    fn values_of(cookie: Option<PropertyCookie<'_>>) -> Vec<u32> {
        cookie
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(Iterator::collect))
            .unwrap_or_default()
    }

    fn values(&self, window: Window, atom: Atom) -> Vec<u32> {
        Self::values_of(self.property(window, atom))
    }

    fn root_value(&self, atom: Atom) -> Option<u32> {
        self.values(self.root, atom).first().copied()
    }

    fn current_desktop(&self) -> Option<u32> {
        self.root_value(self.atoms._NET_CURRENT_DESKTOP)
    }

    /// Client windows bottom to top (in the order mapped when the manager keeps no stacking).
    fn stacking(&self) -> Vec<Window> {
        let stacking = self.values(self.root, self.atoms._NET_CLIENT_LIST_STACKING);
        if stacking.is_empty() {
            self.values(self.root, self.atoms._NET_CLIENT_LIST)
        } else {
            stacking
        }
    }

    fn outputs(&self) -> Vec<Output> {
        let mut cached = lock(&self.outputs);
        if let Some((at, outputs)) = cached.as_ref() {
            if at.elapsed() < OUTPUTS_FOR {
                return outputs.clone();
            }
        }
        let outputs = polter_desktop::x11_outputs_on(&self.conn, self.screen).unwrap_or_default();
        *cached = Some((Instant::now(), outputs.clone()));
        outputs
    }

    /// Reads one client window, its title only when `titled`; `None` once it is destroyed.
    /// The requests go out together and the answers are read afterwards.
    fn probe(&self, id: Window, titled: bool) -> Option<Probe> {
        let a = &self.atoms;
        let attributes = self.conn.get_window_attributes(id).ok()?;
        let geometry = self.conn.get_geometry(id).ok()?;
        let origin = self.conn.translate_coordinates(id, self.root, 0, 0).ok()?;
        let states = self.property(id, a._NET_WM_STATE);
        let desktop = self.property(id, a._NET_WM_DESKTOP);
        let types = self.property(id, a._NET_WM_WINDOW_TYPE);
        let pid = self.property(id, a._NET_WM_PID);
        let wm_state = self.property(id, a.WM_STATE);
        let transient = self.property(id, AtomEnum::WM_TRANSIENT_FOR.into());
        let class = self.property(id, AtomEnum::WM_CLASS.into());
        let shadow = self.property(id, a._GTK_FRAME_EXTENTS);
        let titles = titled.then(|| {
            (
                self.property(id, a._NET_WM_NAME),
                self.property(id, AtomEnum::WM_NAME.into()),
            )
        });

        let attributes = attributes.reply().ok()?;
        let geometry = geometry.reply().ok()?;
        let origin = origin.reply().ok()?;
        let states = Self::values_of(states);
        let desktop = Self::values_of(desktop).first().copied();
        let types = Self::values_of(types);
        let pid = Self::values_of(pid).first().copied().unwrap_or(0);
        let iconic = Self::values_of(wm_state).first() == Some(&ICONIC_STATE);
        let transient = Self::values_of(transient)
            .first()
            .is_some_and(|&w| w != 0 && w != self.root);
        let class = class
            .and_then(|c| c.reply().ok())
            .map(|r| decode_class(&r.value))
            .unwrap_or_default();
        let shadow = Self::values_of(shadow);
        let title = match titles {
            Some((net, old)) => {
                let net = net
                    .and_then(|c| c.reply().ok())
                    .map(|r| decode_text(&r.value, false))
                    .filter(|t| !t.is_empty());
                let old = old
                    .and_then(|c| c.reply().ok())
                    .map(|r| decode_text(&r.value, r.type_ == Atom::from(AtomEnum::STRING)));
                net.or(old).unwrap_or_default()
            }
            None => String::new(),
        };
        Some(Probe {
            id,
            viewable: attributes.map_state == MapState::VIEWABLE,
            frame: shown_part(
                Rect::new(
                    f64::from(origin.dst_x),
                    f64::from(origin.dst_y),
                    f64::from(geometry.width),
                    f64::from(geometry.height),
                ),
                &shadow,
            ),
            states,
            desktop,
            kind: self.kind(&types, transient),
            pid: i32::try_from(pid).unwrap_or(0),
            iconic,
            class,
            title,
        })
    }

    /// The first type the window names that is known; without one, a transient window is a
    /// dialog and any other a normal window (as EWMH says).
    fn kind(&self, types: &[Atom], transient: bool) -> Kind {
        let a = &self.atoms;
        for &t in types {
            if t == a._NET_WM_WINDOW_TYPE_NORMAL {
                return Kind::Normal;
            }
            if [
                a._NET_WM_WINDOW_TYPE_DIALOG,
                a._NET_WM_WINDOW_TYPE_UTILITY,
                a._NET_WM_WINDOW_TYPE_TOOLBAR,
                a._NET_WM_WINDOW_TYPE_SPLASH,
            ]
            .contains(&t)
            {
                return Kind::Dialog;
            }
            if [
                a._NET_WM_WINDOW_TYPE_DOCK,
                a._NET_WM_WINDOW_TYPE_DESKTOP,
                a._NET_WM_WINDOW_TYPE_MENU,
                a._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
                a._NET_WM_WINDOW_TYPE_POPUP_MENU,
                a._NET_WM_WINDOW_TYPE_TOOLTIP,
                a._NET_WM_WINDOW_TYPE_NOTIFICATION,
                a._NET_WM_WINDOW_TYPE_COMBO,
                a._NET_WM_WINDOW_TYPE_DND,
            ]
            .contains(&t)
            {
                return Kind::Other;
            }
        }
        if transient {
            Kind::Dialog
        } else {
            Kind::Normal
        }
    }

    /// Shown now: mapped, not minimised or rolled up, on the desktop shown.
    fn shown(&self, probe: &Probe, current: Option<u32>) -> bool {
        probe.viewable
            && !probe.iconic
            && !probe.has(self.atoms._NET_WM_STATE_HIDDEN)
            && !probe.has(self.atoms._NET_WM_STATE_SHADED)
            && on_desktop(probe.desktop, current)
    }

    fn is_own(&self, probe: &Probe) -> bool {
        self.own_pid != 0 && probe.pid == self.own_pid
    }

    fn big_enough(frame: &Rect) -> bool {
        frame.width >= SMALLEST_LISTED && frame.height >= SMALLEST_LISTED
    }

    fn info(&self, probe: Probe, current: Option<u32>, outputs: &[Output]) -> WindowInfo {
        let on_screen = self.shown(&probe, current);
        let (instance, class) = probe.class;
        WindowInfo {
            id: probe.id,
            pid: probe.pid,
            app: if class.is_empty() { instance } else { class },
            title: probe.title,
            display: display_of(&probe.frame, outputs),
            frame: probe.frame,
            on_screen,
        }
    }

    /// The shown part of a window's client area in root coordinates; `None` once it is
    /// destroyed.
    fn frame_of(&self, id: Window) -> Option<Rect> {
        let geometry = self.conn.get_geometry(id).ok()?;
        let origin = self.conn.translate_coordinates(id, self.root, 0, 0).ok()?;
        let shadow = self.property(id, self.atoms._GTK_FRAME_EXTENTS);
        let (geometry, origin) = (geometry.reply().ok()?, origin.reply().ok()?);
        let area = Rect::new(
            f64::from(origin.dst_x),
            f64::from(origin.dst_y),
            f64::from(geometry.width),
            f64::from(geometry.height),
        );
        Some(shown_part(area, &Self::values_of(shadow)))
    }

    /// Left, right, top and bottom of the client area around its shown part (a client-side
    /// shadow).
    fn shadow(&self, id: Window) -> (f64, f64, f64, f64) {
        let Some(geometry) = self.conn.get_geometry(id).ok().and_then(|c| c.reply().ok()) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let area = Rect::new(
            0.0,
            0.0,
            f64::from(geometry.width),
            f64::from(geometry.height),
        );
        let shown = shown_part(area, &self.values(id, self.atoms._GTK_FRAME_EXTENTS));
        (
            shown.x,
            area.width - shown.width - shown.x,
            shown.y,
            area.height - shown.height - shown.y,
        )
    }

    /// Left, right, top and bottom of what the window manager draws around the window.
    fn extents(&self, id: Window) -> (f64, f64, f64, f64) {
        match self.values(id, self.atoms._NET_FRAME_EXTENTS)[..] {
            [left, right, top, bottom, ..] => (
                f64::from(left),
                f64::from(right),
                f64::from(top),
                f64::from(bottom),
            ),
            _ => (0.0, 0.0, 0.0, 0.0),
        }
    }

    /// Sends a client message about `window` to the window manager.
    fn tell_manager(&self, window: Window, kind: Atom, data: [u32; 5]) -> bool {
        let event = ClientMessageEvent::new(32, window, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn
            .send_event(false, self.root, mask, event)
            .ok()
            .is_some_and(|cookie| cookie.check().is_ok())
    }

    /// The server's time now, from a property change on this process's own window; 0 (the
    /// current time to the window manager) when it does not come.
    fn server_time(&self) -> u32 {
        let _one = lock(&self.time_lock);
        let changed = self
            .conn
            .change_property8(
                PropMode::APPEND,
                self.clock,
                self.atoms._POLTER_TIME,
                AtomEnum::STRING,
                &[],
            )
            .is_ok()
            && self.conn.flush().is_ok();
        if !changed {
            return x11rb::CURRENT_TIME;
        }
        let deadline = Instant::now() + TIME_LIMIT;
        while Instant::now() < deadline {
            match self.conn.poll_for_event() {
                Ok(Some(Event::PropertyNotify(e))) if e.window == self.clock => return e.time,
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => break,
            }
        }
        x11rb::CURRENT_TIME
    }

    /// Waits for the window manager to change a window that was at `before`: until it is at
    /// `target`, or has stopped changing, or the wait is over. Its frame then.
    fn settle(&self, id: Window, before: Rect, target: Option<Rect>) -> Option<Rect> {
        let deadline = Instant::now() + SETTLE_LIMIT;
        let mut last = before;
        let mut steady = 0;
        loop {
            std::thread::sleep(SETTLE_PAUSE);
            let now = self.frame_of(id)?;
            if target.is_some_and(|t| same_frame(&now, &t)) {
                return Some(now);
            }
            if same_frame(&now, &last) {
                if !same_frame(&now, &before) {
                    steady += 1;
                }
            } else {
                steady = 0;
            }
            last = now;
            if steady >= 3 || Instant::now() >= deadline {
                return Some(now);
            }
        }
    }

    /// Asks the window manager to place the window's frame (title bar included) at `(x, y)`
    /// and to make the client `size`, when given.
    fn move_resize(&self, id: Window, x: f64, y: f64, size: Option<(f64, f64)>) -> bool {
        // North-west gravity: (x, y) is the outer corner of the frame.
        let mut flags = 1 | 1 << 8 | 1 << 9 | SOURCE_PAGER << 12;
        let (mut width, mut height) = (0, 0);
        if let Some((w, h)) = size {
            flags |= 1 << 10 | 1 << 11;
            width = w.round().max(1.0) as u32;
            height = h.round().max(1.0) as u32;
        }
        let data = [
            flags,
            x.round() as i32 as u32,
            y.round() as i32 as u32,
            width,
            height,
        ];
        self.tell_manager(id, self.atoms._NET_MOVERESIZE_WINDOW, data)
    }

    /// Takes the window out of the maximised state, which would keep it from being resized.
    fn unmaximise(&self, id: Window) {
        let (vert, horz) = (
            self.atoms._NET_WM_STATE_MAXIMIZED_VERT,
            self.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
        );
        let maximised = |states: &[u32]| states.contains(&vert) || states.contains(&horz);
        if !maximised(&self.values(id, self.atoms._NET_WM_STATE)) {
            return;
        }
        let data = [STATE_REMOVE, vert, horz, SOURCE_PAGER, 0];
        if !self.tell_manager(id, self.atoms._NET_WM_STATE, data) {
            return;
        }
        let deadline = Instant::now() + SETTLE_LIMIT;
        while Instant::now() < deadline {
            std::thread::sleep(SETTLE_PAUSE);
            if !maximised(&self.values(id, self.atoms._NET_WM_STATE)) {
                break;
            }
        }
        // The manager may set the restored size just after the state.
        if let Some(frame) = self.frame_of(id) {
            let _ = self.settle(id, frame, None);
        }
    }

    /// `window` is the window `active` or one it is a dialog of.
    fn owns(&self, window: Window, mut active: Window) -> bool {
        for _ in 0..TRANSIENT_DEPTH {
            if active == window {
                return true;
            }
            match self
                .values(active, AtomEnum::WM_TRANSIENT_FOR.into())
                .first()
            {
                Some(&parent) if parent != 0 && parent != self.root => active = parent,
                _ => return false,
            }
        }
        false
    }
}

impl WindowSystem for X11Windows {
    fn list(&self) -> Vec<WindowInfo> {
        let current = self.current_desktop();
        let outputs = self.outputs();
        let skip = self.atoms._NET_WM_STATE_SKIP_TASKBAR;
        self.stacking()
            .into_iter()
            .rev()
            .filter_map(|id| self.probe(id, true))
            .filter(|p| {
                p.kind == Kind::Normal
                    && !p.has(skip)
                    && !self.is_own(p)
                    && self.shown(p, current)
                    && Self::big_enough(&p.frame)
            })
            .map(|p| self.info(p, current, &outputs))
            .filter(|w| !w.app.is_empty())
            .collect()
    }

    fn window(&self, id: u32) -> Option<WindowInfo> {
        // A window the manager no longer lists was closed (or withdrawn, which is the same
        // to a viewer), even while the client keeps it.
        if !self
            .values(self.root, self.atoms._NET_CLIENT_LIST)
            .contains(&id)
        {
            return None;
        }
        let probe = self.probe(id, true)?;
        Some(self.info(probe, self.current_desktop(), &self.outputs()))
    }

    fn visible_area(&self, display: u32) -> Option<Rect> {
        let bounds = output_rect(self.outputs().iter().find(|o| o.id == display)?);
        let desktop = self.current_desktop().unwrap_or(0) as usize;
        let work = self.values(self.root, self.atoms._NET_WORKAREA);
        let area = match work.get(desktop * 4..desktop * 4 + 4) {
            Some(&[x, y, w, h]) => Rect::new(
                f64::from(x as i32),
                f64::from(y as i32),
                f64::from(w),
                f64::from(h),
            ),
            _ => return Some(bounds),
        };
        Some(intersection(&bounds, &area).unwrap_or(bounds))
    }

    fn fit_area(&self, window: &WindowInfo) -> Option<Rect> {
        let area = self.visible_area(window.display)?;
        let (left, right, top, bottom) = self.extents(window.id);
        let fitted = Rect::new(
            area.x + left,
            area.y + top,
            area.width - left - right,
            area.height - top - bottom,
        );
        (fitted.width > 0.0 && fitted.height > 0.0).then_some(fitted)
    }

    fn display_bounds(&self, display: u32) -> Option<Rect> {
        self.outputs()
            .iter()
            .find(|o| o.id == display)
            .map(output_rect)
    }

    /// One pixel per point on every RandR output: X11 geometry is in pixels, whatever scale
    /// the toolkits draw at.
    fn display_scale(&self, display: u32) -> Option<f64> {
        self.outputs()
            .iter()
            .any(|o| o.id == display)
            .then_some(1.0)
    }

    fn can_arrange(&self) -> bool {
        let supported = self.values(self.root, self.atoms._NET_SUPPORTED);
        supported.contains(&self.atoms._NET_MOVERESIZE_WINDOW)
            && supported.contains(&self.atoms._NET_ACTIVE_WINDOW)
    }

    fn is_full_screen(&self, window: &WindowInfo) -> bool {
        self.values(window.id, self.atoms._NET_WM_STATE)
            .contains(&self.atoms._NET_WM_STATE_FULLSCREEN)
    }

    fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
        let id = window.id;
        self.unmaximise(id);
        let before = self.frame_of(id)?;
        // `frame` is the shown part: the client area is larger by its shadow, and the
        // manager's frame by the title bar and borders.
        let (left, _, top, _) = self.extents(id);
        let (shadow_left, shadow_right, shadow_top, shadow_bottom) = self.shadow(id);
        let (x, y) = (frame.x - shadow_left - left, frame.y - shadow_top - top);
        let size = (
            frame.width + shadow_left + shadow_right,
            frame.height + shadow_top + shadow_bottom,
        );
        if !self.move_resize(id, x, y, Some(size)) {
            return None;
        }
        let mut after = self.settle(id, before, Some(frame))?;
        // A manager that places the client elsewhere than its extents say (borders it does
        // not count, or another reference point) is asked once more with the difference.
        let (dx, dy) = (frame.x - after.x, frame.y - after.y);
        if dx.abs() >= 1.0 || dy.abs() >= 1.0 {
            let wanted = Rect::new(frame.x, frame.y, after.width, after.height);
            if self.move_resize(id, x + dx, y + dy, None) {
                after = self.settle(id, after, Some(wanted))?;
            }
        }
        // Unchanged is an answer too: the window may already be as near as its size steps
        // (a terminal's character cells) let it come.
        Some(after)
    }

    fn front_window(&self) -> Option<(u32, i32, Rect)> {
        let current = self.current_desktop();
        self.stacking().into_iter().rev().find_map(|id| {
            let p = self.probe(id, false)?;
            // Windows kept above the others (as macOS's floating ones) are passed over, as
            // are docks, menus and notifications.
            let in_the_way = p.kind != Kind::Other
                && !p.has(self.atoms._NET_WM_STATE_ABOVE)
                && !self.is_own(&p)
                && self.shown(&p, current)
                && Self::big_enough(&p.frame);
            in_the_way.then_some((p.id, p.pid, p.frame))
        })
    }

    fn raise(&self, window: &WindowInfo) -> bool {
        let Some(probe) = self.probe(window.id, false) else {
            return false;
        };
        let time = self.server_time();
        if let (Some(desktop), Some(current)) = (probe.desktop, self.current_desktop()) {
            if desktop != STICKY && desktop != current {
                let data = [desktop, time, 0, 0, 0];
                self.tell_manager(self.root, self.atoms._NET_CURRENT_DESKTOP, data);
            }
        }
        let active = self.root_value(self.atoms._NET_ACTIVE_WINDOW).unwrap_or(0);
        let data = [SOURCE_PAGER, time, active, 0, 0];
        self.tell_manager(window.id, self.atoms._NET_ACTIVE_WINDOW, data)
    }

    /// The active window is this one, one of its dialogs, or another window of its process
    /// (as macOS asks whether the app is the frontmost one).
    fn is_active(&self, window: &WindowInfo) -> bool {
        let Some(active) = self.root_value(self.atoms._NET_ACTIVE_WINDOW) else {
            // A manager that does not say: assume so, as without Accessibility on macOS.
            return true;
        };
        if active == 0 {
            return false;
        }
        if self.owns(window.id, active) {
            return true;
        }
        let pid = self
            .values(active, self.atoms._NET_WM_PID)
            .first()
            .and_then(|&pid| i32::try_from(pid).ok())
            .unwrap_or(0);
        pid != 0 && pid == window.pid
    }

    fn is_set_aside(&self, window: &WindowInfo) -> bool {
        self.probe(window.id, false).is_some_and(|p| {
            p.iconic
                || p.has(self.atoms._NET_WM_STATE_HIDDEN)
                || p.has(self.atoms._NET_WM_STATE_SHADED)
                || !on_desktop(p.desktop, self.current_desktop())
        })
    }

    fn spaces(&self, window: &WindowInfo) -> Option<Vec<u64>> {
        let desktop = *self.values(window.id, self.atoms._NET_WM_DESKTOP).first()?;
        if desktop != STICKY {
            return Some(vec![u64::from(desktop)]);
        }
        let count = self
            .root_value(self.atoms._NET_NUMBER_OF_DESKTOPS)
            .unwrap_or(1)
            .clamp(1, 64);
        Some((0..u64::from(count)).collect())
    }

    fn app_id(&self, window: &WindowInfo) -> Option<String> {
        let class = self.property(window.id, AtomEnum::WM_CLASS.into())?;
        let (_, class) = decode_class(&class.reply().ok()?.value);
        (!class.is_empty()).then_some(class)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{follow, Follow, WindowShares};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn texts_and_classes_decode() {
        assert_eq!(decode_text(b"caf\xe9\0junk", true), "caf\u{e9}");
        assert_eq!(decode_text("café".as_bytes(), false), "café");
        assert_eq!(
            decode_class(b"xterm\0XTerm\0"),
            ("xterm".to_string(), "XTerm".to_string())
        );
        assert_eq!(decode_class(b""), (String::new(), String::new()));
    }

    #[test]
    fn a_window_belongs_to_the_output_holding_most_of_it() {
        let output = |name: &str, x: i32, primary: bool| Output {
            id: polter_desktop::output_id(name),
            name: name.into(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            pixel_width: 1920,
            pixel_height: 1080,
            refresh_mhz: 0,
            primary,
        };
        let outputs = [output("DP-1", 0, false), output("HDMI-1", 1920, true)];
        let left = Rect::new(1000.0, 100.0, 1000.0, 500.0);
        assert_eq!(display_of(&left, &outputs), outputs[0].id);
        let right = Rect::new(1500.0, 100.0, 1000.0, 500.0);
        assert_eq!(display_of(&right, &outputs), outputs[1].id);
        let nowhere = Rect::new(-5000.0, 0.0, 100.0, 100.0);
        assert_eq!(display_of(&nowhere, &outputs), outputs[1].id);
        assert_eq!(display_of(&left, &[]), 0);
        assert!(on_desktop(Some(STICKY), Some(2)));
        assert!(on_desktop(None, Some(2)));
        assert!(!on_desktop(Some(1), Some(2)));
    }

    /// An Xvfb server with openbox, and the programs started on it; all stopped on drop.
    /// One at a time: two desktops starting together on a busy machine make the window
    /// manager late enough to fail the tests' waits.
    struct Session {
        display: String,
        children: Vec<Child>,
        _alone: std::sync::MutexGuard<'static, ()>,
    }

    static ONE_SESSION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl Drop for Session {
        fn drop(&mut self) {
            for child in self.children.iter_mut().rev() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn installed(program: &str) -> bool {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(program).is_file())
    }

    fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    impl Session {
        /// Starts Xvfb and openbox on a free display; `None` where they are not installed.
        fn start() -> Option<Session> {
            if !["Xvfb", "openbox", "xterm", "xdotool"]
                .iter()
                .all(|p| installed(p))
            {
                eprintln!("skipped: Xvfb, openbox, xterm or xdotool is not installed");
                return None;
            }
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = (70..170)
                .map(|n| n + NEXT.fetch_add(1, Ordering::SeqCst) % 50)
                .find(|n| {
                    !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
                        && !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists()
                })?;
            let display = format!(":{number}");
            let mut session = Session {
                display: display.clone(),
                children: Vec::new(),
                _alone: ONE_SESSION
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            };
            let server = Command::new("Xvfb")
                .args([
                    &display,
                    "-screen",
                    "0",
                    "1280x800x24",
                    "-nolisten",
                    "tcp",
                    "-noreset",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            session.children.push(server);
            assert!(
                wait_for(Duration::from_secs(10), || x11rb::connect(Some(&display))
                    .is_ok()),
                "Xvfb came up"
            );
            session.spawn("openbox", &[]);
            assert!(
                wait_for(Duration::from_secs(10), || X11Windows::connect(Some(
                    &display
                ))
                .is_some()),
                "openbox came up"
            );
            Some(session)
        }

        fn spawn(&mut self, program: &str, args: &[&str]) -> u32 {
            let child = Command::new(program)
                .args(args)
                .env("DISPLAY", &self.display)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("the program starts");
            let pid = child.id();
            self.children.push(child);
            pid
        }

        fn run(&self, program: &str, args: &[&str]) {
            let status = Command::new(program)
                .args(args)
                .env("DISPLAY", &self.display)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("the program runs");
            assert!(status.success(), "{program} {args:?}");
        }

        fn kill(&mut self, pid: u32) {
            if let Some(child) = self.children.iter_mut().find(|c| c.id() == pid) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        /// An xterm titled `title` at `geometry`; its window once it is listed.
        fn xterm(&mut self, system: &X11Windows, title: &str, geometry: &str) -> (u32, WindowInfo) {
            let pid = self.spawn(
                "xterm",
                &["-T", title, "-geometry", geometry, "-e", "sleep", "600"],
            );
            let mut found = None;
            let listed = wait_for(Duration::from_secs(10), || {
                found = system.list().into_iter().find(|w| w.title == title);
                found.is_some()
            });
            assert!(listed, "the xterm was listed");
            (pid, found.unwrap())
        }
    }

    fn front_is(system: &X11Windows, id: u32) -> bool {
        system
            .front_window()
            .is_some_and(|(front, _, _)| front == id)
    }

    #[test]
    fn a_shadow_that_leaves_nothing_is_ignored() {
        let area = Rect::new(10.0, 20.0, 200.0, 120.0);
        assert_eq!(shown_part(area, &[]), area);
        assert_eq!(
            shown_part(area, &[10, 20, 5, 15]),
            Rect::new(20.0, 25.0, 170.0, 100.0)
        );
        assert_eq!(shown_part(area, &[100, 100, 0, 0]), area);
        assert_eq!(shown_part(area, &[1, 2, 3]), area);
    }

    #[test]
    fn a_client_side_shadow_is_not_part_of_the_frame() {
        let Some(mut session) = Session::start() else {
            return;
        };
        let system = X11Windows::connect(Some(&session.display)).unwrap();
        let (_, window) = session.xterm(&system, "shadowed", "80x24+100+100");
        let client = system.frame_of(window.id).unwrap();
        system
            .conn
            .change_property32(
                PropMode::REPLACE,
                window.id,
                system.atoms._GTK_FRAME_EXTENTS,
                AtomEnum::CARDINAL,
                &[10, 20, 5, 15],
            )
            .unwrap();
        system.conn.flush().unwrap();
        let shown = Rect::new(
            client.x + 10.0,
            client.y + 5.0,
            client.width - 30.0,
            client.height - 20.0,
        );
        assert!(wait_for(Duration::from_secs(2), || system
            .window(window.id)
            .is_some_and(|w| w.frame == shown)));
        assert_eq!(system.shadow(window.id), (10.0, 20.0, 5.0, 15.0));

        // Placed by its shown part: the shadow may reach past the asked spot.
        let window = system.window(window.id).unwrap();
        let asked = Rect::new(300.0, 200.0, 400.0, 250.0);
        let got = system.set_frame(&window, asked).unwrap();
        assert_eq!((got.x, got.y), (asked.x, asked.y));
        assert!((got.width - asked.width).abs() < 20.0, "{got:?}");
        let geometry = system
            .conn
            .get_geometry(window.id)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(f64::from(geometry.width), got.width + 30.0);
        assert_eq!(f64::from(geometry.height), got.height + 20.0);
    }

    #[test]
    fn x11_windows_follow_the_window_manager() {
        let Some(mut session) = Session::start() else {
            return;
        };
        let system = X11Windows::connect(Some(&session.display)).unwrap();
        assert!(system.can_arrange());
        let (first_pid, first) = session.xterm(&system, "first", "80x24+40+60");
        let (_, second) = session.xterm(&system, "second", "80x24+400+200");

        // Listed front to back, with the app and the owning process.
        let titles = || -> Vec<String> { system.list().into_iter().map(|w| w.title).collect() };
        assert!(
            wait_for(Duration::from_secs(5), || titles() == ["second", "first"]),
            "{:?}",
            titles()
        );
        assert_eq!(first.app, "XTerm");
        assert_eq!(system.app_id(&first).as_deref(), Some("XTerm"));
        assert_eq!(first.pid, first_pid as i32);
        assert!(first.on_screen);
        assert!(!system.is_full_screen(&first));
        assert_eq!(system.spaces(&first), Some(vec![0]));

        // The frame is the client area: openbox's title bar sits above it.
        let (left, _, top, _) = system.extents(first.id);
        assert!(top > 0.0, "openbox draws a title bar");
        assert_eq!(first.frame.x, 40.0 + left);
        assert_eq!(first.frame.y, 60.0 + top);
        assert_eq!(system.frame_of(first.id), Some(first.frame));

        // Display ids are those of the rest of the Linux host.
        let outputs = polter_desktop::x11_outputs_on(&system.conn, system.screen).unwrap();
        assert_eq!(first.display, outputs[0].id);
        let bounds = system.display_bounds(first.display).unwrap();
        assert_eq!(bounds, Rect::new(0.0, 0.0, 1280.0, 800.0));
        assert_eq!(system.display_scale(first.display), Some(1.0));
        assert_eq!(system.display_scale(first.display.wrapping_add(1)), None);
        let visible = system.visible_area(first.display).unwrap();
        assert_eq!(visible, bounds, "no panel on this desktop");
        let area = system.fit_area(&first).unwrap();
        assert_eq!(area.y, top);
        assert_eq!(area.height, 800.0 - top - system.extents(first.id).3);

        // Front and active follow raises.
        assert!(front_is(&system, second.id));
        assert!(wait_for(Duration::from_secs(2), || system.is_active(&second)));
        assert!(system.raise(&first));
        assert!(wait_for(Duration::from_secs(2), || front_is(
            &system, first.id
        ) && system
            .is_active(&first)));
        assert!(!system.is_active(&second));

        // A new frame for the client area, where it was asked (the size in whole cells).
        let asked = Rect::new(200.0, 150.0, 500.0, 300.0);
        let got = system.set_frame(&first, asked).unwrap();
        assert_eq!((got.x, got.y), (asked.x, asked.y));
        assert!((got.width - asked.width).abs() < 20.0, "{got:?}");
        assert!((got.height - asked.height).abs() < 30.0, "{got:?}");
        assert_eq!(system.window(first.id).unwrap().frame, got);

        // A maximised window is restored first, then fitted.
        let (vert, horz) = (
            system.atoms._NET_WM_STATE_MAXIMIZED_VERT,
            system.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
        );
        assert!(system.tell_manager(first.id, system.atoms._NET_WM_STATE, [1, vert, horz, 2, 0]));
        assert!(wait_for(Duration::from_secs(2), || system
            .window(first.id)
            .is_some_and(|w| w.frame.width > 1000.0)));
        let got = system.set_frame(&first, asked).unwrap();
        assert_eq!((got.x, got.y), (asked.x, asked.y));
        assert!((got.width - asked.width).abs() < 20.0, "{got:?}");
        assert!(!system
            .values(first.id, system.atoms._NET_WM_STATE)
            .contains(&vert));

        // Sharing fits the window to a phone and puts it back afterwards.
        let system = Arc::new(system);
        let shares = WindowShares::new(system.clone(), Duration::from_millis(50));
        let before = system.window(second.id).unwrap().frame;
        let report = shares.share(second.id, Some((390.0, 700.0))).unwrap();
        assert!(report.resized);
        let fitted = system.window(second.id).unwrap().frame;
        assert!(fitted.y >= area.y && fitted.y + fitted.height <= area.y + area.height);
        assert!((fitted.height - 700.0).abs() < 30.0, "{fitted:?}");
        shares.release(second.id);
        assert!(wait_for(Duration::from_secs(3), || system
            .window(second.id)
            .is_some_and(|w| w.frame == before)));

        // Minimised: set aside, not listed, and a raise brings it back.
        session.run("xdotool", &["windowminimize", &first.id.to_string()]);
        assert!(wait_for(Duration::from_secs(2), || system.is_set_aside(&first)));
        let minimised = system.window(first.id).unwrap();
        assert!(!minimised.on_screen);
        assert!(matches!(
            follow(system.as_ref(), first.id, None),
            Follow::SetAside(_)
        ));
        assert!(system.list().iter().all(|w| w.id != first.id));
        assert!(!front_is(&system, first.id));
        assert!(system.raise(&first));
        assert!(wait_for(Duration::from_secs(2), || system
            .window(first.id)
            .is_some_and(|w| w.on_screen)
            && front_is(&system, first.id)));

        // On another desktop: set aside there; a raise goes to that desktop.
        session.run(
            "xdotool",
            &["set_desktop_for_window", &first.id.to_string(), "1"],
        );
        assert!(wait_for(Duration::from_secs(2), || system.spaces(&first)
            == Some(vec![1])));
        assert!(system.is_set_aside(&first));
        assert!(!system.window(first.id).unwrap().on_screen);
        assert!(matches!(
            follow(system.as_ref(), first.id, None),
            Follow::SetAside(_)
        ));
        assert!(system.raise(&first));
        assert!(wait_for(Duration::from_secs(2), || system
            .current_desktop()
            == Some(1)
            && system.window(first.id).is_some_and(|w| w.on_screen)));
        assert!(!system.window(second.id).unwrap().on_screen);
        assert!(system.raise(&second));
        assert!(wait_for(Duration::from_secs(2), || system
            .current_desktop()
            == Some(0)));

        // Closed: gone, and not followed to the other xterm (another process).
        let last = system.window(first.id).unwrap();
        session.kill(first_pid);
        assert!(wait_for(Duration::from_secs(3), || system
            .window(first.id)
            .is_none()));
        assert_eq!(follow(system.as_ref(), first.id, Some(&last)), Follow::Gone);
        assert!(!system.raise(&first));
        assert_eq!(system.list().len(), 1);
    }
}
