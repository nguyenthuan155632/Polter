//! Protocol tests against a mock xdg-desktop-portal on a private dbus-daemon.
//!
//! The mock answers like xdg-desktop-portal does (Request objects with Response signals,
//! session handles, file descriptors for clipboard data) and records every call, so the tests
//! can check what the crate sends and how it reacts to each answer. Needs `dbus-daemon`.
#![cfg(target_os = "linux")]

use polter_portal::dbus::{Bus, Incoming, Message, Value};
use polter_portal::{Error, Event, Options, Progress, Session};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SESSION_PATH: &str = "/org/freedesktop/portal/desktop/session/1_1/mock";

/// Tests change DBUS_SESSION_BUS_ADDRESS, so they run one at a time.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct Daemon {
    child: Child,
    address: String,
}

impl Daemon {
    fn start() -> Daemon {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("polter-portal-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("bus");
        let conf = dir.join("bus.conf");
        std::fs::write(
            &conf,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path={}</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"#,
                socket.display()
            ),
        )
        .unwrap();
        let child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", conf.display()))
            .arg("--nofork")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon must be installed for these tests");
        let address = format!("unix:path={}", socket.display());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
        Daemon { child, address }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Node id, position, size.
type MockStream = (u32, (i32, i32), (i32, i32));
/// What `open` returns: the session, the events it reported, the progress it reported.
type Opened = (
    Result<Session, Error>,
    Arc<Mutex<Vec<Event>>>,
    Vec<Progress>,
);

/// How the mock answers.
#[derive(Clone)]
struct Config {
    rd_version: u32,
    cursor_modes: u32,
    has_remote_desktop: bool,
    has_clipboard: bool,
    /// Start: Some(code) answers with it, None never answers.
    start_response: Option<u32>,
    devices: u32,
    restore_token: Option<String>,
    streams: Vec<MockStream>,
    /// The focused application pastes on Ctrl+Shift+V (a terminal); else only on Ctrl+V.
    paste_with_shift: bool,
    /// A clipboard manager fetches every new clipboard content at once.
    clipboard_watcher: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            rd_version: 2,
            cursor_modes: 7,
            has_remote_desktop: true,
            has_clipboard: true,
            start_response: Some(0),
            devices: 3,
            restore_token: Some("token-2".into()),
            streams: vec![(44, (0, 0), (1920, 1080)), (45, (1920, 0), (1280, 720))],
            paste_with_shift: true,
            clipboard_watcher: false,
        }
    }
}

#[derive(Default)]
struct Record {
    calls: Vec<(String, Vec<Value>)>,
    pasted: Vec<String>,
    shift_down: bool,
}

struct Mock {
    bus: Bus,
    record: Arc<Mutex<Record>>,
}

fn request_path(sender: &str, token: &str) -> String {
    format!(
        "{PATH}/request/{}/{token}",
        sender.trim_start_matches(':').replace('.', "_")
    )
}

impl Mock {
    fn start(address: &str, config: Config) -> Mock {
        let record = Arc::new(Mutex::new(Record::default()));
        let bus_cell: Arc<OnceLock<Bus>> = Arc::new(OnceLock::new());
        let (rec, cell) = (Arc::clone(&record), Arc::clone(&bus_cell));
        let bus = Bus::connect(
            address,
            Box::new(move |incoming| {
                if let Incoming::Call(call) = incoming {
                    if let Some(bus) = cell.get() {
                        handle(bus, &config, &rec, call);
                    }
                }
            }),
        )
        .unwrap();
        let _ = bus_cell.set(bus.clone());
        // Replace an earlier mock that is still going away.
        bus.daemon("RequestName", vec![Value::str(DEST), Value::U32(3)])
            .unwrap();
        Mock { bus, record }
    }

    fn calls(&self, member: &str) -> Vec<Vec<Value>> {
        self.record
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(m, _)| m == member)
            .map(|(_, a)| a.clone())
            .collect()
    }

    fn members(&self) -> Vec<String> {
        self.record
            .lock()
            .unwrap()
            .calls
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    fn signal(&self, path: &str, iface: &str, member: &str, body: Vec<Value>) {
        self.bus
            .send(&Message::signal(path, iface, member, body))
            .unwrap();
    }
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let (r, w) = std::os::unix::net::UnixStream::pair().unwrap();
    (OwnedFd::from(r), OwnedFd::from(w))
}

