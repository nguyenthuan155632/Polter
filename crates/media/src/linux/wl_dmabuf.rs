//! GPU buffers (DMA-BUF) the wlroots captures (`wlr.rs`, `ext_capture.rs`) ask the compositor
//! to copy the screen into, so a hardware encoder takes the picture without a copy through the
//! CPU (see `dmabuf.rs`).
//!
//! A capture uses them only when the encoder side imports DMA-BUF ([`import_caps`]), the
//! compositor copies on the same GPU and both sides take a common format and modifier, and the
//! picture needs no rotation or flip (those are done on the CPU for shared memory). The buffers
//! are allocated with GBM and handed to the compositor through `zwp_linux_dmabuf_v1`; a small
//! ring of them lets the encoder hold a few pictures while the next one is copied. Anything
//! that does not work sends the rest of the stream back to shared memory.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_buffer;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_feedback_v1 as feedback,
    zwp_linux_dmabuf_v1 as linux_dmabuf,
};

use super::dmabuf::{
    forbid_layout, import_caps, rgb_swapped, same_gpu, DmaBufFrame, ImportCaps, Route,
};
use super::gbm::{GbmBuffer, GbmDevice};
use crate::pixel::PixelBuffer;

pub(super) use linux_dmabuf::ZwpLinuxDmabufV1;

/// Buffers made when a ring starts.
const RING_START: usize = 2;
/// Most buffers in a ring: the encoder and the capture's kept picture hold up to three.
const RING_MAX: usize = 4;
/// Longest time every buffer may stay held before the stream goes back to shared memory.
const HELD_LIMIT: Duration = Duration::from_secs(1);
/// Round trips waited for the compositor to accept or refuse a buffer.
const CREATE_ROUND_TRIPS: usize = 4;
/// How often a capture waiting for damage looks whether the encoder refused the route.
pub(super) const ROUTE_CHECK: Duration = Duration::from_millis(100);
/// Wait before a capture asks again for a buffer when all are held.
pub(super) const BUSY_RETRY: Duration = Duration::from_millis(4);

/// A rectangle in buffer pixels: x, y, width, height.
pub(super) type Rect = (i32, i32, i32, i32);

/// The smallest rectangle around both.
pub(super) fn union(a: Option<Rect>, b: Rect) -> Rect {
    let Some(a) = a else {
        return b;
    };
    let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
    let (x1, y1) = ((a.0 + a.2).max(b.0 + b.2), (a.1 + a.3).max(b.1 + b.3));
    (x0, y0, x1 - x0, y1 - y0)
}

/// A device number sent as a `wl_array` (`dev_t`, native byte order).
pub(super) fn parse_dev_t(bytes: &[u8]) -> Option<u64> {
    match bytes.len() {
        8 => Some(u64::from_ne_bytes(bytes.try_into().ok()?)),
        4 => Some(u64::from(u32::from_ne_bytes(bytes.try_into().ok()?))),
        _ => None,
    }
}

/// Modifiers sent as a `wl_array` of 64-bit values.
pub(super) fn parse_modifiers(bytes: &[u8]) -> Vec<u64> {
    let (entries, _) = bytes.as_chunks::<8>();
    entries.iter().map(|c| u64::from_ne_bytes(*c)).collect()
}

/// The format table of a feedback object: 16-byte entries of a 32-bit format, 4 bytes of
/// padding and a 64-bit modifier.
pub(super) fn parse_format_table(bytes: &[u8]) -> Vec<(u32, u64)> {
    let (entries, _) = bytes.as_chunks::<16>();
    entries
        .iter()
        .map(|e| {
            let format = u32::from_ne_bytes([e[0], e[1], e[2], e[3]]);
            let mut modifier = [0u8; 8];
            modifier.copy_from_slice(&e[8..]);
            (format, u64::from_ne_bytes(modifier))
        })
        .collect()
}

/// The entries of `table` a tranche names by their 16-bit indices.
pub(super) fn tranche_pairs(table: &[(u32, u64)], indices: &[u8]) -> Vec<(u32, u64)> {
    let (entries, _) = indices.as_chunks::<2>();
    entries
        .iter()
        .filter_map(|c| table.get(u16::from_ne_bytes(*c) as usize).copied())
        .collect()
}

