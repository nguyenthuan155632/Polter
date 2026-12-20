//! Whether the session's screen is covered: locked, or showing the screen saver. A shared window
//! cannot be seen or typed into then; the lock screen or screen saver covers every display.
//!
//! Sources, any of which says covered:
//! - logind's `LockedHint` of the user's session on the system bus (set by GNOME, KDE and most
//!   lockers);
//! - `GetActive` of `org.freedesktop.ScreenSaver` (KDE, Xfce and others) and of
//!   `org.gnome.ScreenSaver` on the session bus;
//! - on X11, the MIT-SCREEN-SAVER state;
//! - on X11, xscreensaver's `_SCREENSAVER_STATUS` root property (blanked or locked);
//! - on X11, a standalone locker (i3lock, xsecurelock, xscreensaver and the like): another
//!   client holds the keyboard grab and an override-redirect window over the whole root sits
//!   above every managed window. A menu grabs the keyboard too but covers only part of the
//!   screen; a fullscreen player has no grab.
//! - on wlroots, a Wayland locker of the user running (swaylock, gtklock, waylock, hyprlock).
//!   The session lock protocol tells no other client, and sway's IPC only shows that nothing has
//!   focus, as it does while a launcher is open; these lockers run exactly while the screen is
//!   locked.
//!
//! The keyboard grab is found by asking for it with a time later than the server's clock. The
//! server says `AlreadyGrabbed` when another client holds it and refuses the time otherwise, so
//! the grab is never taken and no key, real or injected, is ever held back.
//!
//! The look runs on a thread of its own, so a slow or missing bus never holds up the caller:
//! [`screen_covered`] answers with the last look and asks for a new one once it is older than
//! [`COVER_MEMO_LIFE`]. The thread keeps its connections and sleeps while nobody asks.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use polter_desktop::Desktop;
use polter_portal::dbus::{Bus, Message, Value};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, GrabStatus, MapState,
    PropMode, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// How long one look is reused.
const COVER_MEMO_LIFE: Duration = Duration::from_millis(100);
/// How long one bus call may take.
const CALL_LIMIT: Duration = Duration::from_millis(500);
/// How long to wait before trying a bus or display that was not there again.
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// The system bus.
const SYSTEM_BUS: &str = "unix:path=/run/dbus/system_bus_socket";
/// D-Bus header flag: do not start a service to answer.
const NO_AUTO_START: u8 = 2;
/// How far past the server's clock the keyboard grab is asked for, so it is always refused
/// unless another client holds it. Well under the half month the server reads times within.
const GRAB_AHEAD_MS: u32 = 3_600_000;
/// Wayland lockers that run exactly while the screen is locked, as `/proc/PID/comm` names them.
const WAYLAND_LOCKERS: [&str; 4] = ["swaylock", "gtklock", "waylock", "hyprlock"];

struct Memo {
    covered: bool,
    /// When the last look finished; `None` before the first.
    at: Option<Instant>,
    /// Whether a look is wanted.
    wanted: bool,
}

struct Watch {
    memo: Mutex<Memo>,
    wake: Condvar,
}

/// Whether the screen is locked or the screen saver is showing, as last seen.
pub fn screen_covered() -> bool {
    let watch = watch();
    let mut memo = watch.memo.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = memo.at.is_some_and(|at| at.elapsed() < COVER_MEMO_LIFE);
    if !fresh && !memo.wanted {
        memo.wanted = true;
        watch.wake.notify_one();
    }
    memo.covered
}

fn watch() -> &'static Watch {
    static WATCH: OnceLock<Watch> = OnceLock::new();
    WATCH.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("screen-cover".into())
            .spawn(look_loop);
        Watch {
            memo: Mutex::new(Memo {
                covered: false,
                at: None,
                wanted: false,
            }),
            wake: Condvar::new(),
        }
    })
}

