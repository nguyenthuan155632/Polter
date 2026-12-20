//! Pictures in GPU memory (DMA-BUF) handed from capture to a hardware encoder without a copy
//! through the CPU, as macOS hands IOSurfaces to VideoToolbox.
//!
//! A capture backend asks for DMA-BUF buffers only when [`import_caps`] names a device whose
//! encoder can import them (today: a VA-API display with a video processor), and only in the
//! layouts (DRM format and modifier) that device was seen to import. Every picture carries the
//! [`Route`] of its stream: when the encoder of a session cannot take a picture (another backend
//! took the session, the buffer is on another GPU, the import failed), it refuses the route and
//! the backend goes back to shared memory for the rest of the stream. A layout that failed to
//! import is not offered again in this process; a failure that is not about the layout stops
//! DMA-BUF capture for the process. `POLTER_CAPTURE_DMABUF=0` turns the route off.

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Builds a DRM fourcc code.
const fn fourcc(code: &[u8; 4]) -> u32 {
    (code[0] as u32) | (code[1] as u32) << 8 | (code[2] as u32) << 16 | (code[3] as u32) << 24
}

/// 32-bit pixels B, G, R, X in memory (the encoders' own order).
pub(crate) const DRM_FORMAT_XRGB8888: u32 = fourcc(b"XR24");
/// As [`DRM_FORMAT_XRGB8888`] with alpha.
pub(crate) const DRM_FORMAT_ARGB8888: u32 = fourcc(b"AR24");
/// 32-bit pixels R, G, B, X in memory.
pub(crate) const DRM_FORMAT_XBGR8888: u32 = fourcc(b"XB24");
/// As [`DRM_FORMAT_XBGR8888`] with alpha.
pub(crate) const DRM_FORMAT_ABGR8888: u32 = fourcc(b"AB24");

/// Rows one after another, no tiling.
pub(crate) const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// No explicit modifier: the layout is whatever the driver chose (implicit modifier).
pub(crate) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Whether a DRM format is one of the 32-bit RGB formats the route carries, and its byte
/// order: `Some(false)` for B, G, R, X, `Some(true)` for R, G, B, X.
pub(crate) fn rgb_swapped(fourcc: u32) -> Option<bool> {
    match fourcc {
        DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => Some(false),
        DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => Some(true),
        _ => None,
    }
}

/// The DRM format with the same memory layout as a `wl_shm` format code (`wl_shm` uses the
/// DRM codes except for its first two formats).
pub(crate) fn drm_format_of_wl_shm(format: u32) -> u32 {
    match format {
        0 => DRM_FORMAT_ARGB8888,
        1 => DRM_FORMAT_XRGB8888,
        other => other,
    }
}

/// Whether the DMA-BUF route may be used at all: `POLTER_CAPTURE_DMABUF=0` forces shared
/// memory everywhere.
pub(crate) fn wanted() -> bool {
    std::env::var("POLTER_CAPTURE_DMABUF").map_or(true, |v| v.trim() != "0")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One plane of a DMA-BUF picture.
#[derive(Debug)]
pub(crate) struct Plane {
    /// The buffer; a descriptor of its own (the frame closes it).
    pub fd: OwnedFd,
    /// Where the plane starts in the buffer, in bytes.
    pub offset: u32,
    /// Bytes from one row to the next.
    pub pitch: u32,
}

/// A picture in a DMA-BUF: its layout, the device it was made on and the stream's route.
/// While it lives, the producer does not write into the buffer (`hold` returns it on drop).
pub(crate) struct DmaBufFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// DRM format; one of the 32-bit RGB formats (see [`rgb_swapped`]).
    pub fourcc: u32,
    /// DRM format modifier ([`DRM_FORMAT_MOD_INVALID`] when the producer gave none).
    pub modifier: u64,
    /// The planes (one for the RGB formats, a second one for some compressed layouts).
    pub planes: Vec<Plane>,
    /// Device number of the GPU the buffer belongs to, when the producer said; any node of
    /// that GPU (see [`same_gpu`]).
    pub device: Option<u64>,
    /// The stream's route back to its capture backend.
    pub route: Arc<Route>,
    /// Kept until the frame is dropped: the producer's buffer, given back on drop.
    pub hold: Option<Box<dyn Send + Sync>>,
}