/// Reads a format table the compositor sent (mapped read-only and private, as the protocol
/// asks); empty when it cannot be mapped.
fn read_format_table(fd: &OwnedFd, size: u32) -> Vec<(u32, u64)> {
    let len = size as usize;
    if len == 0 {
        return Vec::new();
    }
    // SAFETY: maps `len` bytes of the table read-only; the result is checked.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Vec::new();
    }
    // SAFETY: the mapping is `len` bytes long until the munmap below.
    let table = parse_format_table(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) });
    // SAFETY: unmaps exactly the mapping made above.
    unsafe { libc::munmap(ptr, len) };
    table
}

/// What the compositor offers for copies into GPU buffers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Offer {
    /// The GPU the compositor copies on, when it says.
    pub device: Option<u64>,
    /// DRM formats and their modifiers (`None`: the compositor does not say which).
    pub formats: Vec<(u32, Option<Vec<u64>>)>,
}

/// A layout both sides take: the DRM format and the modifiers to allocate with, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Choice {
    pub fourcc: u32,
    pub modifiers: Vec<u64>,
}

/// Whether a stream may copy into GPU buffers and in which layout; the reason when not.
/// `normal`: the picture needs no rotation or flip.
pub(super) fn choose(
    caps: Option<&ImportCaps>,
    offer: &Offer,
    normal: bool,
    same: impl Fn(u64, u64) -> bool,
) -> Result<Choice, &'static str> {
    let caps = caps.ok_or("nothing imports GPU pictures")?;
    if !normal {
        return Err("the picture is rotated or flipped, which is done in memory");
    }
    if offer.formats.is_empty() {
        return Err("the compositor offers no GPU buffers");
    }
    match offer.device {
        Some(device) if !same(device, caps.device) => {
            return Err("the compositor copies on another GPU than the encoder's");
        }
        None if !caps.only_gpu => {
            return Err("the compositor does not say which GPU it copies on");
        }
        _ => {}
    }
    for fourcc in caps.fourccs() {
        if rgb_swapped(fourcc).is_none() {
            continue;
        }
        let offered: Vec<&Option<Vec<u64>>> = offer
            .formats
            .iter()
            .filter(|(f, _)| *f == fourcc)
            .map(|(_, mods)| mods)
            .collect();
        if offered.is_empty() {
            continue;
        }
        let any = offered.iter().any(|m| m.is_none());
        let modifiers: Vec<u64> = caps
            .modifiers(fourcc)
            .into_iter()
            .filter(|m| {
                any || offered
                    .iter()
                    .any(|list| list.as_ref().is_some_and(|l| l.contains(m)))
            })
            .collect();
        if !modifiers.is_empty() {
            return Ok(Choice { fourcc, modifiers });
        }
    }
    Err("the compositor and the encoder share no GPU buffer layout")
}

/// What a ring does for the next copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    /// Copy into this buffer.
    Reuse(usize),
    /// Make one more buffer.
    Grow,
    /// Every buffer is held and the ring is full.
    Wait,
}

/// The ring's choice given which buffers a picture still holds: grow to [`RING_START`] first,
/// then the first free buffer, then grow up to [`RING_MAX`].
pub(super) fn pick(held: &[bool]) -> Pick {
    if held.len() < RING_START {
        return Pick::Grow;
    }
    match held.iter().position(|h| !h) {
        Some(i) => Pick::Reuse(i),
        None if held.len() < RING_MAX => Pick::Grow,
        None => Pick::Wait,
    }
}

/// A complete default feedback: the main device and every format and modifier.
pub(super) type Feedback = (Option<u64>, Vec<(u32, u64)>);

/// Events of the `zwp_linux_dmabuf_v1` objects, kept in a capture's state.
#[derive(Default)]
pub(super) struct DmabufEvents {
    table: Vec<(u32, u64)>,
    main_device: Option<u64>,
    pairs: Vec<(u32, u64)>,
    /// The default feedback once complete.
    pub feedback: Option<Feedback>,
    /// Answers to buffer creations: the creation's number and the buffer, or `None` when the
    /// compositor refused it.
    created: Vec<(u32, Option<wl_buffer::WlBuffer>)>,
}

