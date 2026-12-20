//! GNOME's own display interfaces, which the portal does not cover: the monitor layout and mode
//! switching of `org.gnome.Mutter.DisplayConfig`, and virtual monitors made by
//! `org.gnome.Mutter.ScreenCast` `RecordVirtual` in a session linked to an
//! `org.gnome.Mutter.RemoteDesktop` session.
//!
//! A virtual monitor lives as long as its PipeWire stream is consumed and its D-Bus session is
//! open, so [`VirtualMonitor`] keeps both for the life of the host process. Mutter makes the
//! monitor at the size the consumer asks for, and resizes it when the consumer asks again.

use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::dbus::{lock, Bus, Incoming, Message, Value, CALL_TIMEOUT};
use crate::pipewire::Capture;
use crate::session::bus_error;
use crate::{CaptureEvent, CursorUpdate, Error, Frame};

const DISPLAY_CONFIG: &str = "org.gnome.Mutter.DisplayConfig";
const DISPLAY_CONFIG_PATH: &str = "/org/gnome/Mutter/DisplayConfig";
const SCREEN_CAST: &str = "org.gnome.Mutter.ScreenCast";
const SCREEN_CAST_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const REMOTE_DESKTOP: &str = "org.gnome.Mutter.RemoteDesktop";
const REMOTE_DESKTOP_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// `ApplyMonitorsConfig` method that is not saved, so the next login has the user's layout.
const METHOD_TEMPORARY: u32 = 1;
/// Layout mode where logical monitor sizes are the mode size divided by the scale.
pub const LAYOUT_LOGICAL: u32 = 1;
/// Cursor sent as stream metadata.
const CURSOR_METADATA: u32 = 2;
/// How long Mutter gets to show a new or resized virtual monitor in its layout.
const SETTLE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

fn d_bus(handler: Box<dyn Fn(Incoming) + Send + Sync>) -> Result<Bus, Error> {
    Bus::session(handler).map_err(bus_error)
}

fn call(
    bus: &Bus,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    body: Vec<Value>,
) -> Result<Message, Error> {
    bus.call(Message::call(dest, path, iface, member, body), CALL_TIMEOUT)
        .map_err(|e| Error::Portal(format!("{member}: {e}")))
}

/// Whether the session bus has Mutter's display configuration (a GNOME session).
pub fn available() -> bool {
    let Ok(bus) = d_bus(Box::new(|_| {})) else {
        return false;
    };
    let owned = bus
        .daemon("NameHasOwner", vec![Value::str(DISPLAY_CONFIG)])
        .ok()
        .and_then(|r| r.arg(0).and_then(Value::as_bool))
        .unwrap_or(false);
    bus.close();
    owned
}

/// Whether Mutter offers virtual monitors: its ScreenCast and RemoteDesktop interfaces run.
pub fn virtual_available() -> bool {
    let Ok(bus) = d_bus(Box::new(|_| {})) else {
        return false;
    };
    let has = |name: &str| {
        bus.daemon("NameHasOwner", vec![Value::str(name)])
            .ok()
            .and_then(|r| r.arg(0).and_then(Value::as_bool))
            .unwrap_or(false)
    };
    // RecordVirtual came with ScreenCast API version 3 (GNOME 3.38 era).
    let version = call(
        &bus,
        SCREEN_CAST,
        SCREEN_CAST_PATH,
        PROPERTIES,
        "Get",
        vec![Value::str(SCREEN_CAST), Value::str("Version")],
    )
    .ok()
    .and_then(|r| r.arg(0).and_then(Value::as_i32))
    .unwrap_or(0);
    let ok = has(SCREEN_CAST) && has(REMOTE_DESKTOP) && version >= 3;
    bus.close();
    ok
}

/// One mode of a monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorMode {
    /// Mutter's id for the mode, for example `1920x1080@60.000`.
    pub id: String,
    pub width: i32,
    pub height: i32,
    /// Refresh rate in hertz.
    pub refresh: f64,
    pub preferred_scale: f64,
    pub scales: Vec<f64>,
    pub current: bool,
    pub preferred: bool,
}

/// One physical (or virtual) monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Connector name, for example `DP-1` or `Meta-0`.
    pub connector: String,
    pub modes: Vec<MonitorMode>,
}