fn handle(bus: &Bus, config: &Config, rec: &Arc<Mutex<Record>>, call: Message) {
    let member = call.member.clone().unwrap_or_default();
    let iface = call.interface.clone().unwrap_or_default();
    rec.lock()
        .unwrap()
        .calls
        .push((member.clone(), call.body.clone()));
    let sender = call.sender.clone().unwrap_or_default();
    let respond = |options_at: usize, code: u32, results: Value| {
        let token = call
            .arg(options_at)
            .and_then(|o| o.get("handle_token"))
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_string();
        let path = request_path(&sender, &token);
        bus.reply(&call, vec![Value::Path(path.clone())], vec![])
            .unwrap();
        let mut signal = Message::signal(
            &path,
            "org.freedesktop.portal.Request",
            "Response",
            vec![Value::U32(code), results],
        );
        signal.destination = Some(sender.clone());
        bus.send(&signal).unwrap();
    };
    let empty = || Value::dict(Vec::<(String, Value)>::new());
    match (iface.as_str(), member.as_str()) {
        ("org.freedesktop.DBus.Properties", "Get") => {
            let i = call.arg(0).and_then(Value::as_str).unwrap_or_default();
            let p = call.arg(1).and_then(Value::as_str).unwrap_or_default();
            let value = match (i, p) {
                ("org.freedesktop.portal.RemoteDesktop", "version")
                    if config.has_remote_desktop =>
                {
                    Some(Value::U32(config.rd_version))
                }
                ("org.freedesktop.portal.ScreenCast", "version") => Some(Value::U32(5)),
                ("org.freedesktop.portal.ScreenCast", "AvailableCursorModes") => {
                    Some(Value::U32(config.cursor_modes))
                }
                ("org.freedesktop.portal.ScreenCast", "AvailableSourceTypes") => {
                    Some(Value::U32(7))
                }
                ("org.freedesktop.portal.Clipboard", "version") if config.has_clipboard => {
                    Some(Value::U32(1))
                }
                _ => None,
            };
            match value {
                Some(v) => bus.reply(&call, vec![Value::variant(v)], vec![]).unwrap(),
                None => bus
                    .reply_error(
                        &call,
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        &format!("No such interface “{i}”"),
                    )
                    .unwrap(),
            }
        }
        (_, "CreateSession") => respond(
            0,
            0,
            Value::dict([("session_handle", Value::str(SESSION_PATH))]),
        ),
        (_, "SelectDevices") | (_, "SelectSources") => respond(1, 0, empty()),
        (_, "Start") => match config.start_response {
            Some(0) => {
                let streams = Value::Array(
                    "(ua{sv})".into(),
                    config
                        .streams
                        .iter()
                        .map(|&(id, (x, y), (w, h))| {
                            Value::Struct(vec![
                                Value::U32(id),
                                Value::dict([
                                    (
                                        "position",
                                        Value::Struct(vec![Value::I32(x), Value::I32(y)]),
                                    ),
                                    ("size", Value::Struct(vec![Value::I32(w), Value::I32(h)])),
                                    ("source_type", Value::U32(1)),
                                ]),
                            ])
                        })
                        .collect(),
                );
                let mut results = vec![
                    ("devices", Value::U32(config.devices)),
                    ("streams", streams),
                    ("clipboard_enabled", Value::Bool(config.has_clipboard)),
                ];
                if let Some(t) = &config.restore_token {
                    results.push(("restore_token", Value::str(t)));
                }
                respond(2, 0, Value::dict(results));
            }
            Some(code) => respond(2, code, empty()),
            None => {
                // Leave the question open: reply with the handle only.
                let token = call
                    .arg(2)
                    .and_then(|o| o.get("handle_token"))
                    .and_then(Value::as_str)
                    .unwrap_or("none")
                    .to_string();
                bus.reply(
                    &call,
                    vec![Value::Path(request_path(&sender, &token))],
                    vec![],
                )
                .unwrap();
            }
        },
        ("org.freedesktop.portal.ScreenCast", "OpenPipeWireRemote") => bus
            .reply_error(
                &call,
                "org.freedesktop.portal.Error.Failed",
                "no PipeWire in the mock",
            )
            .unwrap(),
        ("org.freedesktop.portal.Clipboard", "SetSelection") => {
            bus.reply(&call, vec![], vec![]).unwrap();
            let mut s = Message::signal(
                PATH,
                "org.freedesktop.portal.Clipboard",
                "SelectionOwnerChanged",
                vec![
                    Value::path(SESSION_PATH),
                    Value::dict([
                        (
                            "mime_types",
                            call.arg(1)
                                .and_then(|o| o.get("mime_types"))
                                .cloned()
                                .unwrap_or(Value::strings(Vec::<String>::new())),
                        ),
                        ("session_is_owner", Value::Bool(true)),
                    ]),
                ],
            );
            s.destination = Some(sender.clone());
            bus.send(&s).unwrap();
            if config.clipboard_watcher {
                let mut fetch = Message::signal(
                    PATH,
                    "org.freedesktop.portal.Clipboard",
                    "SelectionTransfer",
                    vec![
                        Value::path(SESSION_PATH),
                        Value::str("text/plain;charset=utf-8"),
                        Value::U32(76),
                    ],
                );
                fetch.destination = Some(sender.clone());
                bus.send(&fetch).unwrap();
            }
        }
        ("org.freedesktop.portal.Clipboard", "SelectionWrite") => {
            let (r, w) = pipe();
            bus.reply(&call, vec![Value::Fd(0)], vec![w]).unwrap();
            let rec = Arc::clone(rec);
            std::thread::spawn(move || {
                let mut text = String::new();
                let mut f = std::fs::File::from(r);
                let _ = f.read_to_string(&mut text);
                rec.lock().unwrap().pasted.push(text);
            });
        }
        ("org.freedesktop.portal.Clipboard", "SelectionRead") => {
            let (r, w) = pipe();
            bus.reply(&call, vec![Value::Fd(0)], vec![r]).unwrap();
            std::thread::spawn(move || {
                let mut f = std::fs::File::from(w);
                let _ = f.write_all("chép từ máy".as_bytes());
            });
        }
        ("org.freedesktop.portal.RemoteDesktop", "NotifyKeyboardKeysym") => {
            if !call.no_reply() {
                bus.reply(&call, vec![], vec![]).unwrap();
            }
            // An application pastes when its paste shortcut comes: ask for the text.
            let sym = call.arg(2).and_then(Value::as_i32);
            let down = call.arg(3).and_then(Value::as_u32) == Some(1);
            let shift = {
                let mut r = rec.lock().unwrap();
                if sym == Some(0xffe1) {
                    r.shift_down = down;
                }
                r.shift_down
            };
            let pressed_v = sym == Some(0x76) && down && shift == config.paste_with_shift;
            if pressed_v {
                let mut s = Message::signal(
                    PATH,
                    "org.freedesktop.portal.Clipboard",
                    "SelectionTransfer",
                    vec![
                        Value::path(SESSION_PATH),
                        Value::str("text/plain;charset=utf-8"),
                        Value::U32(77),
                    ],
                );
                s.destination = Some(sender.clone());
                bus.send(&s).unwrap();
            }
        }
        _ => {
            if !call.no_reply() {
                bus.reply(&call, vec![], vec![]).unwrap();
            }
        }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.bus.close();
    }
}

