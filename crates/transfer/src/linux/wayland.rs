//! The Wayland clipboard through the data-control protocol: `ext-data-control-v1` when the
//! compositor offers it, else `wlr-data-control-unstable-v1`. A thread with its own connection
//! follows the selection, reads offers through pipes and serves our own content.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};

use super::backend::{
    drain_pipe, poke_pipe, wait_readable, wake_pipe, ClipboardBackend, Listener, Offer, ReadError,
};

/// How long an owner has to start and keep sending.
const ANSWER_TIME: Duration = Duration::from_secs(2);
/// Longest wait for the backend thread to answer a call.
const CALL_TIME: Duration = Duration::from_secs(30);

fn err(e: impl std::fmt::Display) -> String {
    format!("Wayland clipboard: {e}")
}

enum Call {
    Types(Sender<Result<Vec<String>, String>>),
    Read(String, usize, Sender<Result<Option<Vec<u8>>, ReadError>>),
    Write(Offer, Sender<Result<(), String>>),
    Stop,
}

/// The data-control clipboard backend; the work happens on its thread.
pub(crate) struct DataControlClipboard {
    calls: Mutex<Sender<Call>>,
    wake: OwnedFd,
    listener: Arc<Mutex<Option<Listener>>>,
}

impl DataControlClipboard {
    pub(crate) fn open() -> Result<Self, String> {
        let (wake_read, wake_write) = wake_pipe().map_err(err)?;
        let listener: Arc<Mutex<Option<Listener>>> = Arc::new(Mutex::new(None));
        let conn = Connection::connect_to_env().map_err(err)?;
        let (globals, queue) = registry_queue_init::<Probe>(&conn).map_err(err)?;
        let has = |name: &str| {
            globals
                .contents()
                .with_list(|l| l.iter().any(|g| g.interface == name))
        };
        let ext = has("ext_data_control_manager_v1");
        // Lets the live tests cover the older protocol on compositors that offer both.
        #[cfg(test)]
        let ext = ext && std::env::var_os("POLTER_TEST_WLR_DATA_CONTROL").is_none();
        let wlr = has("zwlr_data_control_manager_v1");
        drop(queue);
        let (tx, rx) = channel();
        let thread = std::thread::Builder::new().name("clipboard-wayland".into());
        if ext {
            let mut worker = ext::Worker::connect(conn, listener.clone())?;
            thread
                .spawn(move || worker.run(rx, wake_read))
                .map_err(err)?;
        } else if wlr {
            let mut worker = wlr::Worker::connect(conn, listener.clone())?;
            thread
                .spawn(move || worker.run(rx, wake_read))
                .map_err(err)?;
        } else {
            return Err(
                "The Wayland compositor offers no data-control protocol, so the clipboard \
                 cannot be shared."
                    .into(),
            );
        }
        Ok(Self {
            calls: Mutex::new(tx),
            wake: wake_write,
            listener,
        })
    }

    fn call<T>(&self, make: impl FnOnce(Sender<T>) -> Call) -> Option<T> {
        let (tx, rx) = channel();
        {
            let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
            calls.send(make(tx)).ok()?;
        }
        poke_pipe(self.wake.as_raw_fd());
        rx.recv_timeout(CALL_TIME).ok()
    }
}

impl Drop for DataControlClipboard {
    fn drop(&mut self) {
        let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let _ = calls.send(Call::Stop);
        poke_pipe(self.wake.as_raw_fd());
    }
}

impl ClipboardBackend for DataControlClipboard {
    fn types(&self) -> Result<Vec<String>, String> {
        self.call(Call::Types)
            .unwrap_or_else(|| Err(err("no answer")))
    }

    fn read(&self, type_name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let name = type_name.to_string();
        self.call(|tx| Call::Read(name, limit, tx))
            .unwrap_or_else(|| Err(ReadError::Failed(err("no answer"))))
    }

    fn write(&self, offer: Offer) -> Result<(), String> {
        self.call(|tx| Call::Write(offer, tx))
            .unwrap_or_else(|| Err(err("no answer")))
    }

    fn set_listener(&self, listener: Option<Listener>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = listener;
    }
}

/// Registry state used only to see which protocols the compositor offers.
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

fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid array of two ints for the call to fill.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    use std::os::fd::FromRawFd;
    // SAFETY: both descriptors were just created by pipe2 and are owned by nothing else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Reads a pipe to its end, at most `limit` bytes, giving up when the writer stalls.
