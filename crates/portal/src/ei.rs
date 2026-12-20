//! A small client of libei's wire protocol ("EIS"), spoken over the socket that the
//! RemoteDesktop portal's `ConnectToEIS` hands out (portal version 2).
//!
//! GNOME's portal sends input of a session either through its `Notify*` methods or, once
//! `ConnectToEIS` was called, only through EIS. EIS gives what the Notify methods lack: the
//! keyboard's keymap and its modifier state, locked modifiers (Caps Lock) included, which
//! mutter otherwise tells only a focused `wl_keyboard`. Keys go by evdev code, so text is typed
//! by looking up each keysym in that keymap (with libxkbcommon, loaded at run time); a keysym
//! the layout lacks cannot be typed unless the compositor offers the `ei_text` interface
//! (libei 1.6; mutter 50 does not offer it).
//!
//! The protocol (libei's `proto/protocol.xml`): every message is a 16-byte header (object id
//! u64, length u32 including the header, opcode u32) and arguments of 4 bytes (u32, i32,
//! f32), 8 bytes (u64, new ids, objects) or strings (u32 length including the NUL, the bytes,
//! padded to 4); file descriptors travel beside the bytes. Requests and events are numbered
//! separately, in the order the XML declares them. The client is a "sender": it binds the
//! seat's capabilities, waits for its devices to be resumed, and sends events framed by
//! `ei_device.frame`.

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::Error;

const HEADER: usize = 16;
/// Largest message accepted from the compositor (libei's own limit is far smaller).
const MAX_MESSAGE: usize = 1 << 16;
/// Largest keymap read from the compositor.
const MAX_KEYMAP: usize = 4 << 20;
/// How long the compositor gets to set up the seat and its devices.
const SETUP_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a sync round trip may take.
const SYNC_TIMEOUT: Duration = Duration::from_millis(500);
/// How long the compositor gets to report a Caps Lock change after the key.
const LOCK_REPORT: Duration = Duration::from_millis(300);
/// Longest `ei_text.utf8` string, in bytes without the NUL.
const TEXT_LIMIT: usize = 254;

const CONTEXT_SENDER: u32 = 2;
const CLIENT_NAME: &str = "Polter";

/// evdev KEY_CAPSLOCK.
pub(crate) const KEY_CAPSLOCK: u32 = 58;

/// Keysyms of the keys that select shift levels.
const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;
const XK_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

/// The interfaces this client speaks, and the versions it announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Iface {
    Handshake,
    Connection,
    Callback,
    Pingpong,
    Seat,
    Device,
    Pointer,
    PointerAbsolute,
    Scroll,
    Button,
    Keyboard,
    Touchscreen,
    Text,
}

const ANNOUNCED: &[(Iface, u32)] = &[
    (Iface::Connection, 1),
    (Iface::Callback, 1),
    (Iface::Pingpong, 1),
    (Iface::Seat, 1),
    // Version 3 would oblige the client to answer `done` with `ready`; 2 has mapping ids.
    (Iface::Device, 2),
    (Iface::Pointer, 1),
    (Iface::PointerAbsolute, 1),
    (Iface::Scroll, 1),
    (Iface::Button, 1),
    (Iface::Keyboard, 1),
    (Iface::Text, 1),
];

/// The device interfaces bound on the seat. Touch is not: nothing sends touches.
const BOUND: &[Iface] = &[
    Iface::Pointer,
    Iface::PointerAbsolute,
    Iface::Scroll,
    Iface::Button,
    Iface::Keyboard,
    Iface::Text,
];

impl Iface {
    fn name(self) -> &'static str {
        match self {
            Iface::Handshake => "ei_handshake",
            Iface::Connection => "ei_connection",
            Iface::Callback => "ei_callback",
            Iface::Pingpong => "ei_pingpong",
            Iface::Seat => "ei_seat",
            Iface::Device => "ei_device",
            Iface::Pointer => "ei_pointer",
            Iface::PointerAbsolute => "ei_pointer_absolute",
            Iface::Scroll => "ei_scroll",
            Iface::Button => "ei_button",
            Iface::Keyboard => "ei_keyboard",
            Iface::Touchscreen => "ei_touchscreen",
            Iface::Text => "ei_text",
        }
    }

    fn from_name(name: &str) -> Option<Iface> {
        [
            Iface::Handshake,
            Iface::Connection,
            Iface::Callback,
            Iface::Pingpong,
            Iface::Seat,
            Iface::Device,
            Iface::Pointer,
            Iface::PointerAbsolute,
            Iface::Scroll,
            Iface::Button,
            Iface::Keyboard,
            Iface::Touchscreen,
            Iface::Text,
        ]
        .into_iter()
        .find(|i| i.name() == name)
    }
}

// Request opcodes.
const HANDSHAKE_VERSION: u32 = 0;
const HANDSHAKE_FINISH: u32 = 1;
const HANDSHAKE_CONTEXT_TYPE: u32 = 2;
const HANDSHAKE_NAME: u32 = 3;
const HANDSHAKE_INTERFACE_VERSION: u32 = 4;
const CONNECTION_SYNC: u32 = 0;
const CONNECTION_DISCONNECT: u32 = 1;
const PINGPONG_DONE: u32 = 0;
const SEAT_BIND: u32 = 1;
const DEVICE_START_EMULATING: u32 = 1;
const DEVICE_FRAME: u32 = 3;
const POINTER_MOTION: u32 = 1;
const POINTER_ABSOLUTE_MOTION: u32 = 1;
const SCROLL_SCROLL: u32 = 1;
const SCROLL_DISCRETE: u32 = 2;
const SCROLL_STOP: u32 = 3;
const BUTTON_BUTTON: u32 = 1;
const KEYBOARD_KEY: u32 = 1;
const TEXT_KEYSYM: u32 = 1;
const TEXT_UTF8: u32 = 2;

/// A request being written.
pub(crate) struct Out(Vec<u8>);

impl Out {
    fn new(object: u64, opcode: u32) -> Out {
        let mut b = Vec::with_capacity(32);
        b.extend_from_slice(&object.to_ne_bytes());
        b.extend_from_slice(&0u32.to_ne_bytes());
        b.extend_from_slice(&opcode.to_ne_bytes());
        Out(b)
    }

    fn u32(mut self, v: u32) -> Out {
        self.0.extend_from_slice(&v.to_ne_bytes());
        self
    }

    fn i32(mut self, v: i32) -> Out {
        self.0.extend_from_slice(&v.to_ne_bytes());
        self
    }

    fn u64(mut self, v: u64) -> Out {
        self.0.extend_from_slice(&v.to_ne_bytes());
        self
    }

    fn f32(mut self, v: f32) -> Out {
        self.0.extend_from_slice(&v.to_ne_bytes());
        self
    }

    fn string(mut self, s: &str) -> Out {
        let len = s.len() as u32 + 1;
        self.0.extend_from_slice(&len.to_ne_bytes());
        self.0.extend_from_slice(s.as_bytes());
        self.0.push(0);
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0);
        }
        self
    }

    fn finish(mut self) -> Vec<u8> {
        let len = self.0.len() as u32;
        self.0[8..12].copy_from_slice(&len.to_ne_bytes());
        self.0
    }
}

/// The arguments of an event being read.
struct In<'a> {
    b: &'a [u8],
}

impl In<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        if self.b.len() < n {
            return Err("event shorter than its arguments".into());
        }
        let (head, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_ne_bytes(
            self.take(4)?.try_into().unwrap_or_default(),
        ))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_ne_bytes(
            self.take(8)?.try_into().unwrap_or_default(),
        ))
    }

    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn string(&mut self) -> Result<Option<String>, String> {
        let len = self.u32()? as usize;
        if len == 0 {
            return Ok(None);
        }
        let padded = len.div_ceil(4) * 4;
        let bytes = self.take(padded)?;
        let text = &bytes[..len];
        if text[len - 1] != 0 {
            return Err("string without its terminating NUL".into());
        }
        Ok(Some(String::from_utf8_lossy(&text[..len - 1]).into_owned()))
    }
}