trait NoReply {
    fn no_reply(&self) -> bool;
}

impl NoReply for Message {
    fn no_reply(&self) -> bool {
        self.flags & polter_portal::dbus::NO_REPLY_EXPECTED != 0
    }
}

fn open(options: &Options) -> Opened {
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    let mut progress = Vec::new();
    let s = Session::open(
        options,
        move |e| ev.lock().unwrap().push(e),
        |p| {
            progress.push(p);
            true
        },
    );
    (s, events, progress)
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn opens_with_persistence_and_parses_streams() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(&d.address, Config::default());
    let options = Options {
        restore_token: Some("token-1".into()),
        ..Options::default()
    };
    let (s, _events, progress) = open(&options);
    let s = s.unwrap();
    assert!(progress.is_empty(), "an immediate answer is not a question");
    assert_eq!(s.restore_token(), Some("token-2"));
    assert!(s.persistent() && s.input_allowed() && s.clipboard_available());
    assert!(s.cursor_as_metadata());
    let streams = s.streams();
    assert_eq!(streams.len(), 2);
    assert_eq!(
        (
            streams[1].id,
            streams[1].x,
            streams[1].width,
            streams[1].height
        ),
        (45, 1920, 1280, 720)
    );
    assert_eq!(streams[0].name, "Screen 1");

    let devices = &mock.calls("SelectDevices")[0][1];
    assert_eq!(devices.get("types").and_then(Value::as_u32), Some(3));
    assert_eq!(devices.get("persist_mode").and_then(Value::as_u32), Some(2));
    assert_eq!(
        devices.get("restore_token").and_then(Value::as_str),
        Some("token-1")
    );
    let sources = &mock.calls("SelectSources")[0][1];
    assert_eq!(sources.get("types").and_then(Value::as_u32), Some(1));
    assert_eq!(sources.get("multiple").and_then(Value::as_bool), Some(true));
    assert_eq!(sources.get("cursor_mode").and_then(Value::as_u32), Some(4));
    // The clipboard is requested before Start, as the portal requires.
    let order = mock.members();
    let pos = |m: &str| order.iter().position(|x| x == m).unwrap();
    assert!(pos("RequestClipboard") < pos("Start"));
    assert!(pos("SelectSources") < pos("Start"));
    drop(s);
    wait_for("Session.Close", || {
        mock.members().iter().any(|m| m == "Close")
    });
}