impl Monitor {
    /// The mode in use, if the monitor is on.
    pub fn current(&self) -> Option<&MonitorMode> {
        self.modes.iter().find(|m| m.current)
    }
}

/// One logical monitor: a region of the desktop showing one or more (mirrored) monitors.
#[derive(Debug, Clone, PartialEq)]
pub struct LogicalMonitor {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    /// 0 normal, 1 to 3 turned by 90, 180, 270 degrees, 4 to 7 the same flipped.
    pub transform: u32,
    pub primary: bool,
    /// Connectors of the monitors shown.
    pub monitors: Vec<String>,
}

impl LogicalMonitor {
    /// Whether the transform turns the picture by a quarter.
    pub fn quarter_turn(&self) -> bool {
        self.transform % 2 == 1
    }
}

/// What `GetCurrentState` reports.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayState {
    /// Serial to pass back with a new configuration.
    pub serial: u32,
    pub monitors: Vec<Monitor>,
    pub logical: Vec<LogicalMonitor>,
    /// [`LAYOUT_LOGICAL`] or 2 (physical).
    pub layout_mode: u32,
}

impl DisplayState {
    /// The monitor with this connector.
    pub fn monitor(&self, connector: &str) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.connector == connector)
    }

    /// The logical monitor showing this connector.
    pub fn logical_of(&self, connector: &str) -> Option<&LogicalMonitor> {
        self.logical
            .iter()
            .find(|l| l.monitors.iter().any(|c| c == connector))
    }
}

/// Reads Mutter's current monitors and layout.
pub fn display_state() -> Result<DisplayState, Error> {
    let bus = d_bus(Box::new(|_| {}))?;
    let reply = call(
        &bus,
        DISPLAY_CONFIG,
        DISPLAY_CONFIG_PATH,
        DISPLAY_CONFIG,
        "GetCurrentState",
        vec![],
    );
    bus.close();
    parse_state(&reply?)
        .ok_or_else(|| Error::Portal("GNOME described its displays in an unknown way".into()))
}

fn parse_state(reply: &Message) -> Option<DisplayState> {
    let serial = reply.arg(0)?.as_u32()?;
    let mut monitors = Vec::new();
    for m in reply.arg(1)?.as_array()? {
        let [spec, modes, _props] = m.as_struct()? else {
            return None;
        };
        let connector = spec.as_struct()?.first()?.as_str()?.to_string();
        let mut list = Vec::new();
        for mode in modes.as_array()? {
            let [id, w, h, refresh, preferred_scale, scales, props] = mode.as_struct()? else {
                return None;
            };
            let flag = |k: &str| props.get(k).and_then(Value::as_bool).unwrap_or(false);
            list.push(MonitorMode {
                id: id.as_str()?.to_string(),
                width: w.as_i32()?,
                height: h.as_i32()?,
                refresh: refresh.as_f64()?,
                preferred_scale: preferred_scale.as_f64().unwrap_or(1.0),
                scales: scales
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
                current: flag("is-current"),
                preferred: flag("is-preferred"),
            });
        }
        monitors.push(Monitor {
            connector,
            modes: list,
        });
    }
    let mut logical = Vec::new();
    for l in reply.arg(2)?.as_array()? {
        let [x, y, scale, transform, primary, shown, _props] = l.as_struct()? else {
            return None;
        };
        logical.push(LogicalMonitor {
            x: x.as_i32()?,
            y: y.as_i32()?,
            scale: scale.as_f64()?,
            transform: transform.as_u32()?,
            primary: primary.as_bool()?,
            monitors: shown
                .as_array()?
                .iter()
                .filter_map(|s| Some(s.as_struct()?.first()?.as_str()?.to_string()))
                .collect(),
        });
    }
    let layout_mode = reply
        .arg(3)
        .and_then(|p| p.get("layout-mode"))
        .and_then(Value::as_u32)
        .unwrap_or(LAYOUT_LOGICAL);
    Some(DisplayState {
        serial,
        monitors,
        logical,
        layout_mode,
    })
}

