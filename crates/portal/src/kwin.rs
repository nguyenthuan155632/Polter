//! Virtual displays of KDE Plasma (KWin 6), which the portal offers only behind a question at
//! the computer and at a size of its own: KWin's screencast protocol
//! (`zkde_screencast_unstable_v1` `stream_virtual_output`) makes an output of any size and a
//! PipeWire stream of it, and its fake input protocol (`org_kde_kwin_fake_input`) puts the
//! pointer on it.
//!
//! Both protocols are restricted: KWin offers them only to a program whose installed `.desktop`
//! file starts its `Exec` line with the program's own path and lists them in
//! `X-KDE-Wayland-Interfaces`. KWin streams only while it composites with OpenGL.
//!
//! The output lives as long as its stream object and this process's Wayland connection, so
//! [`VirtualOutput`] keeps both; KWin removes the output when the host ends, also when it dies.

use std::collections::HashSet;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1,
};

use crate::dbus::{lock, Bus, Message, Value, CALL_TIMEOUT};
use crate::pipewire::Capture;
use crate::{CaptureEvent, CursorUpdate, Error, Frame};

const SCREENCAST: &str = "zkde_screencast_unstable_v1";
/// `stream_virtual_output` came with version 2, its description with version 4.
const VIRTUAL_SINCE: u32 = 2;
const DESCRIPTION_SINCE: u32 = 4;
/// `pointer_motion_absolute` came with version 3.
const ABSOLUTE_SINCE: u32 = 3;
/// The cursor travels as stream metadata.
const POINTER_METADATA: u32 = 4;
/// How long KWin gets to make the output and its stream.
const SETTLE: Duration = Duration::from_secs(5);
/// How often the event thread looks whether it should stop.
const POLL_MS: i32 = 200;

/// Whether KWin makes virtual outputs for this process: it offers the screencast protocol here
/// and composites with OpenGL (with QPainter it refuses every stream). Asks KWin each time.
pub fn virtual_available() -> bool {
    let offered = Connection::connect_to_env()
        .ok()
        .and_then(|conn| registry_queue_init::<Probe>(&conn).ok())
        .is_some_and(|(globals, _)| {
            globals.contents().with_list(|list| {
                list.iter()
                    .any(|g| g.interface == SCREENCAST && g.version >= VIRTUAL_SINCE)
            })
        });
    offered && compositing_type().is_some_and(|t| opengl(&t))
}

/// Whether KWin's compositing type (`gl2`, `gles`, `qpainter`, `none`) is OpenGL.
fn opengl(kind: &str) -> bool {
    kind.starts_with("gl")
}

/// KWin's compositing type, from `org.kde.kwin.Compositing` on the session bus.
fn compositing_type() -> Option<String> {
    let bus = Bus::session(Box::new(|_| {})).ok()?;
    let reply = bus.call(
        Message::call(
            "org.kde.KWin",
            "/Compositor",
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![
                Value::str("org.kde.kwin.Compositing"),
                Value::str("compositingType"),
            ],
        ),
        CALL_TIMEOUT,
    );
    bus.close();
    reply
        .ok()?
        .arg(0)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Registry contents only, for [`virtual_available`].
struct Probe;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

type Sink = Box<dyn FnMut(CaptureEvent) + Send>;

/// What the stream last showed, for viewers that join later (an idle output sends no frames).
#[derive(Default)]
struct Viewers {
    sinks: Vec<(u64, Sink)>,
    size: Option<(u32, u32)>,
    frame: Option<Frame>,
    cursor: Option<CursorUpdate>,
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
            CaptureEvent::Frame(f) => v.frame = Some(f.clone()),
            CaptureEvent::Resized { width, height, .. } => {
                v.size = Some((*width, *height));
                v.frame = None;
            }
            CaptureEvent::Cursor(c) => {
                let shape = c
                    .shape
                    .clone()
                    .or_else(|| v.cursor.as_mut().and_then(|p| p.shape.take()));
                v.cursor = Some(CursorUpdate { shape, ..c.clone() });
            }
            CaptureEvent::Ended(e) => v.ended = Some(e.clone()),
            // The virtual output's stream is started for shared memory only.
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

/// What the stream object reports.
enum StreamNews {
    Created(u32),
    Failed(String),
    Closed,
}

/// State of the Wayland event thread.
struct State {
    /// Every output: its global name and connector name, once KWin sent it.
    outputs: Vec<(u32, wl_output::WlOutput, Option<String>)>,
    news: mpsc::Sender<StreamNews>,
    shared: Arc<Shared>,
}

impl State {
    fn connectors(&self) -> HashSet<String> {
        self.outputs
            .iter()
            .filter_map(|(_, _, n)| n.clone())
            .collect()
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == wl_output::WlOutput::interface().name && version >= 4 => {
                let output = registry.bind(name, 4, qh, name);
                state.outputs.push((name, output, None));
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.retain(|(n, o, _)| {
                    if *n == name {
                        o.release();
                    }
                    *n != name
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(entry) = state.outputs.iter_mut().find(|(n, _, _)| n == global) {
                entry.2 = Some(name);
            }
        }
    }
}

impl Dispatch<ZkdeScreencastUnstableV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastUnstableV1,
        _: <ZkdeScreencastUnstableV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let news = match event {
            zkde_screencast_stream_unstable_v1::Event::Created { node } => {
                StreamNews::Created(node)
            }
            zkde_screencast_stream_unstable_v1::Event::Failed { error } => {
                StreamNews::Failed(error)
            }
            zkde_screencast_stream_unstable_v1::Event::Closed => {
                state.shared.end(Error::SessionClosed);
                StreamNews::Closed
            }
            _ => return,
        };
        let _ = state.news.send(news);
    }
}

impl Dispatch<OrgKdeKwinFakeInput, ()> for State {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinFakeInput,
        _: <OrgKdeKwinFakeInput as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Runs the queue's events until `stop` is set or the connection fails.
fn pump(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        if queue.dispatch_pending(state).is_err() || conn.flush().is_err() {
            break;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut fd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut fd, 1, POLL_MS) };
        if ready > 0 {
            if guard.read().is_err() {
                break;
            }
        } else if ready < 0
            && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            break;
        }
    }
}