/// A message: object, opcode, arguments, and its length on the wire.
type Message<'a> = (u64, u32, &'a [u8], usize);

/// One complete message at the start of `buf`.
fn message(buf: &[u8]) -> Result<Option<Message<'_>>, String> {
    if buf.len() < HEADER {
        return Ok(None);
    }
    let object = u64::from_ne_bytes(buf[0..8].try_into().unwrap_or_default());
    let len = u32::from_ne_bytes(buf[8..12].try_into().unwrap_or_default()) as usize;
    let opcode = u32::from_ne_bytes(buf[12..16].try_into().unwrap_or_default());
    if !(HEADER..=MAX_MESSAGE).contains(&len) || !len.is_multiple_of(4) {
        return Err(format!("bad message length {len}"));
    }
    if buf.len() < len {
        return Ok(None);
    }
    Ok(Some((object, opcode, &buf[HEADER..len], len)))
}

/// A part of the desktop an absolute device reaches.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub mapping_id: Option<String>,
}

impl Region {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.x) + f64::from(self.width)
            && y < f64::from(self.y) + f64::from(self.height)
    }
}

#[derive(Debug, Default)]
struct Device {
    name: String,
    regions: Vec<Region>,
    next_mapping_id: Option<String>,
    interfaces: Vec<(Iface, u64)>,
    keymap: Option<String>,
    done: bool,
    resumed: bool,
}

impl Device {
    fn interface(&self, iface: Iface) -> Option<u64> {
        self.interfaces
            .iter()
            .find(|(i, _)| *i == iface)
            .map(|(_, id)| *id)
    }

    /// Ready to take events.
    fn usable(&self, iface: Iface) -> Option<u64> {
        if self.done && self.resumed {
            self.interface(iface)
        } else {
            None
        }
    }
}

/// The keyboard's modifier state as the compositor last reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Modifiers {
    pub depressed: u32,
    pub locked: u32,
    pub latched: u32,
    pub group: u32,
}

/// The protocol state: what the compositor told, and the requests to send. Pure, so the wire
/// exchanges can be tested without a compositor.
#[derive(Default)]
pub(crate) struct Proto {
    objects: HashMap<u64, Iface>,
    next_id: u64,
    last_serial: u32,
    sequence: u32,
    connection: Option<u64>,
    seat: Option<u64>,
    seat_caps: HashMap<Iface, u64>,
    bound: bool,
    devices: HashMap<u64, Device>,
    /// Sub-interface object → its device.
    owners: HashMap<u64, u64>,
    modifiers: Option<Modifiers>,
    /// Counts modifier reports, so a waiter can tell a new one came.
    modifier_reports: u64,
    done_callbacks: Vec<u64>,
    disconnected: Option<String>,
    /// Requests to send, in order.
    out: Vec<u8>,
}

impl Proto {
    pub(crate) fn new() -> Proto {
        let mut p = Proto {
            next_id: 1,
            ..Proto::default()
        };
        p.objects.insert(0, Iface::Handshake);
        p
    }