fn read_pipe(fd: OwnedFd, limit: usize) -> Result<Vec<u8>, ReadError> {
    let raw = fd.as_raw_fd();
    let mut file = std::fs::File::from(fd);
    let mut data = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut deadline = Instant::now() + ANSWER_TIME;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::Failed(err(
                "the clipboard owner stopped sending",
            )));
        }
        let ready = wait_readable(&[raw], left.as_millis().clamp(1, 1000) as i32);
        if ready.first() != Some(&true) {
            continue;
        }
        match file.read(&mut buf) {
            Ok(0) => return Ok(data),
            Ok(n) => {
                if data.len() + n > limit {
                    return Err(ReadError::TooLarge);
                }
                data.extend_from_slice(&buf[..n]);
                deadline = Instant::now() + ANSWER_TIME;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ReadError::Failed(err(e))),
        }
    }
}

/// Writes our content to a reader on its own thread, so a slow reader blocks nobody.
fn serve(fd: OwnedFd, data: Arc<Vec<u8>>) {
    let _ = std::thread::Builder::new()
        .name("clipboard-send".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(&data);
        });
}

/// The worker, written once for both protocols: they have the same requests and events.
/// The caller names the protocol's modules `manager`, `device`, `source` and `offer`, and its
/// proxies `Manager`, `Device`, `Source` and `DataOffer`.
macro_rules! data_control_worker {
    () => {
        use super::*;
        use wayland_client::backend::ObjectId;

        struct State {
            offers: HashMap<ObjectId, Vec<String>>,
            selection: Option<DataOffer>,
            ours: Option<(Source, Arc<Offer>)>,
            settled: bool,
            finished: bool,
            listener: Arc<Mutex<Option<Listener>>>,
        }

        impl State {
            fn notify(&self) {
                let listener = self
                    .listener
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(listener) = listener {
                    listener();
                }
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

        delegate_noop!(State: ignore wl_seat::WlSeat);
        delegate_noop!(State: Manager);

        impl Dispatch<Device, ()> for State {
            fn event(
                state: &mut Self,
                _: &Device,
                event: device::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    device::Event::DataOffer { id } => {
                        state.offers.insert(id.id(), Vec::new());
                    }
                    device::Event::Selection { id } => {
                        if let Some(old) = state.selection.take() {
                            if Some(&old) != id.as_ref() {
                                state.offers.remove(&old.id());
                                old.destroy();
                            }
                        }
                        state.selection = id;
                        // The first selection is what was there before we came.
                        let announce = state.settled && state.ours.is_none();
                        state.settled = true;
                        if announce {
                            state.notify();
                        }
                    }
                    device::Event::PrimarySelection { id: Some(offer) } => {
                        if state.selection.as_ref() != Some(&offer) {
                            state.offers.remove(&offer.id());
                            offer.destroy();
                        }
                    }
                    device::Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            event_created_child!(State, Device, [
                device::EVT_DATA_OFFER_OPCODE => (DataOffer, ()),
            ]);
        }

        impl Dispatch<DataOffer, ()> for State {
            fn event(
                state: &mut Self,
                proxy: &DataOffer,
                event: offer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let offer::Event::Offer { mime_type } = event {
                    state.offers.entry(proxy.id()).or_default().push(mime_type);
                }
            }
        }

        impl Dispatch<Source, ()> for State {
            fn event(
                state: &mut Self,
                proxy: &Source,
                event: source::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                let ours = state.ours.as_ref().filter(|(s, _)| s == proxy);
                match event {
                    source::Event::Send { mime_type, fd } => {
                        let data = ours.and_then(|(_, offer)| {
                            offer.iter().find(|(m, _)| *m == mime_type).map(|(_, d)| d.clone())
                        });
                        if let Some(data) = data {
                            serve(fd, data);
                        }
                    }
                    source::Event::Cancelled => {
                        if ours.is_some() {
                            state.ours = None;
                        }
                        proxy.destroy();
                    }
                    _ => {}
                }
            }
        }

        pub(super) struct Worker {
            conn: Connection,
            queue: EventQueue<State>,
            state: State,
            manager: Manager,
            device: Device,
        }

        impl Worker {
            pub(super) fn connect(
                conn: Connection,
                listener: Arc<Mutex<Option<Listener>>>,
            ) -> Result<Self, String> {
                let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(err)?;
                let qh = queue.handle();
                let seat: wl_seat::WlSeat = globals
                    .bind(&qh, 1..=1, ())
                    .map_err(|_| err("the compositor has no seat"))?;
                // Version 2 where the protocol has it (wlr); the ext one has only version 1.
                let newest = <Manager as Proxy>::interface().version.min(2);
                let manager: Manager = globals.bind(&qh, 1..=newest, ()).map_err(err)?;
                let device = manager.get_data_device(&seat, &qh, ());
                let mut state = State {
                    offers: HashMap::new(),
                    selection: None,
                    ours: None,
                    settled: false,
                    finished: false,
                    listener,
                };
                queue.roundtrip(&mut state).map_err(err)?;
                state.settled = true;
                Ok(Self {
                    conn,
                    queue,
                    state,
                    manager,
                    device,
                })
            }

            pub(super) fn run(&mut self, calls: Receiver<Call>, wake: OwnedFd) {
                loop {
                    if self.queue.dispatch_pending(&mut self.state).is_err() || self.state.finished {
                        return;
                    }
                    loop {
                        match calls.try_recv() {
                            Ok(Call::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                return
                            }
                            Ok(call) => self.answer(call),
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        }
                    }
                    if self.conn.flush().is_err() {
                        return;
                    }
                    let Some(guard) = self.queue.prepare_read() else {
                        continue;
                    };
                    let fd = guard.connection_fd().as_raw_fd();
                    let ready = wait_readable(&[fd, wake.as_raw_fd()], 1000);
                    if ready.first() == Some(&true) {
                        if let Err(wayland_client::backend::WaylandError::Io(e)) = guard.read() {
                            if e.kind() != std::io::ErrorKind::WouldBlock {
                                return;
                            }
                        }
                    } else {
                        drop(guard);
                    }
                    if ready.get(1) == Some(&true) {
                        drain_pipe(wake.as_raw_fd());
                    }
                }
            }

            fn answer(&mut self, call: Call) {
                // See the newest selection before answering.
                let synced = self.queue.roundtrip(&mut self.state).map_err(err);
                match call {
                    Call::Types(tx) => {
                        let _ = tx.send(synced.map(|_| self.types()));
                    }
                    Call::Read(name, limit, tx) => {
                        let result = match synced {
                            Ok(_) => self.read(&name, limit),
                            Err(e) => Err(ReadError::Failed(e)),
                        };
                        let _ = tx.send(result);
                    }
                    Call::Write(offer, tx) => {
                        let _ = tx.send(synced.and_then(|_| self.write(offer)));
                    }
                    Call::Stop => {}
                }
            }

            fn types(&self) -> Vec<String> {
                if let Some((_, offer)) = &self.state.ours {
                    return offer.iter().map(|(m, _)| m.clone()).collect();
                }
                self.state
                    .selection
                    .as_ref()
                    .and_then(|s| self.state.offers.get(&s.id()))
                    .cloned()
                    .unwrap_or_default()
            }

            fn read(&mut self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
                if let Some((_, offer)) = &self.state.ours {
                    return match offer.iter().find(|(m, _)| m == name) {
                        Some((_, d)) if d.len() > limit => Err(ReadError::TooLarge),
                        Some((_, d)) => Ok(Some(d.as_ref().clone())),
                        None => Ok(None),
                    };
                }
                let Some(selection) = self.state.selection.clone() else {
                    return Ok(None);
                };
                let offered = self
                    .state
                    .offers
                    .get(&selection.id())
                    .is_some_and(|m| m.iter().any(|m| m == name));
                if !offered {
                    return Ok(None);
                }
                let (read_end, write_end) = pipe().map_err(ReadError::Failed)?;
                selection.receive(name.to_string(), write_end.as_fd());
                self.conn.flush().map_err(|e| ReadError::Failed(err(e)))?;
                drop(write_end);
                read_pipe(read_end, limit).map(Some)
            }

            fn write(&mut self, offer: Offer) -> Result<(), String> {
                let qh = self.queue.handle();
                let source = self.manager.create_data_source(&qh, ());
                for (mime, _) in &offer {
                    source.offer(mime.clone());
                }
                self.device.set_selection(Some(&source));
                if let Some((old, _)) = self.state.ours.replace((source, Arc::new(offer))) {
                    old.destroy();
                }
                self.conn.flush().map_err(err)
            }
        }
    };
}

pub(super) mod wlr {
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1 as device, zwlr_data_control_manager_v1 as manager,
        zwlr_data_control_offer_v1 as offer, zwlr_data_control_source_v1 as source,
    };
    type Manager = manager::ZwlrDataControlManagerV1;
    type Device = device::ZwlrDataControlDeviceV1;
    type Source = source::ZwlrDataControlSourceV1;
    type DataOffer = offer::ZwlrDataControlOfferV1;

    data_control_worker!();
}

pub(super) mod ext {
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1 as device, ext_data_control_manager_v1 as manager,
        ext_data_control_offer_v1 as offer, ext_data_control_source_v1 as source,
    };
    type Manager = manager::ExtDataControlManagerV1;
    type Device = device::ExtDataControlDeviceV1;
    type Source = source::ExtDataControlSourceV1;
    type DataOffer = offer::ExtDataControlOfferV1;

    data_control_worker!();
}