impl std::fmt::Debug for DmaBufFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DmaBufFrame({}x{} {:08x} mod {:#x}, {} plane(s))",
            self.width,
            self.height,
            self.fourcc,
            self.modifier,
            self.planes.len()
        )
    }
}

impl DmaBufFrame {
    /// The picture's bytes copied into memory as B, G, R, X rows (`width * 4` bytes each).
    /// Only a linear single-plane buffer can be read this way; `None` for every other layout
    /// (tiled and compressed buffers need the GPU to read them).
    pub(crate) fn read_linear(&self) -> Option<Vec<u8>> {
        let swapped = rgb_swapped(self.fourcc)?;
        if self.modifier != DRM_FORMAT_MOD_LINEAR || self.planes.len() != 1 {
            return None;
        }
        let plane = &self.planes[0];
        let (w, h) = (self.width as usize, self.height as usize);
        let pitch = plane.pitch as usize;
        if w == 0 || h == 0 || pitch < w * 4 {
            return None;
        }
        let len = plane.offset as usize + pitch * (h - 1) + w * 4;
        let fd = plane.fd.as_raw_fd();
        // SAFETY: maps `len` bytes of the buffer read-only; the result is checked.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        sync(fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
        // SAFETY: the mapping is `len` bytes long until the munmap below.
        let src = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
        let mut out = vec![0u8; w * h * 4];
        for (y, dst) in out.chunks_exact_mut(w * 4).enumerate() {
            let at = plane.offset as usize + y * pitch;
            let row = &src[at..at + w * 4];
            if swapped {
                for (d, s) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0)
                {
                    *d = [s[2], s[1], s[0], 255];
                }
            } else {
                dst.copy_from_slice(row);
            }
        }
        sync(fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
        // SAFETY: unmaps exactly the mapping made above.
        unsafe { libc::munmap(ptr, len) };
        Some(out)
    }
}

const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 1 << 2;
/// `_IOW('b', 0, struct dma_buf_sync)`.
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;

/// Brackets CPU access to a DMA-BUF so the caches are coherent; a descriptor that is not a
/// DMA-BUF (a test's memfd) ignores it.
fn sync(fd: i32, flags: u64) {
    let arg = flags;
    // SAFETY: the ioctl reads one u64 from a live local; a wrong descriptor type only fails.
    let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &arg) };
}

/// The way back from the encoder to the capture backend of one stream.
#[derive(Default)]
pub(crate) struct Route {
    refused: AtomicBool,
    why: Mutex<Option<String>>,
}

impl Route {
    /// A new route of a stream that may send DMA-BUF pictures.
    pub(crate) fn new() -> Arc<Route> {
        Arc::new(Route::default())
    }

    /// The encoder cannot take this stream's DMA-BUF pictures: the backend goes back to shared
    /// memory. Said once in the log.
    pub(crate) fn refuse(&self, why: &str) {
        if !self.refused.swap(true, Ordering::SeqCst) {
            eprintln!("Screen capture leaves GPU buffers for shared memory: {why}");
            *lock(&self.why) = Some(why.to_string());
        }
    }

    /// Whether the encoder refused DMA-BUF pictures of this stream.
    pub(crate) fn refused(&self) -> bool {
        self.refused.load(Ordering::SeqCst)
    }

    /// Why it was refused.
    pub(crate) fn reason(&self) -> Option<String> {
        lock(&self.why).clone()
    }
}

/// Layouts and devices that failed in this process.
#[derive(Default)]
struct Failures {
    /// `(fourcc, modifier)` an import of which failed.
    layouts: Vec<(u32, u64)>,
    /// Why DMA-BUF capture stopped for the process, when it did.
    all: Option<String>,
}

static FAILURES: Mutex<Failures> = Mutex::new(Failures {
    layouts: Vec::new(),
    all: None,
});

/// An import of this layout failed: it is not offered again.
pub(crate) fn forbid_layout(fourcc: u32, modifier: u64) {
    let mut f = lock(&FAILURES);
    if !f.layouts.contains(&(fourcc, modifier)) {
        f.layouts.push((fourcc, modifier));
    }
}