/// One logical monitor of a configuration to apply: position, scale, transform, primary, and
/// each monitor with the id of its mode.
#[derive(Debug, Clone, PartialEq)]
pub struct LogicalConfig {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub monitors: Vec<(String, String)>,
}

/// Size a logical monitor takes on the desktop.
fn logical_size(mode: (i32, i32), scale: f64, transform: u32, layout_mode: u32) -> (i32, i32) {
    let (w, h) = if transform % 2 == 1 {
        (mode.1, mode.0)
    } else {
        mode
    };
    if layout_mode == LAYOUT_LOGICAL && scale > 0.0 {
        (
            (f64::from(w) / scale).round() as i32,
            (f64::from(h) / scale).round() as i32,
        )
    } else {
        (w, h)
    }
}

/// The current layout with monitor `connector` switched to mode `mode_id`, and monitor scale
/// `scale` when given. Logical monitors right of or below the changed one move by the change
/// in size, so the layout stays connected; a scale the new mode does not support becomes the
/// mode's preferred scale.
pub fn config_with(
    state: &DisplayState,
    connector: &str,
    mode_id: &str,
    scale: Option<f64>,
) -> Result<Vec<LogicalConfig>, String> {
    let monitor = state
        .monitor(connector)
        .ok_or("That display is not available.")?;
    let mode = monitor
        .modes
        .iter()
        .find(|m| m.id == mode_id)
        .ok_or("The display does not offer that mode.")?;
    let target = state
        .logical_of(connector)
        .ok_or("That display is turned off.")?;
    let current_mode = |c: &str| -> Option<&MonitorMode> { state.monitor(c)?.current() };
    let old_mode = current_mode(connector).ok_or("That display is turned off.")?;
    let supported =
        |s: f64| mode.scales.is_empty() || mode.scales.iter().any(|m| (m - s).abs() < 1e-3);
    let wanted = scale.unwrap_or(target.scale);
    let new_scale = if supported(wanted) {
        wanted
    } else if supported(target.scale) {
        target.scale
    } else {
        mode.preferred_scale
    };
    let (ow, oh) = logical_size(
        (old_mode.width, old_mode.height),
        target.scale,
        target.transform,
        state.layout_mode,
    );
    let (nw, nh) = logical_size(
        (mode.width, mode.height),
        new_scale,
        target.transform,
        state.layout_mode,
    );
    let (right, bottom) = (target.x + ow, target.y + oh);
    let mut out = Vec::new();
    for l in &state.logical {
        let ours = std::ptr::eq(l, target);
        let mut monitors = Vec::new();
        for c in &l.monitors {
            let id = if c == connector {
                mode.id.clone()
            } else {
                match current_mode(c) {
                    Some(m) => m.id.clone(),
                    None => continue,
                }
            };
            monitors.push((c.clone(), id));
        }
        if monitors.is_empty() {
            continue;
        }
        let (mut x, mut y) = (l.x, l.y);
        if !ours {
            if x >= right {
                x += nw - ow;
            }
            if y >= bottom {
                y += nh - oh;
            }
        }
        out.push(LogicalConfig {
            x,
            y,
            scale: if ours { new_scale } else { l.scale },
            transform: l.transform,
            primary: l.primary,
            monitors,
        });
    }
    Ok(out)
}

/// Applies a layout until it is changed again or the session ends (not saved).
pub fn apply(serial: u32, logical: &[LogicalConfig]) -> Result<(), Error> {
    let bus = d_bus(Box::new(|_| {}))?;
    let monitors = |l: &LogicalConfig| {
        Value::Array(
            "(ssa{sv})".into(),
            l.monitors
                .iter()
                .map(|(c, m)| {
                    Value::Struct(vec![
                        Value::str(c),
                        Value::str(m),
                        Value::dict(Vec::<(String, Value)>::new()),
                    ])
                })
                .collect(),
        )
    };
    let config = Value::Array(
        "(iiduba(ssa{sv}))".into(),
        logical
            .iter()
            .map(|l| {
                Value::Struct(vec![
                    Value::I32(l.x),
                    Value::I32(l.y),
                    Value::F64(l.scale),
                    Value::U32(l.transform),
                    Value::Bool(l.primary),
                    monitors(l),
                ])
            })
            .collect(),
    );
    let result = call(
        &bus,
        DISPLAY_CONFIG,
        DISPLAY_CONFIG_PATH,
        DISPLAY_CONFIG,
        "ApplyMonitorsConfig",
        vec![
            Value::U32(serial),
            Value::U32(METHOD_TEMPORARY),
            config,
            Value::dict(Vec::<(String, Value)>::new()),
        ],
    );
    bus.close();
    result.map(|_| ())
}