/// Runs the queue until `done` gives a value or `SETTLE` passed.
fn wait<T>(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    mut done: impl FnMut(&mut State) -> Option<T>,
) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(v) = done(state) {
            return Some(v);
        }
        if started.elapsed() >= SETTLE {
            return None;
        }
        conn.flush().ok()?;
        queue.roundtrip(state).ok()?;
        if let Some(v) = done(state) {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

static VIEWER_IDS: AtomicU64 = AtomicU64::new(1);
static OUTPUTS: Mutex<Vec<Weak<VirtualOutput>>> = Mutex::new(Vec::new());

/// A virtual output of KWin; removed by [`VirtualOutput::close`] or when dropped.
pub struct VirtualOutput {
    conn: Connection,
    stream: ZkdeScreencastStreamUnstableV1,
    fake_input: Option<OrgKdeKwinFakeInput>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    connector: String,
    size: (u32, u32),
    scale: f64,
    capture: Mutex<Option<Capture>>,
    shared: Arc<Shared>,
}

/// Viewing a virtual output; dropping it stops the events.
pub struct Viewer {
    output: Weak<VirtualOutput>,
    id: u64,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if let Some(o) = self.output.upgrade() {
            lock(&o.shared.viewers)
                .sinks
                .retain(|(id, _)| *id != self.id);
        }
    }
}

/// The virtual output on connector `connector`, if this process made it.
pub fn virtual_output(connector: &str) -> Option<Arc<VirtualOutput>> {
    let mut list = lock(&OUTPUTS);
    list.retain(|o| o.strong_count() > 0);
    list.iter()
        .filter_map(Weak::upgrade)
        .find(|o| o.connector == connector && !o.is_closed())
}

fn wayland_error(e: impl std::fmt::Display) -> Error {
    Error::Portal(format!("Cannot talk to KWin: {e}"))
}