#[test]
fn input_reaches_the_portal_in_order_with_paste_for_vietnamese() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(&d.address, Config::default());
    let (s, events, _) = open(&Options::default());
    let s = s.unwrap();
    // The warm-up events for mutter come first.
    let relative = mock.calls("NotifyPointerMotion");
    assert_eq!(relative.len(), 2);
    assert_eq!(mock.calls("NotifyKeyboardKeycode")[0][2], Value::I32(194));

    s.pointer_move(45, 100.5, 5000.0).unwrap();
    s.pointer_button(polter_portal::BTN_LEFT, true).unwrap();
    s.pointer_button(polter_portal::BTN_LEFT, false).unwrap();
    s.scroll_discrete(polter_portal::Axis::Vertical, -2)
        .unwrap();
    s.scroll(0.0, 12.5).unwrap();
    s.scroll_stop().unwrap();
    s.key(30, true).unwrap();
    s.key(30, false).unwrap();
    assert_eq!(s.pointer_move(99, 1.0, 1.0), Err(Error::UnknownStream(99)));

    s.type_text("ab Việt\n").unwrap();
    let abs = mock.calls("NotifyPointerMotionAbsolute");
    assert_eq!(
        abs[0][2..],
        [Value::U32(45), Value::F64(100.5), Value::F64(719.0)]
    );
    let buttons = mock.calls("NotifyPointerButton");
    assert_eq!(buttons[0][2..], [Value::I32(0x110), Value::U32(1)]);
    assert_eq!(buttons[1][2..], [Value::I32(0x110), Value::U32(0)]);
    assert_eq!(
        mock.calls("NotifyPointerAxisDiscrete")[0][2..],
        [Value::U32(0), Value::I32(-2)]
    );
    let axis = mock.calls("NotifyPointerAxis");
    assert_eq!(axis[0][2..], [Value::F64(0.0), Value::F64(12.5)]);
    assert_eq!(
        axis[1][1].get("finish").and_then(Value::as_bool),
        Some(true)
    );

    // Keys pressed, in order: "ab Vi" as keysyms, Ctrl+Shift+V for the pasted "ệ" (taken at
    // once, as a terminal does), then "t" and Return.
    let keysyms: Vec<(i32, u32)> = mock
        .calls("NotifyKeyboardKeysym")
        .iter()
        .map(|a| (a[2].as_i32().unwrap(), a[3].as_u32().unwrap()))
        .filter(|&(_, state)| state == 1)
        .collect();
    let syms: Vec<i32> = keysyms.iter().map(|&(k, _)| k).collect();
    assert_eq!(
        syms,
        [0x61, 0x62, 0x20, 0x56, 0x69, 0xffe3, 0xffe1, 0x76, 0x74, 0xff0d]
    );
    wait_for("paste", || !mock.record.lock().unwrap().pasted.is_empty());
    assert_eq!(mock.record.lock().unwrap().pasted, ["ệ"]);
    let done = mock.calls("SelectionWriteDone");
    assert_eq!(done[0][1..], [Value::U32(77), Value::Bool(true)]);
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::ClipboardChanged { ours: true, .. })));
}