/// Switches monitor `connector` to mode `mode_id`, and to `scale` when given.
pub fn set_mode(connector: &str, mode_id: &str, scale: Option<f64>) -> Result<(), Error> {
    let state = display_state()?;
    let config = config_with(&state, connector, mode_id, scale).map_err(Error::Portal)?;
    apply(state.serial, &config)
}

type Sink = Box<dyn FnMut(CaptureEvent) + Send>;

/// What a virtual monitor's stream last showed, for viewers that join later (an idle monitor
/// sends no frames).
#[derive(Default)]
struct Last {
    size: Option<(u32, u32)>,
    frame: Option<Frame>,
    cursor: Option<CursorUpdate>,
}

#[derive(Default)]
struct Viewers {
    sinks: Vec<(u64, Sink)>,
    last: Last,
    ended: Option<Error>,
}

struct Shared {
    viewers: Mutex<Viewers>,
    closed: AtomicBool,
}

impl Shared {
    fn deliver(&self, event: CaptureEvent) {
        let mut v = lock(&self.viewers);
        if v.ended.is_some() {
            return;
        }
        match &event {
            CaptureEvent::Frame(f) => v.last.frame = Some(f.clone()),
            CaptureEvent::Resized { width, height, .. } => {
                v.last.size = Some((*width, *height));
                v.last.frame = None;
            }
            CaptureEvent::Cursor(c) => {
                let shape = c
                    .shape
                    .clone()
                    .or_else(|| v.last.cursor.as_mut().and_then(|p| p.shape.take()));
                v.last.cursor = Some(CursorUpdate { shape, ..c.clone() });
            }
            CaptureEvent::Ended(e) => v.ended = Some(e.clone()),
            // The virtual display's stream takes shared memory only.
            CaptureEvent::GpuFrame(_) => {}
        }
        for (_, sink) in v.sinks.iter_mut() {
            sink(event.clone());
        }
    }

    fn end(&self, why: Error) {
        self.closed.store(true, Ordering::SeqCst);
        self.deliver(CaptureEvent::Ended(why));
    }
}

static VIEWER_IDS: AtomicU64 = AtomicU64::new(1);
static MONITORS: Mutex<Vec<Weak<VirtualMonitor>>> = Mutex::new(Vec::new());

/// A virtual monitor of GNOME; removed by [`VirtualMonitor::close`] or when dropped.
pub struct VirtualMonitor {
    bus: Bus,
    session: String,
    stream_path: String,
    node: u32,
    connector: String,
    capture: Mutex<Option<Capture>>,
    size: Mutex<(u32, u32)>,
    shared: Arc<Shared>,
}

/// Viewing a virtual monitor; dropping it stops the events.
pub struct Viewer {
    monitor: Weak<VirtualMonitor>,
    id: u64,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if let Some(m) = self.monitor.upgrade() {
            lock(&m.shared.viewers)
                .sinks
                .retain(|(id, _)| *id != self.id);
        }
    }
}

/// The virtual monitor shown on connector `connector`, if this process made it.
pub fn virtual_monitor(connector: &str) -> Option<Arc<VirtualMonitor>> {
    let mut list = lock(&MONITORS);
    list.retain(|m| m.strong_count() > 0);
    list.iter()
        .filter_map(Weak::upgrade)
        .find(|m| m.connector == connector && !m.is_closed())
}

fn pipewire_socket() -> Result<OwnedFd, Error> {
    let remote = std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "pipewire-0".into());
    let path = if remote.starts_with('/') {
        remote
    } else {
        let dir = std::env::var("XDG_RUNTIME_DIR")
            .map_err(|_| Error::PipeWire("XDG_RUNTIME_DIR is not set".into()))?;
        format!("{dir}/{remote}")
    };
    std::os::unix::net::UnixStream::connect(&path)
        .map(OwnedFd::from)
        .map_err(|e| Error::PipeWire(format!("cannot reach PipeWire at {path}: {e}")))
}