impl VirtualOutput {
    /// Makes an output named `name` (KWin calls it `Virtual-<name>`) of `width` x `height`
    /// logical pixels at `scale`, described as `description` in the display settings.
    pub fn open(
        name: &str,
        description: &str,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<Arc<VirtualOutput>, Error> {
        let conn = Connection::connect_to_env().map_err(wayland_error)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(wayland_error)?;
        let qh = queue.handle();
        let shared = Arc::new(Shared {
            viewers: Mutex::new(Viewers::default()),
            closed: AtomicBool::new(false),
        });
        let (news_tx, news_rx) = mpsc::channel();
        let mut state = State {
            outputs: Vec::new(),
            news: news_tx,
            shared: Arc::clone(&shared),
        };
        let registry = globals.registry();
        for g in globals.contents().clone_list() {
            if g.interface == wl_output::WlOutput::interface().name && g.version >= 4 {
                let output = registry.bind(g.name, 4, &qh, g.name);
                state.outputs.push((g.name, output, None));
            }
        }
        queue.roundtrip(&mut state).map_err(wayland_error)?;
        let before = state.connectors();
        let screencast: ZkdeScreencastUnstableV1 = globals
            .bind(&qh, VIRTUAL_SINCE..=DESCRIPTION_SINCE, ())
            .map_err(|_| {
                Error::Portal(
                    "KWin does not let this program make virtual displays (its screencast \
                     protocol needs the installed polter.desktop)"
                        .into(),
                )
            })?;
        let fake_input: Option<OrgKdeKwinFakeInput> =
            globals.bind(&qh, ABSOLUTE_SINCE..=4, ()).ok();
        if let Some(f) = &fake_input {
            f.authenticate(
                "Polter".into(),
                "Moves the pointer on its virtual display".into(),
            );
        }
        let side = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let stream = if screencast.version() >= DESCRIPTION_SINCE {
            screencast.stream_virtual_output_with_description(
                name.into(),
                description.into(),
                side(width),
                side(height),
                scale,
                POINTER_METADATA,
                &qh,
                (),
            )
        } else {
            screencast.stream_virtual_output(
                name.into(),
                side(width),
                side(height),
                scale,
                POINTER_METADATA,
                &qh,
                (),
            )
        };
        let news = wait(&conn, &mut queue, &mut state, |_| news_rx.try_recv().ok());
        let node = match news {
            Some(StreamNews::Created(node)) => node,
            Some(StreamNews::Failed(why)) => {
                return Err(Error::Portal(format!(
                    "KWin did not make the virtual display: {why}"
                )))
            }
            Some(StreamNews::Closed) | None => {
                stream.close();
                let _ = conn.flush();
                return Err(Error::Portal(
                    "KWin made no stream for the virtual display".into(),
                ));
            }
        };
        let connector = wait(&conn, &mut queue, &mut state, |s| {
            s.connectors().into_iter().find(|c| !before.contains(c))
        });
        let Some(connector) = connector else {
            stream.close();
            let _ = conn.flush();
            return Err(Error::Portal(
                "KWin did not show the virtual display".into(),
            ));
        };
        let sink_shared = Arc::clone(&shared);
        let capture = crate::pipewire::daemon_socket().and_then(|fd| {
            Capture::start(fd, node, true, Box::new(move |e| sink_shared.deliver(e)))
        });
        let capture = match capture {
            Ok(c) => c,
            Err(e) => {
                stream.close();
                let _ = conn.flush();
                return Err(e);
            }
        };
        screencast.destroy();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_conn = conn.clone();
        let thread = std::thread::Builder::new()
            .name("kwin-virtual".into())
            .spawn(move || {
                pump(&thread_conn, &mut queue, &mut state, &thread_stop);
                state.shared.end(Error::SessionClosed);
            })
            .map_err(|e| Error::Portal(format!("cannot start a thread: {e}")))?;
        let output = Arc::new(VirtualOutput {
            conn,
            stream,
            fake_input,
            stop,
            thread: Mutex::new(Some(thread)),
            connector,
            size: (width, height),
            scale,
            capture: Mutex::new(Some(capture)),
            shared,
        });
        lock(&OUTPUTS).push(Arc::downgrade(&output));
        Ok(output)
    }

    /// Connector name KWin gave the output.
    pub fn connector(&self) -> &str {
        &self.connector
    }

    /// Logical size asked for.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Scale asked for.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Whether the output is gone (closed here, or ended by KWin).
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// Sends the stream's events to `sink` (on PipeWire's thread), starting with the last
    /// size, picture and cursor.
    pub fn view(self: &Arc<Self>, mut sink: Sink) -> Viewer {
        let id = VIEWER_IDS.fetch_add(1, Ordering::SeqCst);
        let mut v = lock(&self.shared.viewers);
        if let Some(e) = v.ended.clone() {
            sink(CaptureEvent::Ended(e));
        } else {
            if let Some((width, height)) = v.size {
                sink(CaptureEvent::Resized {
                    stream: 0,
                    width,
                    height,
                });
            }
            if let Some(f) = v.frame.clone() {
                sink(CaptureEvent::Frame(f));
            }
            if let Some(c) = v.cursor.clone() {
                sink(CaptureEvent::Cursor(c));
            }
        }
        v.sinks.push((id, sink));
        Viewer {
            output: Arc::downgrade(self),
            id,
        }
    }

    /// Moves the pointer to `(x, y)` in the desktop's logical coordinates.
    pub fn pointer_to(&self, x: f64, y: f64) -> Result<(), Error> {
        if self.is_closed() {
            return Err(Error::SessionClosed);
        }
        let input = self.fake_input.as_ref().ok_or_else(|| {
            Error::Portal("KWin does not let this program move the pointer".into())
        })?;
        input.pointer_motion_absolute(x, y);
        self.conn.flush().map_err(wayland_error)
    }

    /// Removes the output.
    pub fn close(&self) {
        drop(lock(&self.capture).take());
        if !self.shared.closed.load(Ordering::SeqCst) {
            self.stream.close();
            if let Some(f) = &self.fake_input {
                if f.version() >= 5 {
                    f.destroy();
                }
            }
            let _ = self.conn.flush();
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = lock(&self.thread).take() {
            let _ = t.join();
        }
        self.shared.end(Error::SessionClosed);
    }
}

impl Drop for VirtualOutput {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opengl_compositing_streams() {
        assert!(opengl("gl2"));
        assert!(opengl("gles"));
        assert!(!opengl("qpainter"));
        assert!(!opengl("none"));
    }
}
