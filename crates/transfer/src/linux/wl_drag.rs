//! A drag source on Sway: drops files into the window under a point through the core data
//! device (`wl_data_device.start_drag`), as a person dragging them from a file manager would.
//!
//! A Wayland drag needs a pointer button held on a surface of the source client, and the
//! serial of that press. So a tiny transparent layer-shell surface (overlay layer, no
//! keyboard) is put at the start point, a virtual pointer of this connection presses there,
//! and the press's serial starts the drag of a source offering `text/uri-list`. The pointer
//! then glides to the target, waits for it to take the offer, and lets go; the target reads
//! the list and says when it is done. Every wait is bounded. Where the drag is placed comes
//! from Sway's layout tree, in layout points.

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_desktop::sway_ipc;
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use super::backend::wait_readable;
use super::files::uri_list;
use crate::cancel::CancelToken;
use crate::drag::{DragLayout, DropVerdict, RunReport, SettledCallback};
use crate::geometry::{CGPoint, CGRect, CGSize};

/// Side of the source surface, in points.
const SIDE: u32 = 8;
/// Linux evdev code of the left button.
const BTN_LEFT: u32 = 0x110;
/// Subdivisions of a point in absolute motion.
const MOTION_SCALE: f64 = 16.0;
/// Longest wait for the compositor to show the source surface and give it the pointer.
const SETUP_TIME: Duration = Duration::from_secs(1);
/// Pause between two steps of the glide, for the targets to follow the pointer.
const STEP_PAUSE: Duration = Duration::from_millis(16);
/// Longest time the target gets to take the offer before the button is let go.
const DECIDE_TIME: Duration = Duration::from_secs(1);
/// How often the pointer is moved again at the drop point while the target decides.
const NUDGE_PAUSE: Duration = Duration::from_millis(50);
/// Longest single wait, so a cancel is noticed quickly.
const WAIT_SLICE: Duration = Duration::from_millis(50);
/// How long a target that has the drop but has not finished keeps the source alive.
const LINGER: Duration = Duration::from_secs(30);
/// Namespace of the source surface.
const NAMESPACE: &str = "polter-drag";
const URI_LIST: &str = "text/uri-list";

fn err(e: impl std::fmt::Display) -> String {
    format!("Wayland drag: {e}")
}

/// What the compositor has told the source so far.
#[derive(Default)]
struct State {
    /// The list served to the target.
    data: Arc<Vec<u8>>,
    surface: Option<wl_surface::WlSurface>,
    /// Serial of the layer surface's configure, until acknowledged.
    configure: Option<u32>,
    /// The layer surface was closed by the compositor.
    closed: bool,
    /// The pointer is over the source surface.
    entered: bool,
    /// Serial of the press on the source surface.
    pressed: Option<u32>,
    /// Output names by their objects, from `wl_output.name`.
    output_names: Vec<(wl_output::WlOutput, String)>,
    /// Offers of our own drag, made while it passed over the source surface.
    offers: Vec<wl_data_offer::WlDataOffer>,
    /// The target takes the offer (`target` with a type).
    accepted: bool,
    dropped: bool,
    finished: bool,
    cancelled: bool,
}

impl State {
    fn ended(&self) -> bool {
        self.finished || self.cancelled
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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

delegate_noop!(State: wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(State: ignore wl_data_offer::WlDataOffer);
delegate_noop!(State: ZwlrLayerShellV1);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.retain(|(o, _)| o != output);
            state.output_names.push((output.clone(), name));
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                state.configure = Some(serial)
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let ours = |s: &wl_surface::WlSurface| state.surface.as_ref() == Some(s);
        match event {
            wl_pointer::Event::Enter { surface, .. } => state.entered = ours(&surface),
            wl_pointer::Event::Leave { .. } => state.entered = false,
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } if button == BTN_LEFT && state.entered => state.pressed = Some(serial),
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The drag passing over the source surface offers it to us. The offer is kept: the
        // compositor cancels a drag whose offer is destroyed while it lasts.
        if let wl_data_device::Event::DataOffer { id } = event {
            state.offers.push(id);
        }
    }

    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Target { mime_type } => {
                state.accepted = mime_type.is_some_and(|m| m == URI_LIST)
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                if mime_type == URI_LIST {
                    let data = state.data.clone();
                    // A target slow to read must not hold up the drag.
                    let _ = std::thread::Builder::new()
                        .name("wl-drag-send".into())
                        .spawn(move || {
                            let _ = std::fs::File::from(fd).write_all(&data);
                        });
                }
            }
            wl_data_source::Event::DndDropPerformed => state.dropped = true,
            wl_data_source::Event::DndFinished => state.finished = true,
            wl_data_source::Event::Cancelled => state.cancelled = true,
            _ => {}
        }
    }
}