/// Waits until `check` gives a value, or `SETTLE` passed.
fn settle<T>(mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(v) = check() {
            return Some(v);
        }
        if started.elapsed() >= SETTLE {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

fn connectors() -> HashSet<String> {
    display_state()
        .map(|s| s.monitors.into_iter().map(|m| m.connector).collect())
        .unwrap_or_default()
}

impl VirtualMonitor {
    /// Makes a virtual monitor of `width` x `height` pixels.
    pub fn open(width: u32, height: u32) -> Result<Arc<VirtualMonitor>, Error> {
        let before = connectors();
        let shared = Arc::new(Shared {
            viewers: Mutex::new(Viewers::default()),
            closed: AtomicBool::new(false),
        });
        let (node_tx, node_rx) = mpsc::channel::<(String, u32)>();
        let node_tx = Mutex::new(node_tx);
        let session_path: Arc<Mutex<String>> = Arc::default();
        let handler_shared = Arc::clone(&shared);
        let handler_session = Arc::clone(&session_path);
        let bus = d_bus(Box::new(move |incoming| match incoming {
            Incoming::Signal(m) => {
                let path = m.path.clone().unwrap_or_default();
                if m.member.as_deref() == Some("PipeWireStreamAdded") {
                    if let Some(node) = m.arg(0).and_then(Value::as_u32) {
                        let _ = lock(&node_tx).send((path, node));
                    }
                } else if m.member.as_deref() == Some("Closed") && *lock(&handler_session) == path {
                    handler_shared.end(Error::SessionClosed);
                }
            }
            Incoming::Call(_) => {}
            Incoming::Disconnected => handler_shared.end(Error::SessionClosed),
        }))?;
        let fail = |bus: &Bus, session: Option<&str>, e: Error| {
            if let Some(s) = session {
                let _ = call(
                    bus,
                    REMOTE_DESKTOP,
                    s,
                    &format!("{REMOTE_DESKTOP}.Session"),
                    "Stop",
                    vec![],
                );
            }
            bus.close();
            Err(e)
        };
        for sender in [SCREEN_CAST, REMOTE_DESKTOP] {
            if let Err(e) = bus.daemon(
                "AddMatch",
                vec![Value::str(&format!("type='signal',sender='{sender}'"))],
            ) {
                return fail(&bus, None, bus_error(e));
            }
        }
        let session = match call(
            &bus,
            REMOTE_DESKTOP,
            REMOTE_DESKTOP_PATH,
            REMOTE_DESKTOP,
            "CreateSession",
            vec![],
        ) {
            Ok(r) => match r.arg(0).and_then(Value::as_str) {
                Some(p) => p.to_string(),
                None => {
                    return fail(
                        &bus,
                        None,
                        Error::Portal("CreateSession returned no session".into()),
                    )
                }
            },
            Err(e) => return fail(&bus, None, e),
        };
        *lock(&session_path) = session.clone();
        let rd_session = format!("{REMOTE_DESKTOP}.Session");
        let started = (|| {
            let id = call(
                &bus,
                REMOTE_DESKTOP,
                &session,
                PROPERTIES,
                "Get",
                vec![Value::str(&rd_session), Value::str("SessionId")],
            )?;
            let id = id
                .arg(0)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Portal("the remote desktop session has no id".into()))?
                .to_string();
            let sc = call(
                &bus,
                SCREEN_CAST,
                SCREEN_CAST_PATH,
                SCREEN_CAST,
                "CreateSession",
                vec![Value::dict([(
                    "remote-desktop-session-id",
                    Value::str(&id),
                )])],
            )?;
            let sc = sc
                .arg(0)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Portal("CreateSession returned no session".into()))?
                .to_string();
            let stream = call(
                &bus,
                SCREEN_CAST,
                &sc,
                &format!("{SCREEN_CAST}.Session"),
                "RecordVirtual",
                vec![Value::dict([
                    ("cursor-mode", Value::U32(CURSOR_METADATA)),
                    ("is-platform", Value::Bool(true)),
                ])],
            )?;
            let stream = stream
                .arg(0)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Portal("RecordVirtual returned no stream".into()))?
                .to_string();
            call(&bus, REMOTE_DESKTOP, &session, &rd_session, "Start", vec![])?;
            let deadline = Instant::now() + SETTLE;
            let node = loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match node_rx.recv_timeout(left) {
                    Ok((path, node)) if path == stream => break node,
                    Ok(_) => {}
                    Err(_) => {
                        return Err(Error::Portal(
                            "GNOME made no stream for the virtual display".into(),
                        ))
                    }
                }
            };
            Ok((stream, node))
        })();
        let (stream_path, node) = match started {
            Ok(v) => v,
            Err(e) => return fail(&bus, Some(&session), e),
        };
        let sink_shared = Arc::clone(&shared);
        let capture = pipewire_socket().and_then(|fd| {
            Capture::start_sized(
                fd,
                node,
                true,
                Some((width, height)),
                Box::new(move |e| sink_shared.deliver(e)),
            )
        });
        let capture = match capture {
            Ok(c) => c,
            Err(e) => return fail(&bus, Some(&session), e),
        };
        let connector = settle(|| connectors().into_iter().find(|c| !before.contains(c)));
        let Some(connector) = connector else {
            drop(capture);
            return fail(
                &bus,
                Some(&session),
                Error::Portal("GNOME did not show the virtual display".into()),
            );
        };
        let monitor = Arc::new(VirtualMonitor {
            bus,
            session,
            stream_path,
            node,
            connector,
            capture: Mutex::new(Some(capture)),
            size: Mutex::new((width, height)),
            shared,
        });
        lock(&MONITORS).push(Arc::downgrade(&monitor));
        Ok(monitor)
    }

    /// Connector name GNOME gave the monitor.
    pub fn connector(&self) -> &str {
        &self.connector
    }

    /// PipeWire node of the monitor's stream.
    pub fn node(&self) -> u32 {
        self.node
    }

    /// Size asked for, in pixels.
    pub fn size(&self) -> (u32, u32) {
        *lock(&self.size)
    }

    /// Whether the monitor is gone (closed here, or ended by GNOME).
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst) || self.bus.is_closed()
    }

    /// Asks for a new size; true once GNOME shows the monitor at that size.
    pub fn resize(&self, width: u32, height: u32) -> bool {
        if let Some(c) = lock(&self.capture).as_ref() {
            c.resize(width, height);
        }
        *lock(&self.size) = (width, height);
        let (w, h) = (width as i32, height as i32);
        settle(|| {
            let state = display_state().ok()?;
            let m = state.monitor(&self.connector)?.current()?;
            ((m.width, m.height) == (w, h)).then_some(())
        })
        .is_some()
    }

    /// Sends the stream's events to `sink` (on PipeWire's thread), starting with the last
    /// size, picture and cursor.
    pub fn view(self: &Arc<Self>, mut sink: Sink) -> Viewer {
        let id = VIEWER_IDS.fetch_add(1, Ordering::SeqCst);
        let mut v = lock(&self.shared.viewers);
        if let Some(e) = v.ended.clone() {
            sink(CaptureEvent::Ended(e));
        } else {
            if let Some((width, height)) = v.last.size {
                sink(CaptureEvent::Resized {
                    stream: self.node,
                    width,
                    height,
                });
            }
            if let Some(f) = v.last.frame.clone() {
                sink(CaptureEvent::Frame(f));
            }
            if let Some(c) = v.last.cursor.clone() {
                sink(CaptureEvent::Cursor(c));
            }
        }
        v.sinks.push((id, sink));
        Viewer {
            monitor: Arc::downgrade(self),
            id,
        }
    }

    /// Moves the pointer to `(x, y)` in the monitor's coordinates.
    pub fn pointer_move(&self, x: f64, y: f64) -> Result<(), Error> {
        if self.is_closed() {
            return Err(Error::SessionClosed);
        }
        let (w, h) = self.size();
        let x = x.clamp(0.0, f64::from(w.max(1) - 1));
        let y = y.clamp(0.0, f64::from(h.max(1) - 1));
        self.bus
            .call_no_reply(Message::call(
                REMOTE_DESKTOP,
                &self.session,
                &format!("{REMOTE_DESKTOP}.Session"),
                "NotifyPointerMotionAbsolute",
                vec![Value::str(&self.stream_path), Value::F64(x), Value::F64(y)],
            ))
            .map_err(bus_error)
    }

    /// Removes the monitor.
    pub fn close(&self) {
        drop(lock(&self.capture).take());
        if !self.bus.is_closed() {
            let _ = call(
                &self.bus,
                REMOTE_DESKTOP,
                &self.session,
                &format!("{REMOTE_DESKTOP}.Session"),
                "Stop",
                vec![],
            );
        }
        self.shared.end(Error::SessionClosed);
        self.bus.close();
    }
}