fn look_loop() {
    let watch = watch();
    let mut sources = Sources::default();
    loop {
        {
            let mut memo = watch.memo.lock().unwrap_or_else(|e| e.into_inner());
            while !memo.wanted {
                memo = watch.wake.wait(memo).unwrap_or_else(|e| e.into_inner());
            }
        }
        let covered = sources.look();
        let mut memo = watch.memo.lock().unwrap_or_else(|e| e.into_inner());
        memo.covered = covered;
        memo.at = Some(Instant::now());
        memo.wanted = false;
    }
}

/// What each source said in one look; `None` where it could not be asked.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Look {
    session_locked: Option<bool>,
    saver_active: Option<bool>,
    gnome_saver_active: Option<bool>,
    x11_saver_on: Option<bool>,
    xscreensaver_on: Option<bool>,
    x11_locker: Option<bool>,
    wayland_locker: Option<bool>,
}

impl Look {
    /// Covered when any source says so.
    fn covered(&self) -> bool {
        [
            self.session_locked,
            self.saver_active,
            self.gnome_saver_active,
            self.x11_saver_on,
            self.xscreensaver_on,
            self.x11_locker,
            self.wayland_locker,
        ]
        .contains(&Some(true))
    }
}

/// A connection that is opened when first needed and again a while after it failed.
struct Lazy<T> {
    open: Option<T>,
    failed_at: Option<Instant>,
}

impl<T> Default for Lazy<T> {
    fn default() -> Self {
        Lazy {
            open: None,
            failed_at: None,
        }
    }
}

impl<T> Lazy<T> {
    /// The connection, opening it with `connect` unless that failed less than
    /// [`RETRY_AFTER`] ago.
    fn get(&mut self, connect: impl FnOnce() -> Option<T>) -> Option<&T> {
        if self.open.is_none() && self.failed_at.is_none_or(|at| at.elapsed() >= RETRY_AFTER) {
            self.open = connect();
            self.failed_at = self.open.is_none().then(Instant::now);
        }
        self.open.as_ref()
    }

    /// Drops the connection after it broke.
    fn drop_broken(&mut self) {
        self.open = None;
        self.failed_at = Some(Instant::now());
    }
}

#[derive(Default)]
struct Sources {
    system: Lazy<Bus>,
    session: Lazy<Bus>,
    x11: Lazy<X11>,
}

impl Sources {
    fn look(&mut self) -> bool {
        let x11 = self.x11_look();
        Look {
            session_locked: self.session_locked(),
            saver_active: self.saver_active(
                "org.freedesktop.ScreenSaver",
                "/org/freedesktop/ScreenSaver",
            ),
            gnome_saver_active: self
                .saver_active("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
            x11_saver_on: x11.saver_on,
            xscreensaver_on: x11.xscreensaver_on,
            x11_locker: x11.locker,
            wayland_locker: matches!(desktop(), Desktop::Wlroots).then(wayland_locker_running),
        }
        .covered()
    }

    /// logind's `LockedHint` of the user's graphical session.
    fn session_locked(&mut self) -> Option<bool> {
        let bus = self.system.get(|| connect(SYSTEM_BUS))?.clone();
        let call = quiet_call(
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![
                Value::str("org.freedesktop.login1.Session"),
                Value::str("LockedHint"),
            ],
        );
        let reply = bus.call(call, CALL_LIMIT);
        if bus.is_closed() {
            self.system.drop_broken();
        }
        reply.ok()?.arg(0)?.as_bool()
    }

    /// `GetActive` of a screen saver service on the session bus.
    fn saver_active(&mut self, service: &str, path: &str) -> Option<bool> {
        let bus = self
            .session
            .get(|| Bus::session(Box::new(|_| {})).ok())?
            .clone();
        let reply = bus.call(
            quiet_call(service, path, service, "GetActive", vec![]),
            CALL_LIMIT,
        );
        if bus.is_closed() {
            self.session.drop_broken();
        }
        reply.ok()?.arg(0)?.as_bool()
    }

    /// What the X server says, or nothing outside X11 or when it cannot be asked.
    fn x11_look(&mut self) -> X11Look {
        if !matches!(desktop(), Desktop::X11) {
            return X11Look::default();
        }
        let Some(x11) = self.x11.get(X11::connect) else {
            return X11Look::default();
        };
        match x11.look() {
            Ok(look) => look,
            Err(_) => {
                self.x11.drop_broken();
                X11Look::default()
            }
        }
    }
}

/// What the X server said in one look; `None` where it could not be asked.
#[derive(Debug, Default, Clone, Copy)]
struct X11Look {
    saver_on: Option<bool>,
    xscreensaver_on: Option<bool>,
    locker: Option<bool>,
}

/// The X connection and what the looks reuse.
struct X11 {
    conn: RustConnection,
    root: Window,
    root_size: (u16, u16),
    /// An unmapped window of ours whose property changes tell the server's time.
    clock: Window,
    stamp: xproto::Atom,
    saver_status: xproto::Atom,
    blank: xproto::Atom,
    lock: xproto::Atom,
    has_saver: bool,
}

/// Any failure talking to the X server; the connection is opened again later.
struct X11Broken;

impl<E: std::error::Error> From<E> for X11Broken {
    fn from(_: E) -> Self {
        X11Broken
    }
}

impl X11 {
    fn connect() -> Option<X11> {
        Self::open().ok()
    }