impl DmabufEvents {
    /// What the default feedback offers for a format; `None` without feedback.
    pub(super) fn offer_for(&self, fourcc: u32) -> Offer {
        match &self.feedback {
            Some((device, pairs)) => Offer {
                device: *device,
                formats: vec![(
                    fourcc,
                    Some(
                        pairs
                            .iter()
                            .filter(|(f, _)| *f == fourcc)
                            .map(|(_, m)| *m)
                            .collect(),
                    ),
                )],
            },
            None => Offer {
                device: None,
                formats: vec![(fourcc, None)],
            },
        }
    }
}

/// A capture state that keeps [`DmabufEvents`].
pub(super) trait DmabufState {
    fn dmabuf(&mut self) -> &mut DmabufEvents;
}

/// Handles the `zwp_linux_dmabuf_v1` objects of a capture (see `delegate_dispatch!`).
pub(super) struct DmabufHandler;

impl<D> Dispatch<linux_dmabuf::ZwpLinuxDmabufV1, (), D> for DmabufHandler
where
    D: Dispatch<linux_dmabuf::ZwpLinuxDmabufV1, ()>,
{
    fn event(
        _: &mut D,
        _: &linux_dmabuf::ZwpLinuxDmabufV1,
        _: linux_dmabuf::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
    }
}