impl Drop for VirtualMonitor {
    fn drop(&mut self) {
        self.close();
    }
}

/// Smooth scrolling as from fingers on a touchpad, through a Mutter RemoteDesktop session of
/// its own. EIS, which takes a portal session's input on GNOME, scrolls only as a wheel
/// (mutter gives its scroll events the wheel source), so applications would neither scroll by
/// pixels nor glide on after the fingers lift.
pub(crate) struct FingerScroll {
    bus: Bus,
    session: String,
}

impl FingerScroll {
    pub(crate) fn open() -> Result<FingerScroll, Error> {
        let bus = d_bus(Box::new(|_| {}))?;
        let made = (|| {
            let r = call(
                &bus,
                REMOTE_DESKTOP,
                REMOTE_DESKTOP_PATH,
                REMOTE_DESKTOP,
                "CreateSession",
                vec![],
            )?;
            let session = r
                .arg(0)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Portal("CreateSession returned no session".into()))?
                .to_string();
            let rd_session = format!("{REMOTE_DESKTOP}.Session");
            if let Err(e) = call(&bus, REMOTE_DESKTOP, &session, &rd_session, "Start", vec![]) {
                let _ = call(&bus, REMOTE_DESKTOP, &session, &rd_session, "Stop", vec![]);
                return Err(e);
            }
            Ok(session)
        })();
        match made {
            Ok(session) => Ok(FingerScroll { bus, session }),
            Err(e) => {
                bus.close();
                Err(e)
            }
        }
    }

    /// Scrolls by `(dx, dy)` (as the portal's `NotifyPointerAxis` counts them); `finish` ends
    /// the scroll, so kinetic scrolling may start.
    pub(crate) fn axis(&self, dx: f64, dy: f64, finish: bool) -> Result<(), Error> {
        // Axis flags: bit 0 finish; no source bits means fingers.
        let flags = u32::from(finish);
        self.bus
            .call_no_reply(Message::call(
                REMOTE_DESKTOP,
                &self.session,
                &format!("{REMOTE_DESKTOP}.Session"),
                "NotifyPointerAxis",
                vec![Value::F64(dx), Value::F64(dy), Value::U32(flags)],
            ))
            .map_err(bus_error)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.bus.is_closed()
    }
}