    fn open() -> Result<X11, X11Broken> {
        let (conn, screen) = x11rb::connect(None)?;
        let screen = conn.setup().roots.get(screen).ok_or(X11Broken)?;
        let root = screen.root;
        let root_size = (screen.width_in_pixels, screen.height_in_pixels);
        let has_saver = conn
            .extension_information(screensaver::X11_EXTENSION_NAME)?
            .is_some();
        let clock = conn.generate_id()?;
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
        )?;
        let atom = |name: &[u8]| conn.intern_atom(false, name);
        let (stamp, saver_status, blank, lock) = (
            atom(b"_POLTER_COVER_CLOCK")?,
            atom(b"_SCREENSAVER_STATUS")?,
            atom(b"BLANK")?,
            atom(b"LOCK")?,
        );
        let (stamp, saver_status, blank, lock) = (
            stamp.reply()?.atom,
            saver_status.reply()?.atom,
            blank.reply()?.atom,
            lock.reply()?.atom,
        );
        Ok(X11 {
            conn,
            root,
            root_size,
            clock,
            stamp,
            saver_status,
            blank,
            lock,
            has_saver,
        })
    }

    fn look(&self) -> Result<X11Look, X11Broken> {
        let conn = &self.conn;
        let saver = self
            .has_saver
            .then(|| conn.screensaver_query_info(self.root))
            .transpose()?;
        let status = conn.get_property(false, self.root, self.saver_status, AtomEnum::ANY, 0, 1)?;
        let saver_on = saver
            .map(|c| c.reply())
            .transpose()?
            .map(|i| saver_on(i.state));
        let status = status.reply()?;
        let first = status.value32().and_then(|mut v| v.next());
        let xscreensaver_on = first.map(|a| a == self.blank || a == self.lock);
        let grabbed = self.keyboard_grabbed_by_another()?;
        let locker = if grabbed {
            self.override_redirect_on_top()?
        } else {
            false
        };
        Ok(X11Look {
            saver_on,
            xscreensaver_on: Some(xscreensaver_on.unwrap_or(false)),
            locker: Some(locker),
        })
    }

    /// The server's time now, from a property change on our clock window.
    fn server_time(&self) -> Result<u32, X11Broken> {
        let conn = &self.conn;
        conn.change_property8(
            PropMode::APPEND,
            self.clock,
            self.stamp,
            AtomEnum::STRING,
            &[],
        )?;
        conn.flush()?;
        loop {
            if let Event::PropertyNotify(e) = conn.wait_for_event()? {
                if e.window == self.clock {
                    return Ok(e.time);
                }
            }
        }
    }