/// Something that does not depend on the layout failed: no more DMA-BUF capture in this
/// process.
pub(crate) fn forbid_all(why: &str) {
    let mut f = lock(&FAILURES);
    if f.all.is_none() {
        f.all = Some(why.to_string());
    }
}

/// Whether this layout may still be offered.
pub(crate) fn layout_allowed(fourcc: u32, modifier: u64) -> bool {
    let f = lock(&FAILURES);
    f.all.is_none() && !f.layouts.contains(&(fourcc, modifier))
}

/// What the encoder side imports: the GPU, and per DRM format the modifiers that imported
/// (best first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportCaps {
    /// Render node of the GPU.
    pub node: PathBuf,
    /// Its device number (`st_rdev`).
    pub device: u64,
    /// DRM format and the modifiers that import, best first.
    pub formats: Vec<(u32, Vec<u64>)>,
    /// Whether this is the only GPU render node: a producer that does not say which GPU its
    /// buffers come from (PipeWire) is trusted only then.
    pub only_gpu: bool,
}

impl ImportCaps {
    /// The modifiers of `fourcc` still allowed, best first.
    pub(crate) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        self.formats
            .iter()
            .filter(|(f, _)| *f == fourcc)
            .flat_map(|(_, mods)| mods.iter().copied())
            .filter(|m| layout_allowed(fourcc, *m))
            .collect()
    }

    /// The DRM formats with at least one allowed modifier.
    pub(crate) fn fourccs(&self) -> Vec<u32> {
        self.formats
            .iter()
            .map(|(f, _)| *f)
            .filter(|f| !self.modifiers(*f).is_empty())
            .collect()
    }
}

/// What the encoder imports on this machine, found once (it opens the GPU); `None` when the
/// route is off, failed for the process, or nothing imports.
pub(crate) fn import_caps() -> Option<ImportCaps> {
    static CAPS: OnceLock<Option<ImportCaps>> = OnceLock::new();
    if !wanted() || lock(&FAILURES).all.is_some() {
        return None;
    }
    #[cfg(test)]
    if let Some(caps) = lock(&TEST_CAPS).clone() {
        return caps;
    }
    CAPS.get_or_init(|| {
        // NVENC takes the session first where it works, and it reads pictures from memory.
        if (super::nvenc::KIND.probe)().is_ok() {
            eprintln!("Screen capture uses shared memory: NVENC encodes from memory");
            return None;
        }
        import_caps_now()
    })
    .clone()
}

/// What [`import_caps`] answers in tests, when set (`Some(None)`: nothing imports).
#[cfg(test)]
static TEST_CAPS: Mutex<Option<Option<ImportCaps>>> = Mutex::new(None);

/// Makes [`import_caps`] answer `caps` (`None`: back to the machine's own answer), for tests
/// that run a capture against stand-in libraries. Tests that set it serialize themselves.
#[cfg(test)]
pub(crate) fn set_test_caps(caps: Option<Option<ImportCaps>>) {
    *lock(&TEST_CAPS) = caps;
}

/// Clears the layouts and the process-wide failure [`forbid_layout`] and [`forbid_all`]
/// recorded, for tests.
#[cfg(test)]
pub(crate) fn clear_failures() {
    *lock(&FAILURES) = Failures::default();
}

/// [`import_caps`] without the cache.
fn import_caps_now() -> Option<ImportCaps> {
    match super::vaapi::dmabuf_import_caps() {
        Ok(caps) => Some(caps),
        Err(why) => {
            eprintln!("Screen capture uses shared memory: {why}");
            None
        }
    }
}

/// Device number (`st_rdev`) of a device node.
pub(crate) fn device_of(node: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(node).ok()?;
    Some(meta.rdev())
}

/// The sysfs directory of the GPU a DRM device number belongs to.
fn gpu_dir(device: u64) -> Option<PathBuf> {
    let (major, minor) = (libc::major(device), libc::minor(device));
    std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()
}

/// Whether two DRM device numbers are nodes of the same GPU (a primary node `card0` and its
/// render node `renderD128` are).
pub(crate) fn same_gpu(a: u64, b: u64) -> bool {
    a == b || matches!((gpu_dir(a), gpu_dir(b)), (Some(x), Some(y)) if x == y)
}

