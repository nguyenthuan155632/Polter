//! A stand-in libgbm written in C here and built with the system C compiler, for tests of the
//! DMA-BUF route: buffers are memfds of the size a linear buffer would have, the driver's
//! modifiers are configurable, and live devices and buffers are counted so tests catch leaks.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::gbm::GbmDevice;
use super::gpu::Library;
use super::vaapi_fake::build_fake;

const FAKE_GBM_C: &str = r#"
#define _GNU_SOURCE
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <unistd.h>
#include <sys/mman.h>
#include <pthread.h>

#define MOD_INVALID 0x00ffffffffffffffull
#define MOD_LINEAR 0ull
#define USE_LINEAR (1u << 4)

struct gbm_device { int fd; int alive; };
struct gbm_bo { struct gbm_device *dev; uint32_t w, h, format, stride; uint64_t modifier; int fd; };

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int live_devices, live_bos;
/* Modifiers the "driver" can allocate, best first; the first is used when it may choose. */
static uint64_t mods[16] = {MOD_LINEAR}; static int nmods = 1;
static int fail_device;
static char logbuf[1 << 16]; static size_t loglen;

static void note(const char *what) {
  loglen += snprintf(logbuf + loglen, sizeof logbuf - loglen, "%s\n", what);
}

void fake_gbm_reset(const char *spec) {
  pthread_mutex_lock(&lock);
  nmods = 0; fail_device = 0; loglen = 0; logbuf[0] = 0;
  /* spec: "mods=0x100000000000002,0;fail_device=1" */
  char buf[512]; snprintf(buf, sizeof buf, "%s", spec ? spec : "");
  for (char *save = NULL, *tok = strtok_r(buf, ";", &save); tok; tok = strtok_r(NULL, ";", &save)) {
    char *eq = strchr(tok, '='); if (!eq) continue; *eq = 0; const char *v = eq + 1;
    if (!strcmp(tok, "mods")) {
      while (*v && nmods < 16) { mods[nmods++] = strtoull(v, (char **)&v, 0); if (*v == ',') v++; else break; }
    } else if (!strcmp(tok, "fail_device")) fail_device = atoi(v);
  }
  if (nmods == 0) { mods[0] = MOD_LINEAR; nmods = 1; }
  pthread_mutex_unlock(&lock);
}
int fake_gbm_live(void) { return live_devices + live_bos; }
const char *fake_gbm_log(void) { return logbuf; }

struct gbm_device *gbm_create_device(int fd) {
  pthread_mutex_lock(&lock);
  struct gbm_device *d = NULL;
  if (fd >= 0 && !fail_device) { d = calloc(1, sizeof *d); d->fd = fd; d->alive = 1; live_devices++; note("create_device"); }
  pthread_mutex_unlock(&lock);
  return d;
}
void gbm_device_destroy(struct gbm_device *d) {
  pthread_mutex_lock(&lock);
  if (d && d->alive) { d->alive = 0; live_devices--; note("device_destroy"); free(d); }
  pthread_mutex_unlock(&lock);
}
static struct gbm_bo *make(struct gbm_device *d, uint32_t w, uint32_t h, uint32_t format, uint64_t modifier) {
  if (!d || !d->alive || !w || !h) return NULL;
  struct gbm_bo *b = calloc(1, sizeof *b);
  b->dev = d; b->w = w; b->h = h; b->format = format; b->modifier = modifier;
  b->stride = (w * 4 + 255) & ~255u;
  b->fd = memfd_create("fake-gbm-bo", MFD_CLOEXEC);
  if (b->fd < 0 || ftruncate(b->fd, (off_t)b->stride * h) != 0) { if (b->fd >= 0) close(b->fd); free(b); return NULL; }
  live_bos++;
  char line[96]; snprintf(line, sizeof line, "bo %ux%u %08x mod %#llx", w, h, format, (unsigned long long)modifier); note(line);
  return b;
}
struct gbm_bo *gbm_bo_create(struct gbm_device *d, uint32_t w, uint32_t h, uint32_t format, uint32_t flags) {
  pthread_mutex_lock(&lock);
  uint64_t m = MOD_INVALID;
  if (flags & USE_LINEAR) {
    m = MOD_LINEAR; int ok = 0; for (int i = 0; i < nmods; i++) ok |= mods[i] == MOD_LINEAR;
    if (!ok) { pthread_mutex_unlock(&lock); return NULL; }
  }
  struct gbm_bo *b = make(d, w, h, format, m);
  pthread_mutex_unlock(&lock);
  return b;
}
struct gbm_bo *gbm_bo_create_with_modifiers(struct gbm_device *d, uint32_t w, uint32_t h, uint32_t format, const uint64_t *list, unsigned n) {
  pthread_mutex_lock(&lock);
  struct gbm_bo *b = NULL;
  for (int i = 0; i < nmods && !b; i++)
    for (unsigned k = 0; k < n; k++) if (list[k] == mods[i]) { b = make(d, w, h, format, mods[i]); break; }
  pthread_mutex_unlock(&lock);
  return b;
}
void gbm_bo_destroy(struct gbm_bo *b) {
  pthread_mutex_lock(&lock);
  if (b) { close(b->fd); live_bos--; note("bo_destroy"); free(b); }
  pthread_mutex_unlock(&lock);
}
int gbm_bo_get_plane_count(struct gbm_bo *b) { (void)b; return 1; }
int gbm_bo_get_fd(struct gbm_bo *b) { return dup(b->fd); }
int gbm_bo_get_fd_for_plane(struct gbm_bo *b, int p) { return p == 0 ? dup(b->fd) : -1; }
uint32_t gbm_bo_get_stride(struct gbm_bo *b) { return b->stride; }
uint32_t gbm_bo_get_stride_for_plane(struct gbm_bo *b, int p) { return p == 0 ? b->stride : 0; }
uint32_t gbm_bo_get_offset(struct gbm_bo *b, int p) { (void)b; (void)p; return 0; }
uint64_t gbm_bo_get_modifier(struct gbm_bo *b) { return b->modifier; }
"#;