impl<D> Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, (), D> for DmabufHandler
where
    D: Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()> + DmabufState,
{
    fn event(
        state: &mut D,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        event: feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
        let d = state.dmabuf();
        match event {
            feedback::Event::FormatTable { fd, size } => d.table = read_format_table(&fd, size),
            feedback::Event::MainDevice { device } => d.main_device = parse_dev_t(&device),
            feedback::Event::TrancheFormats { indices } => {
                let pairs = tranche_pairs(&d.table, &indices);
                d.pairs.extend(pairs);
            }
            feedback::Event::Done => {
                let pairs = std::mem::take(&mut d.pairs);
                d.feedback = Some((d.main_device, pairs));
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<params::ZwpLinuxBufferParamsV1, u32, D> for DmabufHandler
where
    D: Dispatch<params::ZwpLinuxBufferParamsV1, u32>
        + Dispatch<wl_buffer::WlBuffer, ()>
        + DmabufState
        + 'static,
{
    fn event(
        state: &mut D,
        _: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
        let d = state.dmabuf();
        match event {
            params::Event::Created { buffer } => d.created.push((*id, Some(buffer))),
            params::Event::Failed => d.created.push((*id, None)),
            _ => {}
        }
    }

    fn event_created_child(
        opcode: u16,
        qhandle: &QueueHandle<D>,
    ) -> Arc<dyn wayland_client::backend::ObjectData> {
        match opcode {
            params::EVT_CREATED_OPCODE => qhandle.make_data::<wl_buffer::WlBuffer, _>(()),
            _ => panic!("zwp_linux_buffer_params_v1 creates no object with event {opcode}"),
        }
    }
}

/// Binds `zwp_linux_dmabuf_v1` (version 3 to 5: version 6 no longer names the main device)
/// and, from version 4, reads its default feedback; `None` without the global.
pub(super) fn bind<D>(
    globals: &wayland_client::globals::GlobalList,
    queue: &mut EventQueue<D>,
    state: &mut D,
) -> Option<linux_dmabuf::ZwpLinuxDmabufV1>
where
    D: Dispatch<linux_dmabuf::ZwpLinuxDmabufV1, ()>
        + Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()>
        + DmabufState
        + 'static,
{
    use wayland_client::Proxy;
    let qh = queue.handle();
    let dmabuf: linux_dmabuf::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=5, ()).ok()?;
    if dmabuf.version() >= 4 {
        let fb = dmabuf.get_default_feedback(&qh, ());
        for _ in 0..CREATE_ROUND_TRIPS {
            if queue.roundtrip(state).is_err() || state.dmabuf().feedback.is_some() {
                break;
            }
        }
        fb.destroy();
    }
    Some(dmabuf)
}

/// Opens GBM on the encoder's render node (in tests, with the stand-in library when set).
fn open_device(node: &Path) -> Result<Arc<GbmDevice>, String> {
    #[cfg(test)]
    if let Some(library) = tests::GBM_LIBRARY.lock().unwrap().clone() {
        return GbmDevice::open_with(&library, node);
    }
    GbmDevice::open(node)
}

/// One buffer of a ring.
struct Slot {
    /// Held by every picture of the buffer too: the buffer is free when only the ring holds it.
    gbm: Arc<GbmBuffer>,
    wl: wl_buffer::WlBuffer,
    /// Never copied into: the whole buffer is stale.
    fresh: bool,
    /// What changed on the screen since the buffer was last copied into.
    stale: Option<Rect>,
}

/// Buffers of one size and layout, used in turn.
struct Ring {
    width: u32,
    height: u32,
    choice: Choice,
    slots: Vec<Slot>,
}

impl Ring {
    fn destroy(self) {
        for slot in self.slots {
            slot.wl.destroy();
        }
    }
}

/// Why a buffer could not be made.
enum MakeError {
    /// GBM could not allocate or export it.
    Allocation(String),
    /// The compositor refused it (`failed`), with the buffer's modifier.
    Refused(u64),
    Lost(String),
}

/// What a capture copies into next.
pub(super) enum Target {
    /// This buffer of the ring.
    Gpu(usize, wl_buffer::WlBuffer),
    /// Every buffer is held: ask again shortly.
    Busy,
    /// Shared memory (for the rest of the stream).
    Memory,
}

/// The GPU-buffer side of one capture stream: its route, its GBM device and its ring.
pub(super) struct GpuCapture {
    caps: Option<ImportCaps>,
    route: Arc<Route>,
    off: bool,
    device: Option<Arc<GbmDevice>>,
    ring: Option<Ring>,
    next_id: u32,
    /// A copy into a GPU buffer arrived in this stream.
    worked: bool,
    busy_since: Option<Instant>,
}

impl GpuCapture {
    /// A stream's GPU side; off from the start when `allowed` is false or nothing imports.
    pub(super) fn new(allowed: bool) -> GpuCapture {
        let caps = if allowed { import_caps() } else { None };
        GpuCapture {
            off: caps.is_none(),
            caps,
            route: Route::new(),
            device: None,
            ring: None,
            next_id: 0,
            worked: false,
            busy_since: None,
        }
    }

    /// Whether the stream still copies into GPU buffers; false for good once the encoder
    /// refused the route or something failed.
    pub(super) fn active(&mut self) -> bool {
        if !self.off && self.route.refused() {
            self.off = true;
            self.drop_ring();
        }
        !self.off
    }

    /// Sends the rest of the stream to shared memory, saying why once.
    pub(super) fn fall_back(&mut self, why: &str) {
        if !self.off {
            self.off = true;
            self.route.refuse(why);
        }
        self.drop_ring();
    }

    /// Lets go of the buffers; pictures still held keep theirs until they are dropped.
    pub(super) fn drop_ring(&mut self) {
        if let Some(ring) = self.ring.take() {
            ring.destroy();
        }
        self.busy_since = None;
    }

    /// The layout to copy in, given what the compositor offers; falls back when there is none.
    pub(super) fn choose(&mut self, offer: &Offer, normal: bool) -> Option<Choice> {
        if !self.active() {
            return None;
        }
        match choose(self.caps.as_ref(), offer, normal, same_gpu) {
            Ok(choice) => Some(choice),
            Err(why) => {
                self.fall_back(why);
                None
            }
        }
    }

    /// The buffer to copy the next `width` x `height` picture into, in `choice`.
    pub(super) fn target<D>(
        &mut self,
        choice: &Choice,
        width: u32,
        height: u32,
        dmabuf: Option<&linux_dmabuf::ZwpLinuxDmabufV1>,
        queue: &mut EventQueue<D>,
        state: &mut D,
    ) -> Target
    where
        D: Dispatch<params::ZwpLinuxBufferParamsV1, u32> + DmabufState + 'static,
    {
        let Some(dmabuf) = dmabuf else {
            self.fall_back("the compositor offers no zwp_linux_dmabuf_v1");
            return Target::Memory;
        };
        if self.device.is_none() {
            let node = self
                .caps
                .as_ref()
                .map(|c| c.node.clone())
                .unwrap_or_default();
            match open_device(&node) {
                Ok(device) => self.device = Some(device),
                Err(why) => {
                    self.fall_back(&format!("cannot open GBM: {why}"));
                    return Target::Memory;
                }
            }
        }
        let same_ring = self
            .ring
            .as_ref()
            .is_some_and(|r| (r.width, r.height) == (width, height) && r.choice == *choice);
        if !same_ring {
            self.drop_ring();
            self.ring = Some(Ring {
                width,
                height,
                choice: choice.clone(),
                slots: Vec::new(),
            });
        }
        loop {
            let held: Vec<bool> = self.ring.as_ref().map_or(Vec::new(), |r| {
                r.slots
                    .iter()
                    .map(|s| Arc::strong_count(&s.gbm) > 1)
                    .collect()
            });
            match pick(&held) {
                Pick::Reuse(i) => {
                    self.busy_since = None;
                    let wl = self.ring.as_ref().expect("ring").slots[i].wl.clone();
                    return Target::Gpu(i, wl);
                }
                Pick::Wait => {
                    let since = *self.busy_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= HELD_LIMIT {
                        self.fall_back("the encoder keeps every GPU buffer");
                        return Target::Memory;
                    }
                    return Target::Busy;
                }
                Pick::Grow => match self.make(dmabuf, width, height, choice, queue, state) {
                    Ok(slot) => self.ring.as_mut().expect("ring").slots.push(slot),
                    Err(MakeError::Allocation(why)) => {
                        self.fall_back(&why);
                        return Target::Memory;
                    }
                    Err(MakeError::Refused(modifier)) => {
                        forbid_layout(choice.fourcc, modifier);
                        self.fall_back("the compositor refused a GPU buffer");
                        return Target::Memory;
                    }
                    Err(MakeError::Lost(why)) => {
                        self.fall_back(&why);
                        return Target::Memory;
                    }
                },
            }
        }
    }

    /// Allocates a buffer and has the compositor make a `wl_buffer` of it (`create`, so a
    /// refusal is an event, not a protocol error).
    fn make<D>(
        &mut self,
        dmabuf: &linux_dmabuf::ZwpLinuxDmabufV1,
        width: u32,
        height: u32,
        choice: &Choice,
        queue: &mut EventQueue<D>,
        state: &mut D,
    ) -> Result<Slot, MakeError>
    where
        D: Dispatch<params::ZwpLinuxBufferParamsV1, u32> + DmabufState + 'static,
    {
        let device = self.device.as_ref().expect("device");
        let gbm = device
            .allocate(width, height, choice.fourcc, &choice.modifiers)
            .map_err(MakeError::Allocation)?;
        let planes = gbm.export().map_err(MakeError::Allocation)?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let qh = queue.handle();
        let p = dmabuf.create_params(&qh, id);
        let (hi, lo) = ((gbm.modifier >> 32) as u32, gbm.modifier as u32);
        for (i, plane) in planes.iter().enumerate() {
            p.add(
                plane.fd.as_fd(),
                i as u32,
                plane.offset,
                plane.pitch,
                hi,
                lo,
            );
        }
        p.create(
            width as i32,
            height as i32,
            choice.fourcc,
            params::Flags::empty(),
        );
        let mut answer = None;
        for _ in 0..CREATE_ROUND_TRIPS {
            queue
                .roundtrip(state)
                .map_err(|e| MakeError::Lost(format!("compositor connection: {e}")))?;
            let created = &mut state.dmabuf().created;
            if let Some(at) = created.iter().position(|(i, _)| *i == id) {
                answer = Some(created.remove(at).1);
                break;
            }
        }
        p.destroy();
        drop(planes);
        match answer {
            Some(Some(wl)) => Ok(Slot {
                gbm: Arc::new(gbm),
                wl,
                fresh: true,
                stale: None,
            }),
            Some(None) => Err(MakeError::Refused(gbm.modifier)),
            None => Err(MakeError::Lost(
                "the compositor did not answer a GPU buffer".into(),
            )),
        }
    }

    /// The damage to send with a copy into buffer `slot`: all of a new buffer, else what
    /// changed since it was last copied into (`None`: nothing).
    pub(super) fn damage(&self, slot: usize) -> Option<Rect> {
        let ring = self.ring.as_ref()?;
        let s = ring.slots.get(slot)?;
        if s.fresh {
            Some((0, 0, ring.width as i32, ring.height as i32))
        } else {
            s.stale
        }
    }

    /// A copy into `slot` arrived; `changed` is what the compositor said changed (`None`:
    /// assume everything). The other buffers miss that change.
    pub(super) fn filled(&mut self, slot: usize, changed: Option<Rect>) {
        let Some(ring) = &mut self.ring else {
            return;
        };
        let changed = changed.unwrap_or((0, 0, ring.width as i32, ring.height as i32));
        for (i, s) in ring.slots.iter_mut().enumerate() {
            if i == slot {
                s.fresh = false;
                s.stale = None;
            } else {
                s.stale = Some(union(s.stale, changed));
            }
        }
    }

    /// The picture of buffer `slot`, which holds the buffer while it lives; `None` (and shared
    /// memory from now on) when it cannot be exported.
    pub(super) fn picture(&mut self, slot: usize) -> Option<PixelBuffer> {
        let caps_device = self.caps.as_ref().map(|c| c.device);
        let ring = self.ring.as_ref()?;
        let s = ring.slots.get(slot)?;
        match s.gbm.export() {
            Ok(planes) => {
                self.worked = true;
                let frame = DmaBufFrame {
                    width: ring.width,
                    height: ring.height,
                    fourcc: s.gbm.fourcc,
                    modifier: s.gbm.modifier,
                    planes,
                    device: caps_device,
                    route: Arc::clone(&self.route),
                    hold: Some(Box::new(Arc::clone(&s.gbm))),
                };
                Some(PixelBuffer::from_dmabuf(Arc::new(frame)))
            }
            Err(why) => {
                self.fall_back(&why);
                None
            }
        }
    }

    /// A copy into `slot` failed: a layout that never worked in this stream is not offered
    /// again; the stream goes to shared memory.
    pub(super) fn copy_failed(&mut self, slot: usize) {
        if !self.worked {
            if let Some(s) = self.ring.as_ref().and_then(|r| r.slots.get(slot)) {
                forbid_layout(s.gbm.fourcc, s.gbm.modifier);
            }
        }
        self.fall_back("the compositor could not copy into a GPU buffer");
    }

    /// The stream's route, for tests.
    #[cfg(test)]
    pub(super) fn route(&self) -> &Arc<Route> {
        &self.route
    }
}

impl Drop for GpuCapture {
    fn drop(&mut self) {
        self.drop_ring();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::dmabuf::{
        clear_failures, set_test_caps, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID,
        DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    };
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The GBM library [`open_device`] uses instead of the system one.
    pub(in crate::linux) static GBM_LIBRARY: Mutex<Option<String>> = Mutex::new(None);

    const Y_TILED: u64 = 0x0100_0000_0000_0002;
    const CCS: u64 = 0x0100_0000_0000_0004;

    /// Serializes tests that set the DMA-BUF globals, and clears them after.
    pub(in crate::linux) struct Globals(#[allow(dead_code)] MutexGuard<'static, ()>);

    impl Globals {
        pub(in crate::linux) fn set(caps: Option<ImportCaps>) -> Globals {
            static SERIAL: Mutex<()> = Mutex::new(());
            let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            clear_failures();
            set_test_caps(Some(caps));
            Globals(guard)
        }
    }

    impl Drop for Globals {
        fn drop(&mut self) {
            set_test_caps(None);
            clear_failures();
            *GBM_LIBRARY.lock().unwrap() = None;
        }
    }

    fn caps(only_gpu: bool) -> ImportCaps {
        ImportCaps {
            node: "/dev/dri/renderD128".into(),
            device: 0xe280,
            formats: vec![
                (
                    DRM_FORMAT_XRGB8888,
                    vec![CCS, Y_TILED, DRM_FORMAT_MOD_LINEAR],
                ),
                (DRM_FORMAT_ABGR8888, vec![DRM_FORMAT_MOD_LINEAR]),
            ],
            only_gpu,
        }
    }

    fn same(a: u64, b: u64) -> bool {
        a == b
    }

    fn offer(device: Option<u64>, formats: &[(u32, Option<&[u64]>)]) -> Offer {
        Offer {
            device,
            formats: formats
                .iter()
                .map(|(f, m)| (*f, m.map(|m| m.to_vec())))
                .collect(),
        }
    }

    #[test]
    fn device_numbers_and_modifier_arrays_parse() {
        let dev: u64 = 0xe280;
        assert_eq!(parse_dev_t(&dev.to_ne_bytes()), Some(0xe280));
        assert_eq!(parse_dev_t(&0xe281u32.to_ne_bytes()), Some(0xe281));
        assert_eq!(parse_dev_t(&[1, 2, 3]), None);
        assert_eq!(parse_dev_t(&[]), None);
        let mut mods = Vec::new();
        for m in [Y_TILED, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID] {
            mods.extend_from_slice(&m.to_ne_bytes());
        }
        mods.push(7); // a stray byte is ignored
        assert_eq!(
            parse_modifiers(&mods),
            [Y_TILED, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
        );
    }

    #[test]
    fn format_tables_and_tranches_parse() {
        let mut table = Vec::new();
        for (f, m) in [
            (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            (DRM_FORMAT_XRGB8888, Y_TILED),
            (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID),
        ] {
            table.extend_from_slice(&f.to_ne_bytes());
            table.extend_from_slice(&[0xaa; 4]);
            table.extend_from_slice(&m.to_ne_bytes());
        }
        table.extend_from_slice(&[0; 8]); // a short entry is ignored
        let parsed = parse_format_table(&table);
        assert_eq!(
            parsed,
            [
                (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
                (DRM_FORMAT_XRGB8888, Y_TILED),
                (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID)
            ]
        );
        let mut indices = Vec::new();
        for i in [2u16, 0, 9] {
            indices.extend_from_slice(&i.to_ne_bytes());
        }
        assert_eq!(
            tranche_pairs(&parsed, &indices),
            [
                (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID),
                (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)
            ],
            "an index past the table is ignored"
        );
        // Through a real descriptor, as the compositor sends it.
        // SAFETY: memfd_create with a valid name; checked below.
        let fd = unsafe { libc::memfd_create(c"table".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: a new descriptor owned by nothing else.
        let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        // SAFETY: writes from a live slice into our memfd.
        let n = unsafe { libc::write(fd.as_raw_fd(), table.as_ptr().cast(), table.len()) };
        assert_eq!(n as usize, table.len());
        assert_eq!(read_format_table(&fd, 48), parsed);
        assert!(read_format_table(&fd, 0).is_empty());
    }

    #[test]
    fn modifiers_intersect_in_the_encoder_order() {
        let _g = Globals::set(None);
        let caps = caps(false);
        let both = offer(
            Some(0xe280),
            &[(
                DRM_FORMAT_XRGB8888,
                Some(&[DRM_FORMAT_MOD_LINEAR, CCS, 0x77]),
            )],
        );
        assert_eq!(
            choose(Some(&caps), &both, true, same),
            Ok(Choice {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![CCS, DRM_FORMAT_MOD_LINEAR]
            })
        );
        // The encoder's preferred format first, when the compositor offers several.
        let two = offer(
            Some(0xe280),
            &[
                (DRM_FORMAT_ABGR8888, Some(&[DRM_FORMAT_MOD_LINEAR])),
                (DRM_FORMAT_XRGB8888, Some(&[Y_TILED])),
            ],
        );
        assert_eq!(
            choose(Some(&caps), &two, true, same).unwrap().fourcc,
            DRM_FORMAT_XRGB8888
        );
        // Without a common modifier for the first format, the next format.
        let next = offer(
            Some(0xe280),
            &[
                (DRM_FORMAT_XRGB8888, Some(&[0x77])),
                (DRM_FORMAT_ABGR8888, Some(&[DRM_FORMAT_MOD_LINEAR])),
            ],
        );
        assert_eq!(
            choose(Some(&caps), &next, true, same).unwrap().fourcc,
            DRM_FORMAT_ABGR8888
        );
        // A layout that failed is not chosen again.
        forbid_layout(DRM_FORMAT_XRGB8888, CCS);
        assert_eq!(
            choose(Some(&caps), &both, true, same).unwrap().modifiers,
            [DRM_FORMAT_MOD_LINEAR]
        );
    }

    #[test]
    fn the_decision_falls_back_where_it_must() {
        let _g = Globals::set(None);
        let any = offer(None, &[(DRM_FORMAT_XRGB8888, None)]);
        let here = offer(Some(0xe280), &[(DRM_FORMAT_XRGB8888, Some(&[Y_TILED]))]);
        // Nothing imports.
        assert!(choose(None, &here, true, same).is_err());
        // Another GPU.
        let there = offer(Some(0xe281), &[(DRM_FORMAT_XRGB8888, Some(&[Y_TILED]))]);
        assert!(choose(Some(&caps(true)), &there, true, same).is_err());
        assert!(choose(Some(&caps(true)), &there, true, |_, _| true).is_ok());
        // No common modifier, or no common format.
        let odd = offer(Some(0xe280), &[(DRM_FORMAT_XRGB8888, Some(&[0x77]))]);
        assert!(choose(Some(&caps(true)), &odd, true, same).is_err());
        let nv12 = offer(Some(0xe280), &[(0x3231_564e, None)]);
        assert!(choose(Some(&caps(true)), &nv12, true, same).is_err());
        // A rotated or flipped picture.
        assert!(choose(Some(&caps(true)), &here, false, same).is_err());
        // No offer at all.
        assert!(choose(Some(&caps(true)), &Offer::default(), true, same).is_err());
        // An offer that names no GPU and no modifiers: only with one GPU, with the encoder's
        // modifiers.
        assert!(choose(Some(&caps(false)), &any, true, same).is_err());
        assert_eq!(
            choose(Some(&caps(true)), &any, true, same)
                .unwrap()
                .modifiers,
            [CCS, Y_TILED, DRM_FORMAT_MOD_LINEAR]
        );
    }

    #[test]
    fn a_refused_route_or_missing_caps_turn_the_stream_to_memory() {
        let _g = Globals::set(None);
        let mut off = GpuCapture::new(true);
        assert!(!off.active(), "nothing imports");
        drop(_g);
        let _g = Globals::set(Some(caps(true)));
        assert!(
            !GpuCapture::new(false).active(),
            "not allowed (window stills)"
        );
        let mut gpu = GpuCapture::new(true);
        assert!(gpu.active());
        let here = offer(Some(0xe280), &[(DRM_FORMAT_XRGB8888, Some(&[Y_TILED]))]);
        assert!(gpu.choose(&here, true).is_some());
        gpu.route().refuse("the encoder reads memory");
        assert!(!gpu.active());
        assert!(gpu.choose(&here, true).is_none());
        // A failed choice refuses the route itself, once.
        let mut gpu = GpuCapture::new(true);
        assert!(gpu.choose(&here, false).is_none());
        assert!(gpu.route().refused());
        assert!(!gpu.active());
        assert_eq!(
            gpu.route().reason().as_deref(),
            Some("the picture is rotated or flipped, which is done in memory")
        );
    }

    #[test]
    fn held_buffers_are_not_reused_and_the_ring_stops_growing() {
        assert_eq!(pick(&[]), Pick::Grow);
        assert_eq!(pick(&[false]), Pick::Grow, "starts with two");
        assert_eq!(pick(&[false, false]), Pick::Reuse(0));
        assert_eq!(pick(&[true, false]), Pick::Reuse(1));
        assert_eq!(pick(&[true, true]), Pick::Grow);
        assert_eq!(pick(&[true, true, true]), Pick::Grow);
        assert_eq!(pick(&[true, true, false, true]), Pick::Reuse(2));
        assert_eq!(pick(&[true; RING_MAX]), Pick::Wait);
        // A buffer is held while a picture's hold keeps a second reference.
        let buffer = Arc::new(());
        let hold: Box<dyn Send + Sync> = Box::new(Arc::clone(&buffer));
        assert_eq!(Arc::strong_count(&buffer), 2);
        drop(hold);
        assert_eq!(Arc::strong_count(&buffer), 1);
    }

    #[test]
    fn stale_areas_add_up_per_buffer() {
        assert_eq!(union(None, (1, 2, 3, 4)), (1, 2, 3, 4));
        assert_eq!(union(Some((0, 0, 10, 10)), (5, 5, 10, 2)), (0, 0, 15, 10));
        assert_eq!(union(Some((10, 10, 1, 1)), (0, 0, 2, 2)), (0, 0, 11, 11));
    }
}