    /// Whether another client holds the keyboard grab. Asks for the grab with a time ahead of
    /// the server's clock, which the server refuses unless the grab is already held; a grab it
    /// granted anyway is let go at once.
    fn keyboard_grabbed_by_another(&self) -> Result<bool, X11Broken> {
        let ahead = self.server_time()?.wrapping_add(GRAB_AHEAD_MS);
        let status = self
            .conn
            .grab_keyboard(false, self.root, ahead, GrabMode::ASYNC, GrabMode::ASYNC)?
            .reply()?
            .status;
        if status == GrabStatus::SUCCESS {
            self.conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
            self.conn.flush()?;
        }
        Ok(status == GrabStatus::ALREADY_GRABBED)
    }

    /// Whether an override-redirect window covers the root above every managed window: going
    /// down from the top, a viewable override-redirect window over the root is found before
    /// any viewable managed one. Smaller override-redirect windows on top (a prompt, a tooltip)
    /// are passed over.
    fn override_redirect_on_top(&self) -> Result<bool, X11Broken> {
        let conn = &self.conn;
        let children = conn.query_tree(self.root)?.reply()?.children;
        // Children come bottom to top; ask about all of them at once.
        let asks = children
            .iter()
            .rev()
            .map(|&w| Ok((conn.get_window_attributes(w)?, conn.get_geometry(w)?)))
            .collect::<Result<Vec<_>, X11Broken>>()?;
        let mut stack = Vec::with_capacity(asks.len());
        for (attrs, geometry) in asks {
            // A window that went away in between is passed over.
            let (Ok(attrs), Ok(g)) = (attrs.reply(), geometry.reply()) else {
                continue;
            };
            if attrs.map_state == MapState::VIEWABLE {
                let rect = (g.x, g.y, g.width, g.height, g.border_width);
                stack.push((attrs.override_redirect, rect));
            }
        }
        Ok(covered_from_top(&stack, self.root_size))
    }
}

/// Whether, going down a stack of viewable windows given as (override-redirect, rectangle)
/// from the top, an override-redirect window over the root comes before any managed window.
fn covered_from_top(stack: &[(bool, Rect)], size: (u16, u16)) -> bool {
    for &(override_redirect, rect) in stack {
        if !override_redirect {
            return false;
        }
        if covers_root(rect, size) {
            return true;
        }
    }
    false
}

/// A window's `x`, `y`, width, height and border width.
type Rect = (i16, i16, u16, u16, u16);

/// Whether a window covers a root of `size`, leaving at most a sliver at each edge: a locker
/// may stop a pixel short of the edges (xsecurelock's window under the composite overlay does).
fn covers_root((x, y, width, height, border): Rect, size: (u16, u16)) -> bool {
    let border = i32::from(border) * 2;
    let (x, y) = (i32::from(x), i32::from(y));
    let (w, h) = (i32::from(size.0), i32::from(size.1));
    let (slack_x, slack_y) = ((w / 100).max(2), (h / 100).max(2));
    x <= slack_x
        && y <= slack_y
        && x + i32::from(width) + border >= w - slack_x
        && y + i32::from(height) + border >= h - slack_y
}

/// Whether one of [`WAYLAND_LOCKERS`] runs as this user.
fn wayland_locker_running() -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return false;
    };
    let Ok(uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) else {
        return false;
    };
    procs.flatten().any(|entry| {
        let path = entry.path();
        let is_pid = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
        is_pid
            && std::fs::read_to_string(path.join("comm"))
                .is_ok_and(|comm| WAYLAND_LOCKERS.contains(&comm.trim_end()))
            && entry.metadata().is_ok_and(|m| m.uid() == uid)
    })
}

/// Whether a MIT-SCREEN-SAVER state means the screen saver shows.
fn saver_on(state: u8) -> bool {
    let state = screensaver::State::from(state);
    state == screensaver::State::ON || state == screensaver::State::CYCLE
}

/// A method call that starts no service to answer it.
fn quiet_call(dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call(dest, path, iface, member, body);
    call.flags |= NO_AUTO_START;
    call
}