#[test]
fn paste_falls_back_to_ctrl_v_when_ctrl_shift_v_is_ignored() {
    let _g = serial();
    let d = Daemon::start();
    let config = Config {
        paste_with_shift: false,
        ..Config::default()
    };
    let mock = Mock::start(&d.address, config);
    let (s, _, _) = open(&Options::default());
    let s = s.unwrap();
    s.type_text("ữa").unwrap();
    let syms: Vec<i32> = mock
        .calls("NotifyKeyboardKeysym")
        .iter()
        .filter(|a| a[3].as_u32() == Some(1))
        .map(|a| a[2].as_i32().unwrap())
        .collect();
    assert_eq!(syms, [0xffe3, 0xffe1, 0x76, 0xffe3, 0x76, 0x61]);
    // Every key pressed was released again, Shift before the second chord.
    let all = mock.calls("NotifyKeyboardKeysym");
    let presses = all.iter().filter(|a| a[3].as_u32() == Some(1)).count();
    assert_eq!(all.len(), presses * 2);
    wait_for("paste", || !mock.record.lock().unwrap().pasted.is_empty());
    assert_eq!(mock.record.lock().unwrap().pasted, ["ữ"]);
}

#[test]
fn a_clipboard_manager_fetching_the_text_is_not_taken_for_the_paste() {
    let _g = serial();
    let d = Daemon::start();
    let config = Config {
        paste_with_shift: false,
        clipboard_watcher: true,
        ..Config::default()
    };
    let mock = Mock::start(&d.address, config);
    let (s, _, _) = open(&Options::default());
    let s = s.unwrap();
    s.type_text("ơ").unwrap();
    let syms: Vec<i32> = mock
        .calls("NotifyKeyboardKeysym")
        .iter()
        .filter(|a| a[3].as_u32() == Some(1))
        .map(|a| a[2].as_i32().unwrap())
        .collect();
    // The manager's fetch came before the shortcut, so Ctrl+V still follows Ctrl+Shift+V.
    assert_eq!(syms, [0xffe3, 0xffe1, 0x76, 0xffe3, 0x76]);
    wait_for("paste", || mock.record.lock().unwrap().pasted.len() >= 2);
}

#[test]
fn clipboard_read_and_owner_changes() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(&d.address, Config::default());
    let (s, events, _) = open(&Options::default());
    let s = s.unwrap();
    mock.signal(
        PATH,
        "org.freedesktop.portal.Clipboard",
        "SelectionOwnerChanged",
        vec![
            Value::path(SESSION_PATH),
            Value::dict([
                (
                    "mime_types",
                    Value::strings(["text/plain;charset=utf-8", "image/png"]),
                ),
                ("session_is_owner", Value::Bool(false)),
            ]),
        ],
    );
    wait_for("owner change", || s.clipboard_mime_types().len() == 2);
    assert_eq!(s.clipboard_text().unwrap().as_deref(), Some("chép từ máy"));
    assert_eq!(
        mock.calls("SelectionRead")[0][1],
        Value::str("text/plain;charset=utf-8")
    );
    assert!(events.lock().unwrap().contains(&Event::ClipboardChanged {
        mime_types: vec!["text/plain;charset=utf-8".into(), "image/png".into()],
        ours: false,
    }));
    // Another session's signal is not ours.
    mock.signal(
        PATH,
        "org.freedesktop.portal.Clipboard",
        "SelectionOwnerChanged",
        vec![
            Value::path("/org/freedesktop/portal/desktop/session/other"),
            Value::dict([("mime_types", Value::strings(["x/y"]))]),
        ],
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(s.clipboard_mime_types().len(), 2);
}

#[test]
fn old_portal_without_persistence_still_opens() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(
        &d.address,
        Config {
            rd_version: 1,
            cursor_modes: 2,
            has_clipboard: false,
            restore_token: None,
            ..Config::default()
        },
    );
    let options = Options {
        restore_token: Some("stale".into()),
        ..Options::default()
    };
    let (s, _, _) = open(&options);
    let s = s.unwrap();
    assert!(!s.persistent());
    assert_eq!(s.restore_token(), None);
    assert!(!s.cursor_as_metadata());
    assert!(!s.clipboard_available());
    let devices = &mock.calls("SelectDevices")[0][1];
    assert!(devices.get("persist_mode").is_none());
    assert!(devices.get("restore_token").is_none());
    assert_eq!(
        mock.calls("SelectSources")[0][1]
            .get("cursor_mode")
            .and_then(Value::as_u32),
        Some(2)
    );
    assert!(mock.calls("RequestClipboard").is_empty());
    assert_eq!(s.set_clipboard_text("x"), Err(Error::ClipboardUnavailable));
    // Text needing a paste cannot be typed without the clipboard; ASCII still can.
    assert!(matches!(s.type_text("đ"), Err(Error::CannotType(_))));
    s.type_text("ok").unwrap();
}