    fn send(&mut self, out: Out) {
        let bytes = out.finish();
        self.out.extend_from_slice(&bytes);
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Handles one event; `fds` are the descriptors that came with the bytes so far.
    pub(crate) fn handle(
        &mut self,
        object: u64,
        opcode: u32,
        args: &[u8],
        fds: &mut VecDeque<OwnedFd>,
    ) -> Result<(), String> {
        let Some(&iface) = self.objects.get(&object) else {
            // Events for an object already gone (released) are dropped, as libei does.
            return Ok(());
        };
        let mut a = In { b: args };
        match (iface, opcode) {
            (Iface::Handshake, 0) => {
                // handshake_version: answer, then describe this client and finish.
                let _server = a.u32()?;
                self.send(Out::new(0, HANDSHAKE_VERSION).u32(1));
                self.send(Out::new(0, HANDSHAKE_CONTEXT_TYPE).u32(CONTEXT_SENDER));
                self.send(Out::new(0, HANDSHAKE_NAME).string(CLIENT_NAME));
                for (i, v) in ANNOUNCED {
                    self.send(
                        Out::new(0, HANDSHAKE_INTERFACE_VERSION)
                            .string(i.name())
                            .u32(*v),
                    );
                }
                self.send(Out::new(0, HANDSHAKE_FINISH));
            }
            (Iface::Handshake, 1) => {} // interface_version
            (Iface::Handshake, 2) => {
                self.last_serial = a.u32()?;
                let id = a.u64()?;
                self.objects.remove(&0);
                self.objects.insert(id, Iface::Connection);
                self.connection = Some(id);
            }
            (Iface::Connection, 0) => {
                let _last_serial = a.u32()?;
                let reason = a.u32()?;
                let why = a.string()?.unwrap_or_default();
                self.disconnected = Some(format!("disconnected (reason {reason}) {why}"));
            }
            (Iface::Connection, 1) => {
                let id = a.u64()?;
                if self.seat.is_none() {
                    self.objects.insert(id, Iface::Seat);
                    self.seat = Some(id);
                }
            }
            (Iface::Connection, 2) => {} // invalid_object: a request raced a removal
            (Iface::Connection, 3) => {
                let id = a.u64()?;
                self.send(Out::new(id, PINGPONG_DONE).u64(0));
            }
            (Iface::Callback, 0) => {
                self.objects.remove(&object);
                self.done_callbacks.push(object);
            }
            (Iface::Seat, 0) => {
                self.last_serial = a.u32()?;
                self.objects.remove(&object);
                self.seat = None;
            }
            (Iface::Seat, 1) => {} // name
            (Iface::Seat, 2) => {
                let mask = a.u64()?;
                if let Some(i) = a.string()?.as_deref().and_then(Iface::from_name) {
                    self.seat_caps.insert(i, mask);
                }
            }
            (Iface::Seat, 3) => {
                let mask = BOUND
                    .iter()
                    .filter_map(|i| self.seat_caps.get(i))
                    .fold(0, |m, c| m | c);
                self.send(Out::new(object, SEAT_BIND).u64(mask));
                self.bound = true;
            }
            (Iface::Seat, 4) => {
                let id = a.u64()?;
                self.objects.insert(id, Iface::Device);
                self.devices.insert(id, Device::default());
            }
            (Iface::Device, op) => self.device_event(object, op, &mut a)?,
            (Iface::Keyboard, 1) => {
                let kind = a.u32()?;
                let size = a.u32()? as usize;
                let fd = fds.pop_front().ok_or("keymap without its file")?;
                if kind == 1 && size <= MAX_KEYMAP {
                    let text = read_keymap(&fd, size);
                    if let Some(dev) = self.owner(object) {
                        dev.keymap = text;
                    }
                }
            }
            (Iface::Keyboard, 3) => {
                self.last_serial = a.u32()?;
                let depressed = a.u32()?;
                let locked = a.u32()?;
                let latched = a.u32()?;
                let group = a.u32()?;
                self.modifiers = Some(Modifiers {
                    depressed,
                    locked,
                    latched,
                    group,
                });
                self.modifier_reports += 1;
            }
            (_, 0) if iface != Iface::Connection => {
                // destroyed(serial) of a device's interface.
                self.last_serial = a.u32()?;
                self.objects.remove(&object);
                if let Some(dev) = self.owners.remove(&object) {
                    if let Some(d) = self.devices.get_mut(&dev) {
                        d.interfaces.retain(|(_, id)| *id != object);
                    }
                }
            }
            _ => {} // events a sender ignores (keys and motion are for receivers)
        }
        Ok(())
    }

    fn owner(&mut self, object: u64) -> Option<&mut Device> {
        let dev = *self.owners.get(&object)?;
        self.devices.get_mut(&dev)
    }

    fn device_event(&mut self, object: u64, op: u32, a: &mut In) -> Result<(), String> {
        let Some(dev) = self.devices.get_mut(&object) else {
            return Ok(());
        };
        match op {
            0 => {
                self.last_serial = a.u32()?;
                self.objects.remove(&object);
                if let Some(d) = self.devices.remove(&object) {
                    for (_, id) in d.interfaces {
                        self.objects.remove(&id);
                        self.owners.remove(&id);
                    }
                }
            }
            1 => dev.name = a.string()?.unwrap_or_default(),
            4 => {
                let x = a.u32()?;
                let y = a.u32()?;
                let width = a.u32()?;
                let height = a.u32()?;
                let _scale = a.f32()?;
                let mapping_id = dev.next_mapping_id.take();
                dev.regions.push(Region {
                    x,
                    y,
                    width,
                    height,
                    mapping_id,
                });
            }
            5 => {
                let id = a.u64()?;
                let name = a.string()?.unwrap_or_default();
                if let Some(i) = Iface::from_name(&name) {
                    dev.interfaces.push((i, id));
                    self.objects.insert(id, i);
                    self.owners.insert(id, object);
                }
            }
            6 => dev.done = true,
            7 => {
                self.last_serial = a.u32()?;
                dev.resumed = true;
                self.sequence = self.sequence.wrapping_add(1);
                let (serial, seq) = (self.last_serial, self.sequence);
                self.send(
                    Out::new(object, DEVICE_START_EMULATING)
                        .u32(serial)
                        .u32(seq),
                );
            }
            8 => {
                self.last_serial = a.u32()?;
                dev.resumed = false;
            }
            12 => dev.next_mapping_id = a.string()?,
            _ => {} // device_type, dimensions; receiver events
        }
        Ok(())
    }

    /// A resumed device with `iface`; among several, the first one found.
    fn device_with(&self, iface: Iface) -> Option<(u64, u64)> {
        let mut found: Vec<(u64, u64)> = self
            .devices
            .iter()
            .filter_map(|(id, d)| Some((*id, d.usable(iface)?)))
            .collect();
        found.sort_unstable();
        found.first().copied()
    }

    fn frame(&mut self, device: u64) {
        let serial = self.last_serial;
        self.send(Out::new(device, DEVICE_FRAME).u32(serial).u64(now_us()));
    }

    /// Requests a callback once the compositor handled everything sent before; returns its id.
    fn sync(&mut self) -> Option<u64> {
        let conn = self.connection?;
        let id = self.new_id();
        self.objects.insert(id, Iface::Callback);
        self.send(Out::new(conn, CONNECTION_SYNC).u64(id).u32(1));
        Some(id)
    }

    /// The setup is complete: connected, seat bound, and a keyboard and a pointer resumed.
    fn ready(&self) -> bool {
        self.bound
            && self.device_with(Iface::Keyboard).is_some()
            && self.device_with(Iface::Button).is_some()
            && self.device_with(Iface::PointerAbsolute).is_some()
    }

    fn keymap(&self) -> Option<&str> {
        let (dev, _) = self.device_with(Iface::Keyboard)?;
        self.devices.get(&dev)?.keymap.as_deref()
    }

    /// The absolute device and the point in its regions for `(x, y)` in a stream's logical
    /// coordinates; the stream is found by its mapping id, else by its rectangle.
    fn absolute_target(
        &self,
        mapping_id: Option<&str>,
        rect: (i32, i32, u32, u32),
        x: f64,
        y: f64,
    ) -> Option<(u64, u64, f64, f64)> {
        let mut devices: Vec<(&u64, &Device)> = self.devices.iter().collect();
        devices.sort_unstable_by_key(|(id, _)| **id);
        let usable = || {
            devices
                .iter()
                .filter_map(|(id, d)| Some((**id, d.usable(Iface::PointerAbsolute)?, *d)))
        };
        let at = |r: &Region| (f64::from(r.x) + x, f64::from(r.y) + y);
        if let Some(m) = mapping_id {
            for (dev, iface, d) in usable() {
                if let Some(r) = d
                    .regions
                    .iter()
                    .find(|r| r.mapping_id.as_deref() == Some(m))
                {
                    let (px, py) = at(r);
                    return Some((dev, iface, px, py));
                }
            }
        }
        let (rx, ry, rw, rh) = rect;
        for (dev, iface, d) in usable() {
            let same = d.regions.iter().find(|r| {
                (i64::from(r.x), i64::from(r.y), r.width, r.height)
                    == (i64::from(rx), i64::from(ry), rw, rh)
            });
            if let Some(r) = same {
                let (px, py) = at(r);
                return Some((dev, iface, px, py));
            }
        }
        // Last resort: the desktop point, if a region holds it.
        let (px, py) = (f64::from(rx) + x, f64::from(ry) + y);
        usable()
            .find(|(_, _, d)| d.regions.iter().any(|r| r.contains(px, py)))
            .map(|(dev, iface, _)| (dev, iface, px, py))
    }
}

/// Microseconds of CLOCK_MONOTONIC, the clock of `ei_device.frame`.
fn now_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid pointer to a timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// Reads a keymap file the compositor sent (mapped privately, as the protocol asks).
fn read_keymap(fd: &OwnedFd, size: usize) -> Option<String> {
    if size == 0 {
        return None;
    }
    // SAFETY: mapping a file descriptor we own, read only; unmapped below.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd.as_raw_fd(),
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return None;
    }
    // SAFETY: the mapping is `size` bytes long and lives until munmap.
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, size) }.to_vec();
    // SAFETY: the mapping made above.
    unsafe { libc::munmap(p, size) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8(bytes[..end].to_vec()).ok()
}

/// libxkbcommon's functions this client needs, loaded at run time.
struct Xkb {
    context_new: unsafe extern "C" fn(i32) -> *mut c_void,
    context_unref: unsafe extern "C" fn(*mut c_void),
    keymap_new_from_string:
        unsafe extern "C" fn(*mut c_void, *const c_char, i32, i32) -> *mut c_void,
    keymap_unref: unsafe extern "C" fn(*mut c_void),
    keymap_max_keycode: unsafe extern "C" fn(*mut c_void) -> u32,
    keymap_mod_get_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
    state_new: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    state_unref: unsafe extern "C" fn(*mut c_void),
    state_update_mask: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32) -> i32,
    state_update_key: unsafe extern "C" fn(*mut c_void, u32, i32) -> i32,
    state_key_get_one_sym: unsafe extern "C" fn(*mut c_void, u32) -> u32,
}

/// A loaded symbol as the function type it has.
///
/// # Safety
/// `F` must be a function pointer type matching the symbol's C signature.
unsafe fn load<F: Copy>(p: *mut c_void) -> F {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: same size, and the caller vouches for the signature.
    unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) }
}

fn xkb() -> Option<&'static Xkb> {
    static XKB: OnceLock<Option<Xkb>> = OnceLock::new();
    XKB.get_or_init(|| {
        let name = CString::new("libxkbcommon.so.0").ok()?;
        // SAFETY: dlopen with a valid C string; the handle is kept for the process lifetime.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        let sym = |s: &str| -> Option<*mut c_void> {
            let s = CString::new(s).ok()?;
            // SAFETY: valid handle and symbol name.
            let p = unsafe { libc::dlsym(handle, s.as_ptr()) };
            (!p.is_null()).then_some(p)
        };
        // SAFETY (each load): the C signatures in xkbcommon.h, with enums as i32 and
        // xkb_keycode_t, xkb_mod_mask_t, xkb_layout_index_t, xkb_keysym_t as u32.
        unsafe {
            Some(Xkb {
                context_new: load(sym("xkb_context_new")?),
                context_unref: load(sym("xkb_context_unref")?),
                keymap_new_from_string: load(sym("xkb_keymap_new_from_string")?),
                keymap_unref: load(sym("xkb_keymap_unref")?),
                keymap_max_keycode: load(sym("xkb_keymap_max_keycode")?),
                keymap_mod_get_index: load(sym("xkb_keymap_mod_get_index")?),
                state_new: load(sym("xkb_state_new")?),
                state_unref: load(sym("xkb_state_unref")?),
                state_update_mask: load(sym("xkb_state_update_mask")?),
                state_update_key: load(sym("xkb_state_update_key")?),
                state_key_get_one_sym: load(sym("xkb_state_key_get_one_sym")?),
            })
        }
    })
    .as_ref()
}

