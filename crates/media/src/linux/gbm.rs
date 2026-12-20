//! Buffer allocation on a GPU through libgbm (Mesa's generic buffer manager), loaded at run
//! time like the other GPU libraries: the capture allocates the DMA-BUF buffers a compositor
//! copies the screen into, and the VA-API probe allocates the test buffers it imports.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;

use super::dmabuf::{Plane, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use super::gpu::Library;

type Dev = *mut c_void;
type Bo = *mut c_void;

/// `GBM_BO_USE_RENDERING`: the GPU renders into the buffer.
const USE_RENDERING: u32 = 1 << 2;
/// `GBM_BO_USE_LINEAR`: rows one after another.
const USE_LINEAR: u32 = 1 << 4;

/// libgbm entry points; the library is the last field so it closes after them.
struct GbmLibs {
    create_device: unsafe extern "C" fn(i32) -> Dev,
    device_destroy: unsafe extern "C" fn(Dev),
    bo_create: unsafe extern "C" fn(Dev, u32, u32, u32, u32) -> Bo,
    bo_create_with_modifiers:
        Option<unsafe extern "C" fn(Dev, u32, u32, u32, *const u64, u32) -> Bo>,
    bo_destroy: unsafe extern "C" fn(Bo),
    bo_get_plane_count: Option<unsafe extern "C" fn(Bo) -> i32>,
    bo_get_fd: unsafe extern "C" fn(Bo) -> i32,
    bo_get_fd_for_plane: Option<unsafe extern "C" fn(Bo, i32) -> i32>,
    bo_get_stride: unsafe extern "C" fn(Bo) -> u32,
    bo_get_stride_for_plane: Option<unsafe extern "C" fn(Bo, i32) -> u32>,
    bo_get_offset: Option<unsafe extern "C" fn(Bo, i32) -> u32>,
    bo_get_modifier: Option<unsafe extern "C" fn(Bo) -> u64>,
    _lib: Library,
}

impl GbmLibs {
    fn load(name: &str) -> Result<GbmLibs, String> {
        let lib = Library::open(name).map_err(|e| format!("{e} (install libgbm1)"))?;
        // SAFETY: each type below is the C prototype of the named gbm.h function.
        unsafe {
            Ok(GbmLibs {
                create_device: lib.function("gbm_create_device")?,
                device_destroy: lib.function("gbm_device_destroy")?,
                bo_create: lib.function("gbm_bo_create")?,
                bo_create_with_modifiers: lib.function("gbm_bo_create_with_modifiers").ok(),
                bo_destroy: lib.function("gbm_bo_destroy")?,
                bo_get_plane_count: lib.function("gbm_bo_get_plane_count").ok(),
                bo_get_fd: lib.function("gbm_bo_get_fd")?,
                bo_get_fd_for_plane: lib.function("gbm_bo_get_fd_for_plane").ok(),
                bo_get_stride: lib.function("gbm_bo_get_stride")?,
                bo_get_stride_for_plane: lib.function("gbm_bo_get_stride_for_plane").ok(),
                bo_get_offset: lib.function("gbm_bo_get_offset").ok(),
                bo_get_modifier: lib.function("gbm_bo_get_modifier").ok(),
                _lib: lib,
            })
        }
    }
}

/// A GBM device on one render node. Buffers keep it open.
pub(crate) struct GbmDevice {
    dev: Dev,
    libs: GbmLibs,
    // Closed after the device is destroyed (in Drop).
    _fd: OwnedFd,
}

// SAFETY: a gbm device may be used from any thread as long as calls do not overlap, which the
// owners guarantee (one capture thread); buffers only touch their own bo.
unsafe impl Send for GbmDevice {}
// SAFETY: as above; nothing in this type is changed after creation.
unsafe impl Sync for GbmDevice {}

impl GbmDevice {
    /// Opens GBM on render node `node` with the system libgbm.
    pub(crate) fn open(node: &Path) -> Result<Arc<GbmDevice>, String> {
        Self::open_with("libgbm.so.1", node)
    }

    /// Opens GBM on `node` with the library `library` (a soname or a path; tests use a
    /// stand-in).
    pub(crate) fn open_with(library: &str, node: &Path) -> Result<Arc<GbmDevice>, String> {
        let libs = GbmLibs::load(library)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .map_err(|e| format!("{}: {e}", node.display()))?;
        let fd = OwnedFd::from(file);
        // SAFETY: the descriptor stays open for the life of the device.
        let dev = unsafe { (libs.create_device)(fd.as_raw_fd()) };
        if dev.is_null() {
            return Err(format!("{}: gbm_create_device failed", node.display()));
        }
        Ok(Arc::new(GbmDevice { dev, libs, _fd: fd }))
    }

    /// A `width` x `height` buffer of DRM format `fourcc` the GPU can render into, in one of
    /// `modifiers` (the driver picks; [`DRM_FORMAT_MOD_INVALID`] alone or an empty list lets
    /// it choose freely, [`DRM_FORMAT_MOD_LINEAR`] alone asks for a linear buffer).
    pub(crate) fn allocate(
        self: &Arc<Self>,
        width: u32,
        height: u32,
        fourcc: u32,
        modifiers: &[u64],
    ) -> Result<GbmBuffer, String> {
        let l = &self.libs;
        let explicit: Vec<u64> = modifiers
            .iter()
            .copied()
            .filter(|m| *m != DRM_FORMAT_MOD_INVALID)
            .collect();
        // SAFETY: the device is live; the modifier list is a live array of its length.
        let bo = unsafe {
            if explicit == [DRM_FORMAT_MOD_LINEAR] {
                (l.bo_create)(self.dev, width, height, fourcc, USE_RENDERING | USE_LINEAR)
            } else if explicit.is_empty() {
                (l.bo_create)(self.dev, width, height, fourcc, USE_RENDERING)
            } else if let Some(create) = l.bo_create_with_modifiers {
                create(
                    self.dev,
                    width,
                    height,
                    fourcc,
                    explicit.as_ptr(),
                    explicit.len() as u32,
                )
            } else {
                std::ptr::null_mut()
            }
        };
        if bo.is_null() {
            return Err(format!(
                "gbm cannot allocate {width}x{height} {fourcc:08x} with modifiers {modifiers:x?}"
            ));
        }
        let mut buffer = GbmBuffer {
            bo,
            device: Arc::clone(self),
            width,
            height,
            fourcc,
            modifier: DRM_FORMAT_MOD_INVALID,
            layout: Vec::new(),
        };
        buffer.read_layout(!explicit.is_empty())?;
        Ok(buffer)
    }
}

impl Drop for GbmDevice {
    fn drop(&mut self) {
        // SAFETY: every buffer holds the device, so none is left; destroyed once.
        unsafe { (self.libs.device_destroy)(self.dev) };
    }
}

/// A GBM buffer: its layout, and descriptors of its planes on demand.
pub(crate) struct GbmBuffer {
    bo: Bo,
    device: Arc<GbmDevice>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// DRM format.
    pub fourcc: u32,
    /// Modifier the driver chose ([`DRM_FORMAT_MOD_INVALID`] when it gave none).
    pub modifier: u64,
    /// Offset and pitch of each plane.
    pub layout: Vec<(u32, u32)>,
}

// SAFETY: a bo is only used by its owner's thread at a time; see `GbmDevice`.
unsafe impl Send for GbmBuffer {}
// SAFETY: nothing is changed after creation; exporting only reads.
unsafe impl Sync for GbmBuffer {}

impl GbmBuffer {
    fn read_layout(&mut self, explicit: bool) -> Result<(), String> {
        let l = &self.device.libs;
        // SAFETY: the bo is live for all calls below.
        unsafe {
            let planes = match l.bo_get_plane_count {
                Some(f) => f(self.bo).clamp(1, 4),
                None => 1,
            };
            for p in 0..planes {
                let pitch = match l.bo_get_stride_for_plane {
                    Some(f) => f(self.bo, p),
                    None => (l.bo_get_stride)(self.bo),
                };
                let offset = match l.bo_get_offset {
                    Some(f) => f(self.bo, p),
                    None => 0,
                };
                self.layout.push((offset, pitch));
            }
            self.modifier = match l.bo_get_modifier {
                Some(f) => f(self.bo),
                None if explicit => return Err("gbm cannot tell the buffer's modifier".into()),
                None => DRM_FORMAT_MOD_INVALID,
            };
        }
        Ok(())
    }

    /// New descriptors of the planes, with their offsets and pitches.
    pub(crate) fn export(&self) -> Result<Vec<Plane>, String> {
        let l = &self.device.libs;
        let mut planes = Vec::with_capacity(self.layout.len());
        for (i, &(offset, pitch)) in self.layout.iter().enumerate() {
            // SAFETY: the bo is live; each call returns a new descriptor or -1.
            let fd = unsafe {
                match l.bo_get_fd_for_plane {
                    Some(f) => f(self.bo, i as i32),
                    None if i == 0 => (l.bo_get_fd)(self.bo),
                    None => -1,
                }
            };
            if fd < 0 {
                return Err(format!("gbm cannot export plane {i}"));
            }
            planes.push(Plane {
                // SAFETY: a new descriptor owned by nothing else.
                fd: unsafe { OwnedFd::from_raw_fd(fd) },
                offset,
                pitch,
            });
        }
        Ok(planes)
    }
}

impl Drop for GbmBuffer {
    fn drop(&mut self) {
        // SAFETY: destroyed once; the device outlives it (held by `device`).
        unsafe { (self.device.libs.bo_destroy)(self.bo) };
    }
}