/// One drag: the connection and what it made.
struct Source {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    started: Instant,
    surface: wl_surface::WlSurface,
    layer: ZwlrLayerSurfaceV1,
    pointer: ZwlrVirtualPointerV1,
    data: wl_data_source::WlDataSource,
    device: wl_data_device::WlDataDevice,
    /// Size of the output the drag happens on, in points; positions are relative to it.
    extent: (f64, f64),
    origin: (f64, f64),
    button_down: bool,
}

/// A memory file of `len` zero bytes, for a transparent buffer.
fn zeroed_file(len: usize) -> Result<OwnedFd, String> {
    // SAFETY: the name is a valid NUL-terminated string; the flags are valid.
    let fd = unsafe { libc::memfd_create(c"polter-drag".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    // SAFETY: `fd` was just created and is owned by nothing else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `fd` is a valid open memory file.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    Ok(fd)
}

fn bind<I>(
    globals: &GlobalList,
    qh: &QueueHandle<State>,
    versions: std::ops::RangeInclusive<u32>,
) -> Result<I, String>
where
    I: Proxy + 'static,
    State: Dispatch<I, ()>,
{
    globals
        .bind::<I, State, ()>(qh, versions, ())
        .map_err(|e| err(format!("{}: {e}", I::interface().name)))
}

impl Source {
    /// Connects, puts the source surface at `origin` (layout points) of output `screen` and
    /// makes the virtual pointer.
    fn open(
        files: &[PathBuf],
        screen: &sway_ipc::SwayScreen,
        origin: (f64, f64),
    ) -> Result<Source, String> {
        let conn = Connection::connect_to_env().map_err(err)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(err)?;
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = bind(&globals, &qh, 1..=4)?;
        let shm: wl_shm::WlShm = bind(&globals, &qh, 1..=1)?;
        let seat: wl_seat::WlSeat = bind(&globals, &qh, 1..=7)?;
        let devices: wl_data_device_manager::WlDataDeviceManager = bind(&globals, &qh, 3..=3)?;
        let shell: ZwlrLayerShellV1 = bind(&globals, &qh, 1..=4)?;
        let pointers: ZwlrVirtualPointerManagerV1 = bind(&globals, &qh, 2..=2)?;
        let outputs: Vec<wl_output::WlOutput> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == wl_output::WlOutput::interface().name && g.version >= 4)
                .map(|g| {
                    globals
                        .registry()
                        .bind::<wl_output::WlOutput, _, State>(g.name, 4, &qh, ())
                })
                .collect()
        });
        let mut state = State {
            data: Arc::new(uri_list(files).into_bytes()),
            ..State::default()
        };
        queue.roundtrip(&mut state).map_err(err)?;
        let output = state
            .output_names
            .iter()
            .find(|(_, name)| *name == screen.name)
            .map(|(o, _)| o.clone())
            .ok_or_else(|| err(format!("no output {}", screen.name)))?;
        drop(outputs);

        let surface = compositor.create_surface(&qh, ());
        state.surface = Some(surface.clone());
        let layer = shell.get_layer_surface(
            &surface,
            Some(&output),
            zwlr_layer_shell_v1::Layer::Overlay,
            NAMESPACE.into(),
            &qh,
            (),
        );
        let local = (origin.0 - screen.bounds.x, origin.1 - screen.bounds.y);
        let half = f64::from(SIDE) / 2.0;
        let left = (local.0 - half).round().max(0.0) as i32;
        let top = (local.1 - half).round().max(0.0) as i32;
        layer.set_size(SIDE, SIDE);
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left);
        layer.set_margin(top, 0, 0, left);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        surface.commit();

        let pointer =
            pointers.create_virtual_pointer_with_output(Some(&seat), Some(&output), &qh, ());
        let device = devices.get_data_device(&seat, &qh, ());
        let data = devices.create_data_source(&qh, ());
        data.offer(URI_LIST.into());
        data.set_actions(wl_data_device_manager::DndAction::Copy);
        // The seat's pointer, for the enter and the press on the source surface.
        let _ = seat.get_pointer(&qh, ());

        let mut source = Source {
            conn,
            queue,
            state,
            started: Instant::now(),
            surface,
            layer,
            pointer,
            data,
            device,
            extent: (screen.bounds.width, screen.bounds.height),
            origin: local,
            button_down: false,
        };
        let deadline = Instant::now() + SETUP_TIME;
        source.wait(deadline, None, |s| s.configure.is_some() || s.closed);
        let serial = source
            .state
            .configure
            .take()
            .ok_or_else(|| err("the source surface was not shown"))?;
        source.layer.ack_configure(serial);
        let stride = SIDE as i32 * 4;
        let file = zeroed_file(SIDE as usize * stride as usize)?;
        let pool = shm.create_pool(file.as_fd(), SIDE as i32 * stride, &qh, ());
        let buffer = pool.create_buffer(
            0,
            SIDE as i32,
            SIDE as i32,
            stride,
            wl_shm::Format::Argb8888,
            &qh,
            (),
        );
        source.surface.attach(Some(&buffer), 0, 0);
        source.surface.damage(0, 0, SIDE as i32, SIDE as i32);
        source.surface.commit();
        pool.destroy();
        source.queue.roundtrip(&mut source.state).map_err(err)?;
        Ok(source)
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// Moves the pointer to `(x, y)` of the output, in points from its corner.
    fn move_to(&mut self, x: f64, y: f64) {
        let scaled =
            |v: f64, size: f64| (v.clamp(0.0, size - 1.0) * MOTION_SCALE).round().max(0.0) as u32;
        let (w, h) = self.extent;
        let time = self.time();
        self.pointer.motion_absolute(
            time,
            scaled(x, w),
            scaled(y, h),
            (w * MOTION_SCALE) as u32,
            (h * MOTION_SCALE) as u32,
        );
        self.pointer.frame();
        let _ = self.conn.flush();
    }

    fn button(&mut self, down: bool) {
        let state = if down {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        let time = self.time();
        self.pointer.button(time, BTN_LEFT, state);
        self.pointer.frame();
        self.button_down = down;
        let _ = self.conn.flush();
    }

    /// Reads events until `done` holds, `deadline` passes or `cancel` is set; whether `done`
    /// held.
    fn wait(
        &mut self,
        deadline: Instant,
        cancel: Option<&CancelToken>,
        done: impl Fn(&State) -> bool,
    ) -> bool {
        loop {
            if self.queue.dispatch_pending(&mut self.state).is_err() {
                return false;
            }
            if done(&self.state) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline || cancel.is_some_and(|c| c.is_cancelled()) {
                return false;
            }
            if self.conn.flush().is_err() {
                return false;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let fd = guard.connection_fd().as_raw_fd();
            let slice = (deadline - now).min(WAIT_SLICE).as_millis().max(1) as i32;
            if wait_readable(&[fd], slice).first() == Some(&true) {
                if let Err(wayland_client::backend::WaylandError::Io(e)) = guard.read() {
                    if e.kind() != std::io::ErrorKind::WouldBlock {
                        return false;
                    }
                }
            } else {
                drop(guard);
            }
        }
    }

    /// Presses the button on the source surface and starts the drag with that press.
    fn start(&mut self) -> bool {
        let (x, y) = self.origin;
        let deadline = Instant::now() + SETUP_TIME;
        // A move next to it first, so that the move onto it is one.
        self.move_to(x + f64::from(SIDE), y + f64::from(SIDE));
        self.move_to(x, y);
        if !self.wait(deadline, None, |s| s.entered) {
            return false;
        }
        self.button(true);
        if !self.wait(deadline, None, |s| s.pressed.is_some()) {
            return false;
        }
        let Some(serial) = self.state.pressed else {
            return false;
        };
        self.device
            .start_drag(Some(&self.data), &self.surface, None, serial);
        // A refused start cancels the source at once.
        if self.queue.roundtrip(&mut self.state).is_err() {
            return false;
        }
        !self.state.cancelled
    }

    /// Lets go of the button if it is held, and takes the source surface away.
    fn close(mut self) {
        if self.button_down {
            self.button(false);
        }
        self.data.destroy();
        for offer in self.state.offers.drain(..) {
            offer.destroy();
        }
        self.layer.destroy();
        self.surface.destroy();
        self.pointer.destroy();
        self.device.release();
        let _ = self.queue.roundtrip(&mut self.state);
    }
}

/// Whether the desktop is Sway, where this source works.
pub(crate) fn available() -> bool {
    polter_desktop::detect() == polter_desktop::Desktop::Wlroots && sway_ipc::version().is_some()
}

/// The bounds of Sway output `display_id` in layout points, empty when there is no such
/// output.
pub(crate) fn screen_rect(display_id: u32) -> CGRect {
    sway_ipc::layout()
        .ok()
        .and_then(|l| l.screen(display_id).map(|s| s.bounds))
        .map_or(CGRect::ZERO, |b| {
            CGRect::new(CGPoint::new(b.x, b.y), CGSize::new(b.width, b.height))
        })
}

/// Whether a source still serving a drop has stopped, and who to tell when it does.
#[derive(Default)]
struct Settle {
    done: bool,
    then: Option<SettledCallback>,
}

/// Drops `files` into the window at `geometry.dest_quartz` (layout points), starting the drag
/// at `geometry.origin_quartz`. Waits at most `limit_secs` for the drop to end; a drop the
/// target has not finished keeps serving its data on a thread until it does (or [`LINGER`]
/// passes), holding the drag slot meanwhile.
pub(crate) fn drag_files(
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
    let Ok(layout) = sway_ipc::layout() else {
        return RunReport::new(DropVerdict::Rejected);
    };
    let dest = (geometry.dest_quartz.x, geometry.dest_quartz.y);
    let Some(screen) = layout
        .screens
        .iter()
        .find(|s| s.bounds.contains(dest.0, dest.1))
    else {
        return RunReport::new(DropVerdict::Rejected);
    };
    let origin = (geometry.origin_quartz.x, geometry.origin_quartz.y);
    let Ok(mut source) = Source::open(files, screen, origin) else {
        return RunReport::new(DropVerdict::Rejected);
    };
    if !source.start() {
        source.close();
        return RunReport::new(DropVerdict::Rejected);
    }
    let local = |p: &CGPoint| (p.x - screen.bounds.x, p.y - screen.bounds.y);
    for point in &geometry.glide_points {
        let (x, y) = local(point);
        source.move_to(x, y);
        source.wait(Instant::now() + STEP_PAUSE, None, State::ended);
    }
    // The target has a moment to take the offer; it hears the pointer again meanwhile.
    let (x, y) = local(&geometry.dest_quartz);
    let decide =
        Instant::now() + DECIDE_TIME.min(Duration::from_secs_f64(limit_secs.clamp(0.1, 30.0)));
    while !source.state.accepted && !source.state.ended() && Instant::now() < decide {
        source.move_to(x, y);
        source.wait(
            (Instant::now() + NUDGE_PAUSE).min(decide),
            Some(cancel),
            |s| s.accepted || s.ended(),
        );
        if cancel.is_cancelled() {
            break;
        }
    }
    if cancel.is_cancelled() {
        // Without a source the compositor ends the drag where it is.
        source.close();
        return RunReport::new(DropVerdict::Cancelled);
    }
    source.button(false);
    let wait = Instant::now() + Duration::from_secs_f64(limit_secs.clamp(0.1, 30.0));
    source.wait(wait, None, |s| s.ended() || s.dropped);
    if source.state.dropped && !source.state.ended() {
        source.wait(wait, None, State::ended);
    }
    let state = &source.state;
    let verdict = if state.finished {
        DropVerdict::Dropped
    } else if state.dropped && !state.cancelled {
        DropVerdict::Indeterminate
    } else {
        DropVerdict::Rejected
    };
    if verdict != DropVerdict::Indeterminate {
        source.close();
        return RunReport::new(verdict);
    }

    // The target has the drop but has not finished: keep serving it.
    let settle = Arc::new(Mutex::new(Settle::default()));
    let worker = settle.clone();
    let spawned = std::thread::Builder::new()
        .name("wl-drag-linger".into())
        .spawn(move || {
            source.wait(Instant::now() + LINGER, None, State::ended);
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