impl Drop for FingerScroll {
    fn drop(&mut self) {
        if !self.bus.is_closed() {
            let _ = call(
                &self.bus,
                REMOTE_DESKTOP,
                &self.session,
                &format!("{REMOTE_DESKTOP}.Session"),
                "Stop",
                vec![],
            );
        }
        self.bus.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(id: &str, w: i32, h: i32, current: bool, scales: &[f64]) -> MonitorMode {
        MonitorMode {
            id: id.into(),
            width: w,
            height: h,
            refresh: 60.0,
            preferred_scale: 1.0,
            scales: scales.to_vec(),
            current,
            preferred: false,
        }
    }

    fn two_side_by_side() -> DisplayState {
        DisplayState {
            serial: 7,
            monitors: vec![
                Monitor {
                    connector: "DP-1".into(),
                    modes: vec![
                        mode("2560x1440@60", 2560, 1440, true, &[1.0, 2.0]),
                        mode("1280x720@60", 1280, 720, false, &[1.0]),
                    ],
                },
                Monitor {
                    connector: "HDMI-1".into(),
                    modes: vec![mode("1920x1080@60", 1920, 1080, true, &[1.0])],
                },
            ],
            logical: vec![
                LogicalMonitor {
                    x: 0,
                    y: 0,
                    scale: 2.0,
                    transform: 0,
                    primary: true,
                    monitors: vec!["DP-1".into()],
                },
                LogicalMonitor {
                    x: 1280,
                    y: 0,
                    scale: 1.0,
                    transform: 0,
                    primary: false,
                    monitors: vec!["HDMI-1".into()],
                },
            ],
            layout_mode: LAYOUT_LOGICAL,
        }
    }

    #[test]
    fn a_new_mode_keeps_the_layout_connected() {
        let state = two_side_by_side();
        // 2560x1440 at scale 2 is 1280 wide; 1280x720 does not offer scale 2, so it gets
        // scale 1 and is still 1280 wide: the neighbour stays.
        let c = config_with(&state, "DP-1", "1280x720@60", None).unwrap();
        assert_eq!(c[0].scale, 1.0);
        assert_eq!(c[0].monitors, vec![("DP-1".into(), "1280x720@60".into())]);
        assert_eq!((c[1].x, c[1].y), (1280, 0));
        assert_eq!(
            c[1].monitors,
            vec![("HDMI-1".into(), "1920x1080@60".into())]
        );
        // Scale 1 at 2560x1440 is 2560 wide: the neighbour moves right by 1280.
        let c = config_with(&state, "DP-1", "2560x1440@60", Some(1.0)).unwrap();
        assert_eq!((c[1].x, c[1].y), (2560, 0));
        assert!(c[0].primary && !c[1].primary);
        assert!(config_with(&state, "DP-1", "640x480@60", None).is_err());
        assert!(config_with(&state, "DP-9", "1280x720@60", None).is_err());
    }

    #[test]
    fn physical_layout_and_turned_monitors_use_the_right_size() {
        assert_eq!(
            logical_size((2560, 1440), 2.0, 0, LAYOUT_LOGICAL),
            (1280, 720)
        );
        assert_eq!(logical_size((2560, 1440), 2.0, 0, 2), (2560, 1440));
        assert_eq!(
            logical_size((1920, 1080), 1.0, 1, LAYOUT_LOGICAL),
            (1080, 1920)
        );
    }

    #[test]
    fn current_state_parses() {
        let empty = || Value::dict(Vec::<(String, Value)>::new());
        let mode = Value::Struct(vec![
            Value::str("1920x1080@60.000"),
            Value::I32(1920),
            Value::I32(1080),
            Value::F64(60.0),
            Value::F64(1.0),
            Value::Array("d".into(), vec![Value::F64(1.0), Value::F64(2.0)]),
            Value::dict([("is-current", Value::Bool(true))]),
        ]);
        let spec = Value::Struct(vec![
            Value::str("Meta-0"),
            Value::str("MetaProducts Inc."),
            Value::str("MetaMonitor"),
            Value::str("0x123456"),
        ]);
        let monitor = Value::Struct(vec![
            spec.clone(),
            Value::Array("(siiddada{sv})".into(), vec![mode]),
            empty(),
        ]);
        let logical = Value::Struct(vec![
            Value::I32(0),
            Value::I32(0),
            Value::F64(1.0),
            Value::U32(0),
            Value::Bool(true),
            Value::Array("(ssss)".into(), vec![spec]),
            empty(),
        ]);
        let reply = Message {
            body: vec![
                Value::U32(3),
                Value::Array("((ssss)a(siiddada{sv})a{sv})".into(), vec![monitor]),
                Value::Array("(iiduba(ssss)a{sv})".into(), vec![logical]),
                Value::dict([("layout-mode", Value::U32(2))]),
            ],
            ..Message::call("a.b", "/a", "a.b", "c", vec![])
        };
        let s = parse_state(&reply).unwrap();
        assert_eq!(s.serial, 3);
        assert_eq!(s.layout_mode, 2);
        let m = s.monitor("Meta-0").unwrap();
        assert_eq!(m.current().unwrap().width, 1920);
        assert_eq!(m.modes[0].scales, vec![1.0, 2.0]);
        assert_eq!(
            s.logical_of("Meta-0").unwrap().monitors,
            vec!["Meta-0".to_string()]
        );
    }
}