/// Every `/dev/dri/renderD*` node, in number order.
pub(crate) fn render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev/dri")
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let n = name.strip_prefix("renderD")?.parse().ok()?;
                    Some((n, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn memfd(bytes: &[u8]) -> OwnedFd {
        // SAFETY: memfd_create with a valid name; checked below.
        let fd = unsafe { libc::memfd_create(c"dmabuf-test".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: a new descriptor owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: writes from a live slice into our memfd.
        let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(n as usize, bytes.len());
        fd
    }

    fn frame(fourcc: u32, modifier: u64, bytes: &[u8], offset: u32, pitch: u32) -> DmaBufFrame {
        DmaBufFrame {
            width: 2,
            height: 2,
            fourcc,
            modifier,
            planes: vec![Plane {
                fd: memfd(bytes),
                offset,
                pitch,
            }],
            device: None,
            route: Route::new(),
            hold: None,
        }
    }

    #[test]
    fn fourcc_codes_match_drm_fourcc_h() {
        assert_eq!(DRM_FORMAT_XRGB8888, 0x3432_5258);
        assert_eq!(DRM_FORMAT_ARGB8888, 0x3432_5241);
        assert_eq!(DRM_FORMAT_XBGR8888, 0x3432_4258);
        assert_eq!(DRM_FORMAT_ABGR8888, 0x3432_4241);
        assert_eq!(drm_format_of_wl_shm(1), DRM_FORMAT_XRGB8888);
        assert_eq!(
            drm_format_of_wl_shm(DRM_FORMAT_XBGR8888),
            DRM_FORMAT_XBGR8888
        );
    }

    #[test]
    fn linear_buffers_read_back_with_offset_pitch_and_order() {
        // Two rows of two pixels, 12-byte pitch, starting 4 bytes in.
        let mut bytes = vec![0xeeu8; 4 + 12 * 2];
        bytes[4..12].copy_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        bytes[16..24].copy_from_slice(&[7, 8, 9, 0, 10, 11, 12, 0]);
        let f = frame(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR, &bytes, 4, 12);
        assert_eq!(
            f.read_linear().unwrap(),
            [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0]
        );
        let f = frame(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR, &bytes, 4, 12);
        assert_eq!(
            &f.read_linear().unwrap()[..8],
            &[3, 2, 1, 255, 6, 5, 4, 255]
        );
        // Tiled or implicit layouts cannot be read by the CPU.
        let f = frame(DRM_FORMAT_XRGB8888, 0x0100_0000_0000_0001, &bytes, 4, 12);
        assert!(f.read_linear().is_none());
        let f = frame(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_INVALID, &bytes, 4, 12);
        assert!(f.read_linear().is_none());
    }

    #[test]
    fn a_route_is_refused_once() {
        let route = Route::new();
        assert!(!route.refused());
        route.refuse("first");
        route.refuse("second");
        assert!(route.refused());
        assert_eq!(route.reason().as_deref(), Some("first"));
    }

    #[test]
    fn failed_layouts_are_not_offered_again() {
        let caps = ImportCaps {
            node: "/dev/dri/renderD128".into(),
            device: 0xe280,
            formats: vec![
                (DRM_FORMAT_XRGB8888, vec![0x0100_0000_0000_0009, 0]),
                (DRM_FORMAT_ABGR8888, vec![0x0100_0000_0000_0077]),
            ],
            only_gpu: true,
        };
        assert_eq!(caps.fourccs(), [DRM_FORMAT_XRGB8888, DRM_FORMAT_ABGR8888]);
        forbid_layout(DRM_FORMAT_ABGR8888, 0x0100_0000_0000_0077);
        forbid_layout(DRM_FORMAT_XRGB8888, 0x0100_0000_0000_0009);
        assert_eq!(caps.modifiers(DRM_FORMAT_XRGB8888), [0]);
        assert_eq!(caps.fourccs(), [DRM_FORMAT_XRGB8888]);
    }

    #[test]
    fn same_device_numbers_are_the_same_gpu() {
        assert!(same_gpu(0xe280, 0xe280));
        // Unknown numbers (no sysfs entry) are only equal to themselves.
        assert!(!same_gpu(0xfff0_0001, 0xfff0_0002));
    }
}