/// Calls into the stand-in's control functions; one test at a time holds it.
pub(crate) struct FakeGbm {
    lib: Library,
    path: PathBuf,
    node: PathBuf,
}

type FnSpec = unsafe extern "C" fn(*const std::ffi::c_char);
type FnCount = unsafe extern "C" fn() -> std::ffi::c_int;
type FnText = unsafe extern "C" fn() -> *const std::ffi::c_char;

impl FakeGbm {
    /// The stand-in, reset to a driver that allocates linear buffers only.
    pub(crate) fn get() -> (MutexGuard<'static, ()>, FakeGbm) {
        static SERIAL: Mutex<()> = Mutex::new(());
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let path = PATH
            .get_or_init(|| build_fake("gbm-fake", FAKE_GBM_C, &[]))
            .clone();
        let lib = Library::open(path.to_str().unwrap()).unwrap();
        let node = path.parent().unwrap().join("gbm-node");
        std::fs::write(&node, b"").unwrap();
        let fake = FakeGbm { lib, path, node };
        fake.reset("");
        (guard, fake)
    }

    /// Resets the stand-in: `mods=<m1>,<m2>` are the modifiers the driver allocates (best
    /// first; linear only by default), `fail_device=1` makes `gbm_create_device` fail.
    pub(crate) fn reset(&self, spec: &str) {
        let spec = std::ffi::CString::new(spec).unwrap();
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_gbm_reset").unwrap()(spec.as_ptr()) }
    }

    /// Live devices and buffers.
    pub(crate) fn live(&self) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnCount>("fake_gbm_live").unwrap()() }
    }

    /// One line per device and buffer made or destroyed.
    pub(crate) fn log(&self) -> String {
        // SAFETY: the stand-in returns a static NUL-terminated buffer.
        unsafe {
            let f = self.lib.function::<FnText>("fake_gbm_log").unwrap();
            std::ffi::CStr::from_ptr(f()).to_string_lossy().into_owned()
        }
    }

    /// Path of the stand-in library, for `GbmDevice::open_with`.
    pub(crate) fn library(&self) -> &str {
        self.path.to_str().unwrap()
    }

    /// A file the stand-in takes as a render node.
    pub(crate) fn node(&self) -> &std::path::Path {
        &self.node
    }

    /// A device of the stand-in.
    pub(crate) fn device(&self) -> Arc<GbmDevice> {
        GbmDevice::open_with(self.library(), self.node()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::super::dmabuf::{DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888};
    use super::*;

    const Y_TILED: u64 = 0x0100_0000_0000_0002;

    #[test]
    fn allocation_follows_the_driver_modifiers_and_frees_everything() {
        let (_guard, fake) = FakeGbm::get();
        fake.reset(&format!("mods={Y_TILED:#x},0"));
        let dev = fake.device();
        let tiled = dev
            .allocate(
                64,
                32,
                DRM_FORMAT_XRGB8888,
                &[DRM_FORMAT_MOD_LINEAR, Y_TILED],
            )
            .unwrap();
        assert_eq!(tiled.modifier, Y_TILED, "the driver's best one");
        let linear = dev
            .allocate(64, 32, DRM_FORMAT_XRGB8888, &[DRM_FORMAT_MOD_LINEAR])
            .unwrap();
        assert_eq!(linear.modifier, DRM_FORMAT_MOD_LINEAR);
        assert_eq!(linear.layout, [(0, 256)]);
        let planes = linear.export().unwrap();
        assert_eq!((planes[0].offset, planes[0].pitch), (0, 256));
        assert!(dev
            .allocate(64, 32, DRM_FORMAT_XRGB8888, &[0x0100_0000_0000_0009])
            .is_err());
        assert_eq!(fake.live(), 3);
        drop((tiled, linear, planes, dev));
        assert_eq!(fake.live(), 0, "{}", fake.log());
        fake.reset("fail_device=1");
        assert!(GbmDevice::open_with(fake.library(), fake.node()).is_err());
    }
}