#[test]
fn refusal_and_view_only() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(
        &d.address,
        Config {
            start_response: Some(1),
            ..Config::default()
        },
    );
    let (s, events, _) = open(&Options::default());
    assert_eq!(s.err(), Some(Error::Denied));
    wait_for("Session.Close", || {
        mock.members().iter().any(|m| m == "Close")
    });
    assert!(
        events.lock().unwrap().is_empty(),
        "no events for a session never opened"
    );
    drop(mock);

    let _mock = Mock::start(
        &d.address,
        Config {
            devices: 0,
            ..Config::default()
        },
    );
    let (s, _, _) = open(&Options::default());
    let s = s.unwrap();
    assert!(!s.input_allowed());
    assert_eq!(s.key(30, true), Err(Error::InputNotAllowed));
    assert_eq!(s.pointer_move(44, 1.0, 1.0), Err(Error::InputNotAllowed));
}

#[test]
fn unanswered_question_times_out_and_is_withdrawn() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(
        &d.address,
        Config {
            start_response: None,
            ..Config::default()
        },
    );
    let options = Options {
        approval_timeout: Duration::from_millis(2500),
        ..Options::default()
    };
    let started = Instant::now();
    let (s, _, progress) = open(&options);
    assert_eq!(s.err(), Some(Error::NotApproved));
    assert!(started.elapsed() >= Duration::from_millis(2400));
    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(!progress.is_empty());
    assert!(matches!(
        progress[0],
        Progress::WaitingForApproval { seconds: 1 }
    ));
    wait_for("Request.Close and Session.Close", || {
        mock.members().iter().filter(|m| *m == "Close").count() >= 2
    });

    // The caller can give up earlier.
    let started = Instant::now();
    let s = Session::open(&Options::default(), |_| {}, |_| false);
    assert_eq!(s.err(), Some(Error::NotApproved));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn missing_portal_or_interface() {
    let _g = serial();
    let d = Daemon::start();
    // Nobody owns the portal name.
    let (s, _, _) = open(&Options::default());
    assert!(
        matches!(s.err(), Some(Error::PortalMissing(_))),
        "no portal"
    );
    // A portal without RemoteDesktop (for example only the GTK backend).
    let _mock = Mock::start(
        &d.address,
        Config {
            has_remote_desktop: false,
            ..Config::default()
        },
    );
    let (s, _, _) = open(&Options::default());
    match s.err() {
        Some(Error::PortalMissing(why)) => assert!(why.contains("RemoteDesktop"), "{why}"),
        other => panic!("{other:?}"),
    }
    let text = Error::PortalMissing("x".into()).to_string();
    assert!(text.contains("xdg-desktop-portal-gnome"));
}

#[test]
fn session_closed_by_the_desktop_or_portal_exit() {
    let _g = serial();
    let d = Daemon::start();
    let mock = Mock::start(&d.address, Config::default());
    let (s, events, _) = open(&Options::default());
    let s = s.unwrap();
    // A Closed signal for another session changes nothing.
    mock.signal(
        "/org/freedesktop/portal/desktop/session/x",
        "org.freedesktop.portal.Session",
        "Closed",
        vec![],
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(!s.is_closed());
    mock.signal(
        SESSION_PATH,
        "org.freedesktop.portal.Session",
        "Closed",
        vec![],
    );
    wait_for("closed", || s.is_closed());
    assert_eq!(events.lock().unwrap().last(), Some(&Event::Closed));
    assert_eq!(s.key(30, true), Err(Error::SessionClosed));
    assert_eq!(s.capture(44, |_| {}).err(), Some(Error::SessionClosed));
    drop(s);
    drop(mock);

    // The portal process goes away.
    let mock = Mock::start(&d.address, Config::default());
    let (s, events, _) = open(&Options::default());
    let s = s.unwrap();
    mock.bus.close();
    wait_for("closed after the portal left", || s.is_closed());
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| **e == Event::Closed)
            .count(),
        1
    );
}