/// How a keysym is typed: its evdev key, and the shift keys held around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stroke {
    pub key: u32,
    pub mods: Vec<u32>,
}

/// The compositor's keymap, compiled, and the keysyms it can type for one lock state.
pub(crate) struct Keymap {
    xkb: &'static Xkb,
    context: *mut c_void,
    keymap: *mut c_void,
    max_keycode: u32,
    lock_bit: u32,
    /// The shift keys (evdev codes) the keymap has: Shift, then Level 3 if any.
    shift: Option<u32>,
    level3: Option<u32>,
    /// Keysym → stroke, for `cached_for` (locked modifiers, group).
    cache: HashMap<u32, Stroke>,
    cached_for: Option<(u32, u32)>,
}

// SAFETY: the xkb objects are used only behind the client's mutex, one thread at a time.
unsafe impl Send for Keymap {}

impl Keymap {
    pub(crate) fn new(text: &str) -> Option<Keymap> {
        let xkb = xkb()?;
        let text = CString::new(text).ok()?;
        // SAFETY: xkbcommon calls with valid arguments; failures return null.
        unsafe {
            let context = (xkb.context_new)(0);
            if context.is_null() {
                return None;
            }
            let keymap = (xkb.keymap_new_from_string)(context, text.as_ptr(), 1, 0);
            if keymap.is_null() {
                (xkb.context_unref)(context);
                return None;
            }
            let lock = CString::new("Lock").ok()?;
            let lock_index = (xkb.keymap_mod_get_index)(keymap, lock.as_ptr());
            let mut map = Keymap {
                xkb,
                context,
                keymap,
                max_keycode: (xkb.keymap_max_keycode)(keymap).min(255 + 8),
                lock_bit: if lock_index < 32 { 1 << lock_index } else { 2 },
                shift: None,
                level3: None,
                cache: HashMap::new(),
                cached_for: None,
            };
            let base = map.syms(0, 0, &[]);
            let find = |want: &[u32]| {
                base.iter()
                    .find(|(_, s)| want.contains(s))
                    .map(|(code, _)| *code)
            };
            map.shift = find(&[XK_SHIFT_L, XK_SHIFT_R]);
            map.level3 = find(&[XK_ISO_LEVEL3_SHIFT]);
            Some(map)
        }
    }

    /// Whether Caps Lock is on in a modifier report.
    pub(crate) fn caps_lock(&self, m: &Modifiers) -> bool {
        m.locked & self.lock_bit != 0
    }

    /// Each evdev key's keysym with `held` keys down, under the locked modifiers and group.
    fn syms(&self, locked: u32, group: u32, held: &[u32]) -> Vec<(u32, u32)> {
        let x = self.xkb;
        let mut out = Vec::new();
        // SAFETY: a fresh state of this keymap, freed below.
        unsafe {
            let state = (x.state_new)(self.keymap);
            if state.is_null() {
                return out;
            }
            (x.state_update_mask)(state, 0, 0, locked, 0, 0, group);
            for &k in held {
                (x.state_update_key)(state, k + 8, 1);
            }
            for code in 8..=self.max_keycode {
                let sym = (x.state_key_get_one_sym)(state, code);
                if sym != 0 {
                    out.push((code - 8, sym));
                }
            }
            (x.state_unref)(state);
        }
        out
    }

    /// How to type `keysym` with the locked modifiers and group of `m`; `None` when no key of
    /// the layout makes it (with Shift and Level 3 at most).
    pub(crate) fn stroke(&mut self, keysym: u32, m: &Modifiers) -> Option<Stroke> {
        let key = (m.locked, m.group);
        if self.cached_for != Some(key) {
            let mut cache: HashMap<u32, Stroke> = HashMap::new();
            let mut combos: Vec<Vec<u32>> = vec![vec![]];
            combos.extend(self.shift.map(|s| vec![s]));
            combos.extend(self.level3.map(|l| vec![l]));
            if let (Some(s), Some(l)) = (self.shift, self.level3) {
                combos.push(vec![s, l]);
            }
            for held in combos {
                for (code, sym) in self.syms(m.locked, m.group, &held) {
                    cache.entry(sym).or_insert_with(|| Stroke {
                        key: code,
                        mods: held.clone(),
                    });
                }
            }
            self.cache = cache;
            self.cached_for = Some(key);
        }
        self.cache.get(&keysym).cloned()
    }
}

impl Drop for Keymap {
    fn drop(&mut self) {
        // SAFETY: objects made in `new`, freed once.
        unsafe {
            (self.xkb.keymap_unref)(self.keymap);
            (self.xkb.context_unref)(self.context);
        }
    }
}

/// Whether libxkbcommon can be loaded (EIS typing needs it).
pub(crate) fn keymaps_available() -> bool {
    xkb().is_some()
}

struct State {
    proto: Proto,
    keymap: Option<(String, Keymap)>,
    /// Keysyms held down through [`Eis::keysym`], with how they were typed.
    held: HashMap<u32, Stroke>,
    lost: bool,
}

struct Inner {
    sock: OwnedFd,
    state: Mutex<State>,
    changed: Condvar,
    /// Set when this side closes, so the reader does not report a loss.
    closing: std::sync::atomic::AtomicBool,
    /// Set once the setup finished; a connection lost before is a failed setup, not a loss.
    established: std::sync::atomic::AtomicBool,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    /// Writes the queued requests.
    fn flush(&self, st: &mut State) -> Result<(), Error> {
        let mut buf = std::mem::take(&mut st.proto.out);
        let mut sent = 0;
        while sent < buf.len() {
            // SAFETY: sending from a valid buffer on our socket.
            let n = unsafe {
                libc::send(
                    self.sock.as_raw_fd(),
                    buf[sent..].as_ptr() as *const c_void,
                    buf.len() - sent,
                    libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                st.lost = true;
                return Err(Error::SessionClosed);
            }
            sent += n as usize;
        }
        buf.clear();
        Ok(())
    }

    fn read_loop(self: Arc<Self>, on_lost: Box<dyn Fn() + Send>) {
        let mut buf: Vec<u8> = Vec::new();
        let mut fds: VecDeque<OwnedFd> = VecDeque::new();
        let mut chunk = vec![0u8; 8192];
        let result: Result<(), String> = loop {
            match recv(&self.sock, &mut chunk, &mut fds) {
                Ok(0) => break Err("the compositor closed the connection".into()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) => break Err(e),
            }
            let mut st = lock(&self.state);
            let mut used = 0;
            let parsed = loop {
                match message(&buf[used..]) {
                    Ok(Some((object, opcode, args, len))) => {
                        if trace() {
                            let iface = st.proto.objects.get(&object).map(|i| i.name());
                            eprintln!("EIS event {object:#x} {iface:?} #{opcode} {args:02x?}");
                        }
                        if let Err(e) = st.proto.handle(object, opcode, args, &mut fds) {
                            break Err(e);
                        }
                        used += len;
                    }
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e),
                }
            };
            buf.drain(..used);
            let parsed = parsed.and_then(|()| self.flush(&mut st).map_err(|e| e.to_string()));
            if let Some(text) = st.proto.keymap().map(String::from) {
                if st.keymap.as_ref().is_none_or(|(t, _)| *t != text) {
                    st.keymap = Keymap::new(&text).map(|k| (text, k));
                }
            }
            let gone = st.proto.disconnected.clone();
            drop(st);
            self.changed.notify_all();
            if let Err(e) = parsed {
                break Err(e);
            }
            if let Some(why) = gone {
                break Err(why);
            }
        };
        lock(&self.state).lost = true;
        self.changed.notify_all();
        let closing = self.closing.load(std::sync::atomic::Ordering::SeqCst);
        if !closing && self.established.load(std::sync::atomic::Ordering::SeqCst) {
            if let Err(why) = result {
                eprintln!("Input through EIS ended: {why}");
            }
            on_lost();
        }
    }
}