fn connect(address: &str) -> Option<Bus> {
    Bus::connect(address, Box::new(|_| {})).ok()
}

fn desktop() -> &'static Desktop {
    static DESKTOP: OnceLock<Desktop> = OnceLock::new();
    DESKTOP.get_or_init(polter_desktop::detect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_source_that_says_so_covers_the_screen() {
        assert!(!Look::default().covered());
        let off = Look {
            session_locked: Some(false),
            saver_active: Some(false),
            gnome_saver_active: None,
            x11_saver_on: Some(false),
            xscreensaver_on: Some(false),
            x11_locker: Some(false),
            wayland_locker: Some(false),
        };
        assert!(!off.covered());
        assert!(Look {
            x11_locker: Some(true),
            ..off
        }
        .covered());
        assert!(Look {
            xscreensaver_on: Some(true),
            ..off
        }
        .covered());
        assert!(Look {
            wayland_locker: Some(true),
            ..off
        }
        .covered());
        assert!(Look {
            session_locked: Some(true),
            ..off
        }
        .covered());
        assert!(Look {
            gnome_saver_active: Some(true),
            ..off
        }
        .covered());
        assert!(Look {
            x11_saver_on: Some(true),
            ..Look::default()
        }
        .covered());
    }

    #[test]
    fn the_x_screen_saver_shows_when_on_or_cycling() {
        assert!(saver_on(1));
        assert!(saver_on(2));
        assert!(!saver_on(0));
        assert!(!saver_on(3));
    }

    #[test]
    fn only_a_window_over_the_whole_root_covers_it() {
        let root = (1280, 720);
        assert!(covers_root((0, 0, 1280, 720, 0), root));
        assert!(covers_root((-1, -1, 1280, 720, 1), root));
        assert!(covers_root((-10, -10, 4000, 3000, 0), root));
        assert!(covers_root((1, 1, 1278, 718, 0), root));
        assert!(!covers_root((0, 0, 1280, 700, 0), root));
        assert!(!covers_root((20, 0, 1280, 720, 0), root));
        assert!(!covers_root((100, 100, 200, 300, 1), root));
    }

    #[test]
    fn a_locker_counts_only_above_every_managed_window() {
        let root = (1280, 720);
        let full = (0, 0, 1280, 720, 0);
        let menu = (10, 10, 200, 300, 1);
        assert!(covered_from_top(&[(true, full)], root));
        // A prompt on top of the locker.
        assert!(covered_from_top(&[(true, menu), (true, full)], root));
        // A menu over an ordinary window, and a menu alone.
        assert!(!covered_from_top(&[(true, menu), (false, full)], root));
        assert!(!covered_from_top(&[(true, menu)], root));
        // A fullscreen managed window.
        assert!(!covered_from_top(&[(false, full)], root));
        assert!(!covered_from_top(&[], root));
    }

    #[test]
    fn a_failed_connection_is_tried_again_only_after_a_while() {
        let mut lazy: Lazy<u32> = Lazy::default();
        let mut tries = 0;
        assert!(lazy
            .get(|| {
                tries += 1;
                None
            })
            .is_none());
        assert!(lazy
            .get(|| {
                tries += 1;
                Some(1)
            })
            .is_none());
        assert_eq!(tries, 1);
        lazy.failed_at = Some(Instant::now() - RETRY_AFTER);
        assert_eq!(lazy.get(|| Some(7)), Some(&7));
        assert_eq!(lazy.get(|| Some(8)), Some(&7));
        lazy.drop_broken();
        assert!(lazy.get(|| Some(9)).is_none());
    }

    #[test]
    fn a_look_never_waits_for_the_buses() {
        let started = Instant::now();
        let first = screen_covered();
        assert!(started.elapsed() < Duration::from_millis(50));
        // Without a session the answer stays "not covered".
        let deadline = Instant::now() + Duration::from_secs(5);
        while watch().memo.lock().unwrap().at.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!first);
    }
}
