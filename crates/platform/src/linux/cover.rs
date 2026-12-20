//! Whether the session's screen is covered: locked, or showing the screen saver. A shared window
//! cannot be seen or typed into then; the lock screen or screen saver covers every display.
//!
//! Sources, any of which says covered:
//! - logind's `LockedHint` of the user's session on the system bus (set by GNOME, KDE and most
//!   lockers);
//! - `GetActive` of `org.freedesktop.ScreenSaver` (KDE, Xfce and others) and of
//!   `org.gnome.ScreenSaver` on the session bus;
//! - on X11, the MIT-SCREEN-SAVER state.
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
use x11rb::rust_connection::RustConnection;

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
}

impl Look {
    /// Covered when any source says so.
    fn covered(&self) -> bool {
        [
            self.session_locked,
            self.saver_active,
            self.gnome_saver_active,
            self.x11_saver_on,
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
    x11: Lazy<RustConnection>,
}

impl Sources {
    fn look(&mut self) -> bool {
        Look {
            session_locked: self.session_locked(),
            saver_active: self.saver_active(
                "org.freedesktop.ScreenSaver",
                "/org/freedesktop/ScreenSaver",
            ),
            gnome_saver_active: self
                .saver_active("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
            x11_saver_on: self.x11_saver_on(),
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

    /// Whether the X screen saver is on.
    fn x11_saver_on(&mut self) -> Option<bool> {
        if !matches!(desktop(), Desktop::X11) {
            return None;
        }
        let conn = self.x11.get(connect_x11)?;
        let root = conn.setup().roots.first()?.root;
        match conn.screensaver_query_info(root).map(|c| c.reply()) {
            Ok(Ok(info)) => Some(saver_on(info.state)),
            _ => {
                self.x11.drop_broken();
                None
            }
        }
    }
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

fn connect_x11() -> Option<RustConnection> {
    let (conn, _) = x11rb::connect(None).ok()?;
    conn.extension_information(screensaver::X11_EXTENSION_NAME)
        .ok()??;
    Some(conn)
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
        };
        assert!(!off.covered());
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