/// `POLTER_EIS_TRACE=1` prints every event, for recording exchanges with a compositor.
fn trace() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("POLTER_EIS_TRACE").as_deref() == Ok("1"))
}

/// Receives bytes and any file descriptors that come with them.
fn recv(sock: &OwnedFd, buf: &mut [u8], fds: &mut VecDeque<OwnedFd>) -> Result<usize, String> {
    const MAX_FDS: usize = 8;
    // u64 array: aligned for cmsghdr.
    let mut control = [0u64; 16];
    loop {
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut c_void,
            iov_len: buf.len(),
        };
        // SAFETY: zeroed msghdr is valid; fields set below.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut c_void;
        // SAFETY: CMSG_SPACE is a pure size computation.
        msg.msg_controllen =
            unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) } as _;
        // SAFETY: valid socket and message buffers.
        let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        // SAFETY: walking the control messages recvmsg filled in.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(c) as *const RawFd;
                    let len = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                    for i in 0..len / std::mem::size_of::<RawFd>() {
                        fds.push_back(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        return Ok(n as usize);
    }
}

/// An EIS connection set up for sending input; see the module documentation.
pub(crate) struct Eis {
    inner: Arc<Inner>,
}

impl Eis {
    /// Speaks EIS on `sock` (from `ConnectToEIS`) until a keyboard and pointers are ready.
    /// `on_lost` runs on the reader thread when the compositor ends the connection.
    pub(crate) fn connect(sock: OwnedFd, on_lost: Box<dyn Fn() + Send>) -> Result<Eis, Error> {
        // The portal's socket may come non-blocking; the reader thread blocks on it.
        // SAFETY: fcntl on a descriptor we own.
        unsafe {
            let flags = libc::fcntl(sock.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 && flags & libc::O_NONBLOCK != 0 {
                libc::fcntl(sock.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
        }
        let inner = Arc::new(Inner {
            sock,
            state: Mutex::new(State {
                proto: Proto::new(),
                keymap: None,
                held: HashMap::new(),
                lost: false,
            }),
            changed: Condvar::new(),
            closing: std::sync::atomic::AtomicBool::new(false),
            established: std::sync::atomic::AtomicBool::new(false),
        });
        let reader = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("polter-eis".into())
            .spawn(move || reader.read_loop(on_lost))
            .map_err(|e| Error::Portal(format!("cannot start the input thread: {e}")))?;
        let eis = Eis { inner };
        let started = Instant::now();
        let mut st = lock(&eis.inner.state);
        loop {
            if st.lost {
                let why = st.proto.disconnected.clone().unwrap_or_default();
                drop(st);
                eis.close();
                return Err(Error::Portal(format!(
                    "the desktop ended its input connection (EIS) {why}"
                )));
            }
            if st.proto.ready() && st.keymap.is_some() && st.proto.modifiers.is_some() {
                break;
            }
            let left = SETUP_TIMEOUT.saturating_sub(started.elapsed());
            if left.is_zero() {
                drop(st);
                eis.close();
                return Err(Error::Portal(
                    "the desktop's input connection (EIS) did not offer a keyboard and a pointer"
                        .into(),
                ));
            }
            st = eis
                .inner
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(st);
        eis.inner
            .established
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if eis.lost() {
            return Err(Error::Portal(
                "the desktop ended its input connection (EIS) during setup".into(),
            ));
        }
        Ok(eis)
    }

    pub(crate) fn lost(&self) -> bool {
        lock(&self.inner.state).lost
    }

    /// Runs `f` on the protocol state and sends what it queued.
    fn with<T>(&self, f: impl FnOnce(&mut State) -> Result<T, Error>) -> Result<T, Error> {
        let mut st = lock(&self.inner.state);
        if st.lost {
            return Err(Error::SessionClosed);
        }
        let r = f(&mut st);
        self.inner.flush(&mut st)?;
        r
    }

    /// One event on `iface` of the first device that has it, in a frame of its own.
    fn event(&self, iface: Iface, build: impl FnOnce(u64) -> Out) -> Result<(), Error> {
        self.with(|st| {
            let (dev, obj) = st.proto.device_with(iface).ok_or_else(|| missing(iface))?;
            st.proto.send(build(obj));
            st.proto.frame(dev);
            Ok(())
        })
    }

    pub(crate) fn pointer_relative(&self, dx: f64, dy: f64) -> Result<(), Error> {
        self.event(Iface::Pointer, |o| {
            Out::new(o, POINTER_MOTION).f32(dx as f32).f32(dy as f32)
        })
    }

    /// Moves the pointer to `(x, y)` in the logical coordinates of the stream with this
    /// mapping id or, without one, this rectangle on the desktop.
    pub(crate) fn pointer_absolute(
        &self,
        mapping_id: Option<&str>,
        rect: (i32, i32, u32, u32),
        x: f64,
        y: f64,
    ) -> Result<(), Error> {
        self.with(|st| {
            let (dev, obj, px, py) = st
                .proto
                .absolute_target(mapping_id, rect, x, y)
                .ok_or_else(|| missing(Iface::PointerAbsolute))?;
            st.proto.send(
                Out::new(obj, POINTER_ABSOLUTE_MOTION)
                    .f32(px as f32)
                    .f32(py as f32),
            );
            st.proto.frame(dev);
            Ok(())
        })
    }

    pub(crate) fn button(&self, code: u32, pressed: bool) -> Result<(), Error> {
        self.event(Iface::Button, |o| {
            Out::new(o, BUTTON_BUTTON).u32(code).u32(pressed.into())
        })
    }

    pub(crate) fn scroll(&self, dx: f64, dy: f64) -> Result<(), Error> {
        self.event(Iface::Scroll, |o| {
            Out::new(o, SCROLL_SCROLL).f32(dx as f32).f32(dy as f32)
        })
    }

    /// Wheel clicks; 120 is one click.
    pub(crate) fn scroll_discrete(&self, dx: i32, dy: i32) -> Result<(), Error> {
        self.event(Iface::Scroll, |o| {
            Out::new(o, SCROLL_DISCRETE).i32(dx).i32(dy)
        })
    }

    pub(crate) fn scroll_stop(&self) -> Result<(), Error> {
        self.event(Iface::Scroll, |o| {
            Out::new(o, SCROLL_STOP).u32(1).u32(1).u32(0)
        })
    }

    pub(crate) fn key(&self, code: u32, pressed: bool) -> Result<(), Error> {
        self.event(Iface::Keyboard, |o| {
            Out::new(o, KEYBOARD_KEY).u32(code).u32(pressed.into())
        })
    }

    /// How the layout types `keysym` now (Caps Lock and the group as the compositor reported).
    fn stroke(st: &mut State, keysym: u32) -> Option<Stroke> {
        let m = st.proto.modifiers.unwrap_or_default();
        st.keymap.as_mut()?.1.stroke(keysym, &m)
    }

    /// Whether the keyboard layout has a key for `keysym`.
    pub(crate) fn has_keysym(&self, keysym: u32) -> bool {
        Self::stroke(&mut lock(&self.inner.state), keysym).is_some()
    }

    /// Presses or releases the key that types `keysym`, holding Shift or Level 3 around the
    /// press as the layout needs; a keysym the layout lacks goes through `ei_text` where the
    /// compositor offers it.
    pub(crate) fn keysym(&self, keysym: u32, pressed: bool) -> Result<(), Error> {
        self.with(|st| {
            let (dev, kbd) = st
                .proto
                .device_with(Iface::Keyboard)
                .ok_or_else(|| missing(Iface::Keyboard))?;
            let stroke = if pressed {
                Self::stroke(st, keysym)
            } else {
                st.held.remove(&keysym)
            };
            let Some(stroke) = stroke else {
                if let Some((tdev, text)) = st.proto.device_with(Iface::Text) {
                    st.proto
                        .send(Out::new(text, TEXT_KEYSYM).u32(keysym).u32(pressed.into()));
                    st.proto.frame(tdev);
                    return Ok(());
                }
                if !pressed {
                    return Ok(());
                }
                return Err(Error::CannotType(format!(
                    "the keyboard layout has no key for keysym 0x{keysym:x}"
                )));
            };
            let key = |st: &mut State, code: u32, down: bool| {
                st.proto
                    .send(Out::new(kbd, KEYBOARD_KEY).u32(code).u32(down.into()));
                st.proto.frame(dev);
            };
            if pressed {
                for &m in &stroke.mods {
                    key(st, m, true);
                }
                key(st, stroke.key, true);
                st.held.insert(keysym, stroke);
            } else {
                key(st, stroke.key, false);
                for &m in stroke.mods.iter().rev() {
                    key(st, m, false);
                }
            }
            Ok(())
        })
    }

    /// Whether the compositor takes text as such (`ei_text`).
    pub(crate) fn has_text(&self) -> bool {
        lock(&self.inner.state)
            .proto
            .device_with(Iface::Text)
            .is_some()
    }

    /// Sends text through `ei_text.utf8`, in pieces the protocol allows.
    pub(crate) fn text(&self, text: &str) -> Result<(), Error> {
        for piece in utf8_pieces(text, TEXT_LIMIT) {
            self.event(Iface::Text, |o| Out::new(o, TEXT_UTF8).string(piece))?;
        }
        Ok(())
    }

    /// Waits until the compositor handled everything sent so far.
    pub(crate) fn sync(&self) -> Result<(), Error> {
        let id = self.with(|st| Ok(st.proto.sync()))?;
        let Some(id) = id else {
            return Ok(());
        };
        let started = Instant::now();
        let mut st = lock(&self.inner.state);
        loop {
            if let Some(i) = st.proto.done_callbacks.iter().position(|&c| c == id) {
                st.proto.done_callbacks.swap_remove(i);
                return Ok(());
            }
            if st.lost {
                return Err(Error::SessionClosed);
            }
            let left = SYNC_TIMEOUT.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(());
            }
            st = self
                .inner
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Caps Lock as the compositor last reported it, after a round trip.
    pub(crate) fn caps_lock(&self) -> Option<bool> {
        self.sync().ok()?;
        let st = lock(&self.inner.state);
        let m = st.proto.modifiers?;
        Some(st.keymap.as_ref()?.1.caps_lock(&m))
    }

    /// Presses Caps Lock when its state is not `on`, and waits for the compositor to report the
    /// change. Returns the state afterwards.
    pub(crate) fn set_caps_lock(&self, on: bool) -> Result<bool, Error> {
        let Some(now) = self.caps_lock() else {
            return Err(Error::Portal("the desktop did not report Caps Lock".into()));
        };
        if now == on {
            return Ok(now);
        }
        let reports = lock(&self.inner.state).proto.modifier_reports;
        self.key(KEY_CAPSLOCK, true)?;
        self.key(KEY_CAPSLOCK, false)?;
        let started = Instant::now();
        let mut st = lock(&self.inner.state);
        loop {
            if st.proto.modifier_reports != reports {
                if let (Some(m), Some((_, k))) = (st.proto.modifiers, st.keymap.as_ref()) {
                    if k.caps_lock(&m) == on {
                        return Ok(on);
                    }
                }
            }
            if st.lost {
                return Err(Error::SessionClosed);
            }
            let left = LOCK_REPORT.saturating_sub(started.elapsed());
            if left.is_zero() {
                let m = st.proto.modifiers.unwrap_or_default();
                return Ok(st.keymap.as_ref().is_some_and(|(_, k)| k.caps_lock(&m)));
            }
            st = self
                .inner
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Ends the connection; the reader thread then stops.
    pub(crate) fn close(&self) {
        self.inner
            .closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let mut st = lock(&self.inner.state);
            if let (false, Some(conn)) = (st.lost, st.proto.connection) {
                st.proto.send(Out::new(conn, CONNECTION_DISCONNECT));
                let _ = self.inner.flush(&mut st);
            }
            st.lost = true;
        }
        // SAFETY: shutting down our own socket wakes the reader.
        unsafe { libc::shutdown(self.inner.sock.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

impl Drop for Eis {
    fn drop(&mut self) {
        self.close();
    }
}

fn missing(iface: Iface) -> Error {
    Error::Portal(format!(
        "the desktop's input connection has no {} device ready",
        iface.name().trim_start_matches("ei_")
    ))
}

/// Splits text into pieces of at most `limit` bytes, at character boundaries.
fn utf8_pieces(text: &str, limit: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(limit);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            // A character longer than the limit goes alone.
            end = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let (piece, tail) = rest.split_at(end);
        pieces.push(piece);
        rest = tail;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an event as the compositor writes it.
    fn ev(object: u64, opcode: u32, build: impl FnOnce(Out) -> Out) -> Vec<u8> {
        build(Out::new(object, opcode)).finish()
    }

    fn feed(p: &mut Proto, bytes: &[u8]) {
        let mut fds = VecDeque::new();
        let mut used = 0;
        while let Some((o, op, args, len)) = message(&bytes[used..]).unwrap() {
            p.handle(o, op, args, &mut fds).unwrap();
            used += len;
        }
        assert_eq!(used, bytes.len());
    }

    /// The requests queued so far, as (object, opcode, argument bytes).
    fn sent(p: &mut Proto) -> Vec<(u64, u32, Vec<u8>)> {
        let bytes = std::mem::take(&mut p.out);
        let mut out = Vec::new();
        let mut used = 0;
        while let Some((o, op, args, len)) = message(&bytes[used..]).unwrap() {
            out.push((o, op, args.to_vec()));
            used += len;
        }
        out
    }

    #[test]
    fn strings_are_counted_with_their_nul_and_padded() {
        let m = Out::new(0, HANDSHAKE_NAME).string("Polter").finish();
        // Header, length 7, "Polter\0" and one byte of padding.
        assert_eq!(m.len(), 16 + 4 + 8);
        assert_eq!(&m[8..12], &28u32.to_ne_bytes());
        assert_eq!(&m[16..20], &7u32.to_ne_bytes());
        assert_eq!(&m[20..28], b"Polter\0\0");
        let mut a = In { b: &m[16..] };
        assert_eq!(a.string().unwrap().as_deref(), Some("Polter"));
        assert!(a.b.is_empty());
        // A length of zero is no string; a string without its NUL is refused.
        assert_eq!(In { b: &[0, 0, 0, 0] }.string().unwrap(), None);
        let bad = [2u32.to_ne_bytes(), *b"ab\0\0"].concat();
        let bad = [&bad[..4], b"abcd"].concat();
        assert!(In { b: &bad }.string().is_err());
    }

    #[test]
    fn messages_are_split_by_their_length() {
        let a = Out::new(5, 1).u32(7).finish();
        let b = Out::new(6, 2).u64(9).finish();
        let both = [a.clone(), b.clone()].concat();
        let (o, op, args, len) = message(&both).unwrap().unwrap();
        assert_eq!((o, op, args, len), (5, 1, &7u32.to_ne_bytes()[..], 20));
        assert!(message(&both[..len + 10]).unwrap().is_some());
        assert!(message(&b[..20]).unwrap().is_none());
        // A length shorter than the header is a broken stream.
        let mut broken = a.clone();
        broken[8..12].copy_from_slice(&8u32.to_ne_bytes());
        assert!(message(&broken).is_err());
    }

    /// Feeds events with a file descriptor (the keymap) beside them.
    fn feed_with_fd(p: &mut Proto, bytes: &[u8], fd: OwnedFd) {
        let mut fds = VecDeque::from([fd]);
        let (o, op, args, len) = message(bytes).unwrap().unwrap();
        assert_eq!(len, bytes.len());
        p.handle(o, op, args, &mut fds).unwrap();
        assert!(fds.is_empty());
    }

    /// The exchange with mutter 50.1 (libeis 1.5) in the GNOME test desktop, recorded with
    /// `POLTER_EIS_TRACE=1`: object ids, capability masks, serials and the order of events are
    /// the compositor's; strings are shortened.
    #[test]
    fn handshake_seat_and_devices() {
        const S: u64 = 0xff00_0000_0000_0000;
        let mut p = Proto::new();
        feed(&mut p, &ev(0, 0, |o| o.u32(1)));
        let reqs = sent(&mut p);
        assert_eq!(reqs[0], (0, HANDSHAKE_VERSION, 1u32.to_ne_bytes().to_vec()));
        assert_eq!(
            reqs[1],
            (0, HANDSHAKE_CONTEXT_TYPE, 2u32.to_ne_bytes().to_vec())
        );
        assert_eq!(reqs[2].1, HANDSHAKE_NAME);
        let announced: Vec<(String, u32)> = reqs[3..reqs.len() - 1]
            .iter()
            .map(|(_, op, args)| {
                assert_eq!(*op, HANDSHAKE_INTERFACE_VERSION);
                let mut a = In { b: args };
                (a.string().unwrap().unwrap(), a.u32().unwrap())
            })
            .collect();
        assert!(announced.contains(&("ei_connection".into(), 1)));
        assert!(announced.contains(&("ei_device".into(), 2)));
        assert!(announced.contains(&("ei_keyboard".into(), 1)));
        assert_eq!(reqs.last().unwrap().1, HANDSHAKE_FINISH);

        // The compositor's versions, the connection (serial 1), a ping, and the seat.
        let mut burst = Vec::new();
        for (name, v) in [
            ("ei_callback", 1),
            ("ei_connection", 1),
            ("ei_pingpong", 1),
            ("ei_seat", 1),
            ("ei_device", 2),
            ("ei_pointer", 1),
            ("ei_pointer_absolute", 1),
            ("ei_button", 1),
            ("ei_scroll", 1),
            ("ei_keyboard", 1),
        ] {
            burst.extend(ev(0, 1, |o| o.string(name).u32(v)));
        }
        burst.extend(ev(0, 2, |o| o.u32(1).u64(S).u32(1)));
        burst.extend(ev(S, 3, |o| o.u64(S + 1).u32(1)));
        burst.extend(ev(S, 1, |o| o.u64(S + 2).u32(1)));
        burst.extend(ev(S + 2, 1, |o| o.string("mutter default seat")));
        for (mask, name) in [
            (0x40u64, "ei_pointer"),
            (0x80, "ei_pointer_absolute"),
            (0x100, "ei_scroll"),
            (0x200, "ei_button"),
            (0x400, "ei_keyboard"),
        ] {
            burst.extend(ev(S + 2, 2, |o| o.u64(mask).string(name)));
        }
        burst.extend(ev(S + 2, 3, |o| o));
        feed(&mut p, &burst);
        assert_eq!(p.connection, Some(S));
        assert_eq!(
            sent(&mut p),
            vec![
                (S + 1, PINGPONG_DONE, 0u64.to_ne_bytes().to_vec()),
                (S + 2, SEAT_BIND, 0x7c0u64.to_ne_bytes().to_vec()),
            ]
        );

        // The relative pointer, with scroll and buttons, resumed at serial 2.
        let ptr = S + 3;
        let mut dev = ev(S + 2, 4, |o| o.u64(ptr).u32(2));
        dev.extend(ev(ptr, 1, |o| o.string("Polter virtual pointer")));
        dev.extend(ev(ptr, 2, |o| o.u32(1)));
        dev.extend(ev(ptr, 5, |o| o.u64(S + 4).string("ei_pointer").u32(1)));
        dev.extend(ev(ptr, 5, |o| o.u64(S + 5).string("ei_scroll").u32(1)));
        dev.extend(ev(ptr, 5, |o| o.u64(S + 6).string("ei_button").u32(1)));
        dev.extend(ev(ptr, 6, |o| o));
        dev.extend(ev(ptr, 7, |o| o.u32(2)));
        feed(&mut p, &dev);
        assert_eq!(
            sent(&mut p),
            vec![(
                ptr,
                DEVICE_START_EMULATING,
                [2u32.to_ne_bytes(), 1u32.to_ne_bytes()].concat()
            )]
        );

        // The keyboard: its keymap comes as a file, the modifiers right after it resumes.
        let kbd = S + 7;
        let mut k = ev(S + 2, 4, |o| o.u64(kbd).u32(2));
        k.extend(ev(kbd, 1, |o| o.string("Polter virtual keyboard")));
        k.extend(ev(kbd, 2, |o| o.u32(1)));
        k.extend(ev(kbd, 5, |o| o.u64(S + 8).string("ei_keyboard").u32(1)));
        feed(&mut p, &k);
        let text = "xkb_keymap { };";
        let path = std::env::temp_dir().join(format!("polter-ei-keymap-{}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let keymap = ev(S + 8, 1, |o| o.u32(1).u32(text.len() as u32));
        feed_with_fd(&mut p, &keymap, file.into());
        let mut k = ev(kbd, 6, |o| o);
        k.extend(ev(kbd, 7, |o| o.u32(3)));
        k.extend(ev(S + 8, 3, |o| o.u32(4).u32(0).u32(0).u32(0).u32(0)));
        feed(&mut p, &k);
        assert_eq!(p.keymap(), Some(text));
        assert_eq!(p.modifiers, Some(Modifiers::default()));
        assert_eq!(p.last_serial, 4);
        assert_eq!(sent(&mut p)[0].1, DEVICE_START_EMULATING);
        assert!(!p.ready(), "no absolute pointer yet");

        // The shared absolute pointer: one region per shared monitor, named by mapping id.
        let abs = S + 9;
        let mut dev = ev(S + 2, 4, |o| o.u64(abs).u32(2));
        dev.extend(ev(abs, 1, |o| {
            o.string("Polter shared virtual absolute pointer")
        }));
        dev.extend(ev(abs, 2, |o| o.u32(1)));
        dev.extend(ev(abs, 12, |o| {
            o.string("976087a6-100c-4915-ab8f-7293b5b96d8b")
        }));
        dev.extend(ev(abs, 4, |o| o.u32(0).u32(0).u32(1920).u32(1080).f32(1.0)));
        dev.extend(ev(abs, 12, |o| o.string("second")));
        dev.extend(ev(abs, 4, |o| {
            o.u32(1920).u32(0).u32(1280).u32(720).f32(1.0)
        }));
        dev.extend(ev(abs, 5, |o| {
            o.u64(S + 10).string("ei_pointer_absolute").u32(1)
        }));
        dev.extend(ev(abs, 5, |o| o.u64(S + 11).string("ei_scroll").u32(1)));
        dev.extend(ev(abs, 5, |o| o.u64(S + 12).string("ei_button").u32(1)));
        dev.extend(ev(abs, 6, |o| o));
        dev.extend(ev(abs, 7, |o| o.u32(5)));
        feed(&mut p, &dev);
        assert_eq!(sent(&mut p).len(), 1);
        assert!(p.ready());
        assert_eq!(
            p.absolute_target(Some("second"), (0, 0, 0, 0), 10.0, 20.0),
            Some((abs, S + 10, 1930.0, 20.0))
        );
        // Without a mapping id the rectangle finds the region.
        assert_eq!(
            p.absolute_target(None, (1920, 0, 1280, 720), 5.0, 5.0),
            Some((abs, S + 10, 1925.0, 5.0))
        );
        assert_eq!(
            p.absolute_target(Some("x"), (5000, 0, 10, 10), 1.0, 1.0),
            None
        );
        // Buttons and scrolling go to the first device that has them: the relative pointer.
        assert_eq!(p.device_with(Iface::Button), Some((ptr, S + 6)));

        // Caps Lock pressed at the computer: locked Lock (bit 1).
        feed(
            &mut p,
            &ev(S + 8, 3, |o| o.u32(6).u32(0).u32(2).u32(0).u32(0)),
        );
        assert_eq!(p.modifiers.map(|m| m.locked), Some(2));
        assert_eq!(p.modifier_reports, 2);

        // A paused device takes no events until resumed again, with a new sequence.
        feed(&mut p, &ev(kbd, 8, |o| o.u32(7)));
        assert!(p.device_with(Iface::Keyboard).is_none());
        feed(&mut p, &ev(kbd, 7, |o| o.u32(8)));
        assert_eq!(
            sent(&mut p),
            vec![(
                kbd,
                DEVICE_START_EMULATING,
                [8u32.to_ne_bytes(), 4u32.to_ne_bytes()].concat()
            )]
        );

        // A key in a frame of its own, stamped with the last serial.
        p.send(Out::new(S + 8, KEYBOARD_KEY).u32(58).u32(1));
        p.frame(kbd);
        let reqs = sent(&mut p);
        assert_eq!(
            reqs[0],
            (
                S + 8,
                KEYBOARD_KEY,
                [58u32.to_ne_bytes(), 1u32.to_ne_bytes()].concat()
            )
        );
        assert_eq!((reqs[1].0, reqs[1].1), (kbd, DEVICE_FRAME));
        assert_eq!(&reqs[1].2[..4], &8u32.to_ne_bytes());

        // A keymap change removes the keyboard, with its interfaces.
        feed(&mut p, &ev(kbd, 0, |o| o.u32(9)));
        assert!(p.device_with(Iface::Keyboard).is_none());
        assert!(!p.objects.contains_key(&(S + 8)));
        assert!(p.keymap().is_none());

        // A sync gets a callback of the client's own numbering.
        let id = p.sync().unwrap();
        assert_eq!(id, 1);
        assert_eq!(
            sent(&mut p),
            vec![(
                S,
                CONNECTION_SYNC,
                [1u64.to_ne_bytes().to_vec(), 1u32.to_ne_bytes().to_vec()].concat()
            )]
        );
        feed(&mut p, &ev(1, 0, |o| o.u64(0)));
        assert_eq!(p.done_callbacks, vec![1]);

        feed(&mut p, &ev(S, 0, |o| o.u32(10).u32(0).string("bye")));
        assert!(p.disconnected.is_some());
    }

    #[test]
    fn text_is_cut_at_character_boundaries() {
        assert!(utf8_pieces("", 4).is_empty());
        assert_eq!(utf8_pieces("abcdef", 4), vec!["abcd", "ef"]);
        // ệ is three bytes: it never splits, even past the limit.
        assert_eq!(utf8_pieces("aệb", 3), vec!["a", "ệ", "b"]);
        assert_eq!(utf8_pieces("aệb", 2), vec!["a", "ệ", "b"]);
        let long = "ạ".repeat(100);
        assert!(utf8_pieces(&long, TEXT_LIMIT)
            .iter()
            .all(|p| p.len() <= TEXT_LIMIT && !p.is_empty()));
    }

    /// A small self-contained keymap: digits and letters as on a US layout, Return, Shift,
    /// Caps Lock and a Level 3 key (AltGr) that gives ß on S.
    const KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "t" { minimum = 8; maximum = 255;
  <AE01> = 10; <AC01> = 38; <AC02> = 39; <RTRN> = 36; <LFSH> = 50; <CAPS> = 66; <RALT> = 108; };
xkb_types "t" { virtual_modifiers LevelThree;
  type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
  type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2;
    level_name[Level1] = "Base"; level_name[Level2] = "Shift"; };
  type "ALPHABETIC" { modifiers = Shift+Lock; map[Shift] = Level2; map[Lock] = Level2;
    level_name[Level1] = "Base"; level_name[Level2] = "Caps"; };
  type "FOUR_LEVEL_ALPHABETIC" { modifiers = Shift+Lock+LevelThree;
    map[Shift] = Level2; map[Lock] = Level2; map[LevelThree] = Level3;
    map[Shift+LevelThree] = Level4; map[Lock+LevelThree] = Level4;
    level_name[Level1] = "1"; level_name[Level2] = "2"; level_name[Level3] = "3";
    level_name[Level4] = "4"; }; };
xkb_compatibility "t" { virtual_modifiers LevelThree;
  interpret Shift_L { action = SetMods(modifiers = Shift); };
  interpret Caps_Lock { action = LockMods(modifiers = Lock); };
  interpret ISO_Level3_Shift { virtualModifier = LevelThree;
    action = SetMods(modifiers = LevelThree); }; };
xkb_symbols "t" {
  key <AE01> { type = "TWO_LEVEL", [ 1, exclam ] };
  key <AC01> { type = "ALPHABETIC", [ a, A ] };
  key <AC02> { type = "FOUR_LEVEL_ALPHABETIC", [ s, S, ssharp, section ] };
  key <RTRN> { type = "ONE_LEVEL", [ Return ] };
  key <LFSH> { type = "ONE_LEVEL", [ Shift_L ] };
  key <CAPS> { type = "ONE_LEVEL", [ Caps_Lock ] };
  key <RALT> { type = "ONE_LEVEL", [ ISO_Level3_Shift ] };
  modifier_map Shift { <LFSH> }; modifier_map Lock { <CAPS> }; modifier_map Mod5 { <RALT> }; };
};"#;

    /// Needs libxkbcommon (loaded at run time); skips where it is missing.
    #[test]
    fn keysyms_are_found_in_the_keymap() {
        if xkb().is_none() {
            eprintln!("skipped: no libxkbcommon here");
            return;
        }
        let mut k = Keymap::new(KEYMAP).expect("the test keymap compiles");
        let none = Modifiers::default();
        let caps = Modifiers {
            locked: k.lock_bit,
            ..none
        };
        let stroke = |key, mods: &[u32]| {
            Some(Stroke {
                key,
                mods: mods.to_vec(),
            })
        };
        assert_eq!((k.shift, k.level3), (Some(42), Some(100)));
        assert_eq!(k.stroke(0x61, &none), stroke(30, &[])); // a
        assert_eq!(k.stroke(0x41, &none), stroke(30, &[42])); // A
        assert_eq!(k.stroke(0x31, &none), stroke(2, &[])); // 1
        assert_eq!(k.stroke(0x21, &none), stroke(2, &[42])); // !
        assert_eq!(k.stroke(0xff0d, &none), stroke(28, &[])); // Return
        assert_eq!(k.stroke(0xdf, &none), stroke(31, &[100])); // ß
        assert_eq!(k.stroke(0xa7, &none), stroke(31, &[42, 100])); // §
                                                                   // With Caps Lock on, a lower case letter needs Shift; digits do not change.
        assert!(k.caps_lock(&caps) && !k.caps_lock(&none));
        assert_eq!(k.stroke(0x61, &caps), stroke(30, &[42]));
        assert_eq!(k.stroke(0x41, &caps), stroke(30, &[]));
        assert_eq!(k.stroke(0x31, &caps), stroke(2, &[]));
        // A Vietnamese letter is not in this layout.
        assert_eq!(k.stroke(0x0100_1ea1, &none), None);
    }
}
