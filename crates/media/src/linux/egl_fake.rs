//! A stand-in for libEGL and libGLESv2 written in C here, for tests of NVENC's DMA-BUF route
//! (see `nvenc_dmabuf_fake.rs`): EGL devices with and without a CUDA device, displays, contexts
//! that must be current on the calling thread for every GL call, DMA-BUF images whose
//! attributes are checked against the buffer, textures, shaders, programs and framebuffers. It
//! counts live objects and imported descriptors, can fail any call (a GL call that "fails" sets
//! the error `glGetError` returns), and keeps what the draws were given so tests can read it
//! back. A draw fills the output texture with a pattern the tests can recognise in the
//! encoder's input. Shaders are not run here: the real shader runs on Mesa in `egl.rs`.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::egl::EglLibNames;
use super::gpu::Library;
use super::vaapi_fake::build_fake;

const FAKE_EGL_C: &str = r##"
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <pthread.h>
#include <unistd.h>
#include <sys/stat.h>

#define EGL_SUCCESS 0x3000
#define EGL_BAD_ALLOC 0x3003
#define EGL_BAD_ATTRIBUTE 0x3004
#define EGL_BAD_MATCH 0x3009
#define EGL_BAD_PARAMETER 0x300C
#define EGL_NONE 0x3038
#define GL_INVALID_OPERATION 0x0502

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static char logbuf[1 << 20]; static size_t loglen;
static char errbuf[1 << 16]; static size_t errlen;
static char fail_fn[64]; static int fail_nth;
static int calls_seen[128]; static char call_names[128][48]; static int ncall_names;
static int live, import_fds, imports, draws;
static int stat_src_w, stat_src_h, stat_dst_w, stat_dst_h, stat_full, stat_vp_w, stat_vp_h, stat_out_w, stat_out_h, stat_last_fourcc;
static uint64_t stat_last_mod;

/* Configuration. */
static int cfg_devices, cfg_cuda[4], cfg_no_device_ext, cfg_no_dmabuf_ext, cfg_no_image_ext;
static uint32_t cfg_formats[8]; static int cfg_nformats;
static uint64_t cfg_mods[16]; static int cfg_external[16]; static int cfg_nmods;
static uint64_t cfg_reject[16]; static int cfg_nreject;
static int cfg_draw_fails, cfg_max_tex;
static char node_path[512];

static __thread int egl_error = EGL_SUCCESS;
static __thread unsigned bound_api;
struct display { int inited; };
static struct display displays[4];
static int device_tags[4];
struct context { int alive; struct display *d; };
static struct context contexts[16];
static __thread struct context *cur;
struct image { int alive, fd; uint32_t w, h, fourcc; uint64_t mod; };
static struct image images[64];
struct texture { int alive; struct context *ctx; uint32_t w, h, fmt; struct image *img; uint8_t *data; };
static struct texture textures[128];
struct shader { int alive, type, compiled; struct context *ctx; };
static struct shader shaders[32];
struct program { int alive, linked, shaders; int src_unit, src_w, src_h, dst_w, dst_h, full, set; struct context *ctx; };
static struct program programs[16];
struct fbo { int alive; unsigned tex; struct context *ctx; };
static struct fbo fbos[16];
static __thread unsigned gl_error, bound_tex, bound_fbo, used_program, active_unit;
static __thread int vp_w, vp_h;

static void err(const char *f, ...) {
  va_list ap; va_start(ap, f);
  errlen += vsnprintf(errbuf + errlen, sizeof errbuf - errlen, f, ap);
  va_end(ap);
  if (errlen < sizeof errbuf - 2) { errbuf[errlen++] = '\n'; errbuf[errlen] = 0; }
}
static int counter(const char *fn) {
  for (int i = 0; i < ncall_names; i++) if (!strcmp(call_names[i], fn)) return ++calls_seen[i];
  if (ncall_names < 128) { strcpy(call_names[ncall_names], fn); calls_seen[ncall_names] = 1; ncall_names++; }
  return 1;
}
static int enter(const char *fn) {
  pthread_mutex_lock(&lock);
  int n = counter(fn);
  loglen += snprintf(logbuf + loglen, sizeof logbuf - loglen, "%s#%d\n", fn, n);
  return fail_fn[0] && !strcmp(fail_fn, fn) && n == fail_nth;
}
#define RET(v) do { __typeof__(v) r_ = (v); pthread_mutex_unlock(&lock); return r_; } while (0)
#define RETV do { pthread_mutex_unlock(&lock); return; } while (0)
/* GL calls need a current context; a failing one sets the error glGetError reports. */
static int gl_enter(const char *fn) {
  int f = enter(fn);
  if (!cur) err("%s without a current context", fn);
  if (f) gl_error = GL_INVALID_OPERATION;
  return f || !cur;
}

/* A GL state that follows from an earlier call that failed (its error still pending) is that
   call's consequence, as a driver would see it; otherwise it is a mistake of the caller. */
static void gl_bad(const char *f, ...) {
  if (!gl_error) {
    va_list ap; va_start(ap, f);
    errlen += vsnprintf(errbuf + errlen, sizeof errbuf - errlen, f, ap);
    va_end(ap);
    if (errlen < sizeof errbuf - 2) { errbuf[errlen++] = '\n'; errbuf[errlen] = 0; }
  }
  gl_error = GL_INVALID_OPERATION;
}

static void parse_list(const char *v, uint64_t *out, int *ext, int *n, int max) {
  *n = 0;
  while (*v && *n < max) {
    char *end; out[*n] = strtoull(v, &end, 0); v = end;
    if (ext) { ext[*n] = 0; if (*v == ':') { ext[*n] = (int)strtol(v + 1, &end, 0); v = end; } }
    (*n)++;
    if (*v == ',') v++; else break;
  }
}

void fake_egl_reset(const char *spec) {
  pthread_mutex_lock(&lock);
  for (int i = 0; i < 128; i++) free(textures[i].data);
  for (int i = 0; i < 64; i++) if (images[i].alive) close(images[i].fd);
  memset(displays, 0, sizeof displays); memset(contexts, 0, sizeof contexts); memset(images, 0, sizeof images);
  memset(textures, 0, sizeof textures); memset(shaders, 0, sizeof shaders); memset(programs, 0, sizeof programs);
  memset(fbos, 0, sizeof fbos);
  loglen = 0; logbuf[0] = 0; errlen = 0; errbuf[0] = 0; fail_fn[0] = 0; ncall_names = 0;
  live = 0; import_fds = 0; imports = 0; draws = 0;
  stat_src_w = stat_src_h = stat_dst_w = stat_dst_h = stat_full = stat_vp_w = stat_vp_h = stat_out_w = stat_out_h = 0;
  stat_last_fourcc = 0; stat_last_mod = 0;
  cfg_devices = 1; cfg_cuda[0] = 0; cfg_cuda[1] = 1; cfg_cuda[2] = 2; cfg_cuda[3] = 3;
  cfg_no_device_ext = 0; cfg_no_dmabuf_ext = 0; cfg_no_image_ext = 0; cfg_draw_fails = 0; cfg_max_tex = 16384;
  cfg_nformats = 2; cfg_formats[0] = 0x34325258; cfg_formats[1] = 0x34324258;
  cfg_nmods = 2; cfg_mods[0] = 0x0300000000606015ull; cfg_external[0] = 0; cfg_mods[1] = 0; cfg_external[1] = 0;
  cfg_nreject = 0;
  cur = NULL; gl_error = 0; bound_tex = bound_fbo = used_program = 0;
  char buf[512]; snprintf(buf, sizeof buf, "%s", spec ? spec : "");
  for (char *save = NULL, *tok = strtok_r(buf, ";", &save); tok; tok = strtok_r(NULL, ";", &save)) {
    char *eq = strchr(tok, '='); if (!eq) continue; *eq = 0; const char *k = tok, *v = eq + 1;
    uint64_t list[16]; int n;
    if (!strcmp(k, "devices")) cfg_devices = atoi(v);
    else if (!strcmp(k, "cuda")) { /* CUDA device of each EGL device, -1: not NVIDIA */
      for (int i = 0; i < 4 && *v; i++) { char *end; cfg_cuda[i] = (int)strtol(v, &end, 0); v = end; if (*v == ',') v++; else break; }
    }
    else if (!strcmp(k, "no_device_ext")) cfg_no_device_ext = atoi(v);
    else if (!strcmp(k, "no_dmabuf_ext")) cfg_no_dmabuf_ext = atoi(v);
    else if (!strcmp(k, "no_image_ext")) cfg_no_image_ext = atoi(v);
    else if (!strcmp(k, "draw_fails")) cfg_draw_fails = atoi(v);
    else if (!strcmp(k, "max_tex")) cfg_max_tex = atoi(v);
    else if (!strcmp(k, "formats")) { parse_list(v, list, NULL, &n, 8); cfg_nformats = n; for (int i = 0; i < n; i++) cfg_formats[i] = (uint32_t)list[i]; }
    else if (!strcmp(k, "mods")) parse_list(v, cfg_mods, cfg_external, &cfg_nmods, 16); /* "m:external,..." */
    else if (!strcmp(k, "reject")) parse_list(v, cfg_reject, NULL, &cfg_nreject, 16);
  }
  pthread_mutex_unlock(&lock);
}
/* Changes the driver mid-test, keeping every object. */
void fake_egl_config(const char *spec) {
  pthread_mutex_lock(&lock);
  char buf[256]; snprintf(buf, sizeof buf, "%s", spec);
  char *eq = strchr(buf, '=');
  if (eq) { *eq = 0; if (!strcmp(buf, "reject")) parse_list(eq + 1, cfg_reject, NULL, &cfg_nreject, 16); else if (!strcmp(buf, "draw_fails")) cfg_draw_fails = atoi(eq + 1); }
  pthread_mutex_unlock(&lock);
}
void fake_egl_set_node(const char *path) { pthread_mutex_lock(&lock); snprintf(node_path, sizeof node_path, "%s", path); pthread_mutex_unlock(&lock); }
void fake_egl_fail(const char *fn, int nth) { pthread_mutex_lock(&lock); snprintf(fail_fn, sizeof fail_fn, "%s", fn); fail_nth = nth; pthread_mutex_unlock(&lock); }
const char *fake_egl_log(void) { return logbuf; }
const char *fake_egl_errors(void) { return errbuf; }
int fake_egl_live(void) { return live; }
int fake_egl_stat(const char *name) {
  if (!strcmp(name, "import_fds")) return import_fds;
  if (!strcmp(name, "imports")) return imports;
  if (!strcmp(name, "draws")) return draws;
  if (!strcmp(name, "textures")) { int n = 0; for (int i = 0; i < 128; i++) n += textures[i].alive; return n; }
  if (!strcmp(name, "src_w")) return stat_src_w;
  if (!strcmp(name, "src_h")) return stat_src_h;
  if (!strcmp(name, "dst_w")) return stat_dst_w;
  if (!strcmp(name, "dst_h")) return stat_dst_h;
  if (!strcmp(name, "full")) return stat_full;
  if (!strcmp(name, "vp_w")) return stat_vp_w;
  if (!strcmp(name, "vp_h")) return stat_vp_h;
  if (!strcmp(name, "out_w")) return stat_out_w;
  if (!strcmp(name, "out_h")) return stat_out_h;
  if (!strcmp(name, "fourcc")) return stat_last_fourcc;
  if (!strcmp(name, "mod_lo")) return (int)(uint32_t)stat_last_mod;
  if (!strcmp(name, "mod_hi")) return (int)(stat_last_mod >> 32);
  return -1;
}
/* For the CUDA stand-in: whether a GL context is current on this thread, and a texture's bytes. */
int fake_egl_current(void) { return cur != NULL; }
const uint8_t *fake_egl_texture(unsigned name, int *w, int *h) {
  if (name == 0 || name > 128 || !textures[name - 1].alive || !textures[name - 1].data) return NULL;
  struct texture *t = &textures[name - 1];
  if (cur && t->ctx != cur) err("CUDA reads texture %u from another context", name);
  *w = (int)t->w; *h = (int)t->h; return t->data;
}

/* ---- EGL ---- */
static int has_live_objects(struct display *d) {
  for (int i = 0; i < 16; i++) if (contexts[i].alive && contexts[i].d == d) return 1;
  for (int i = 0; i < 64; i++) if (images[i].alive) return 1;
  return 0;
}
static struct display *as_display(void *p, const char *what) {
  struct display *d = p;
  if (d < displays || d >= displays + 4 || !d->inited) { err("%s: bad or uninitialized display %p", what, p); return NULL; }
  return d;
}
const char *eglQueryString(void *dpy, int name) {
  if (enter("eglQueryString")) RET((const char *)NULL);
  if (name != 0x3055) RET((const char *)NULL);
  if (!dpy) RET(cfg_no_device_ext ? "EGL_EXT_client_extensions" : "EGL_EXT_client_extensions EGL_EXT_device_base EGL_EXT_device_enumeration EGL_EXT_device_query EGL_EXT_platform_base EGL_EXT_platform_device");
  if (!as_display(dpy, "eglQueryString")) RET((const char *)NULL);
  RET(cfg_no_dmabuf_ext ? "EGL_KHR_surfaceless_context EGL_KHR_no_config_context"
      : "EGL_KHR_image_base EGL_EXT_image_dma_buf_import EGL_EXT_image_dma_buf_import_modifiers EGL_KHR_surfaceless_context EGL_KHR_no_config_context");
}
static int fakeQueryDevices(int max, void **devs, int *n) {
  int f = enter("eglQueryDevicesEXT"); if (f) { egl_error = EGL_BAD_ALLOC; RET(0); }
  int k = 0; for (int i = 0; i < cfg_devices && i < max && i < 4; i++) devs[k++] = &device_tags[i];
  *n = k; RET(1);
}
static int device_index(void *dev) { int *p = dev; return (p >= device_tags && p < device_tags + 4) ? (int)(p - device_tags) : -1; }
static const char *fakeQueryDeviceString(void *dev, int name) {
  int f = enter("eglQueryDeviceStringEXT"); int i = device_index(dev);
  if (f || i < 0 || i >= cfg_devices) { egl_error = EGL_BAD_PARAMETER; RET((const char *)NULL); }
  if (name == 0x3055) RET(cfg_cuda[i] >= 0 ? "EGL_EXT_device_drm EGL_EXT_device_drm_render_node EGL_NV_device_cuda" : "EGL_EXT_device_drm EGL_EXT_device_drm_render_node");
  if (name == 0x3377 || name == 0x3233) RET((const char *)node_path);
  egl_error = EGL_BAD_PARAMETER; RET((const char *)NULL);
}
static int fakeQueryDeviceAttrib(void *dev, int name, intptr_t *value) {
  int f = enter("eglQueryDeviceAttribEXT"); int i = device_index(dev);
  if (f || i < 0 || name != 0x323A || cfg_cuda[i] < 0) { egl_error = EGL_BAD_ATTRIBUTE; RET(0); }
  *value = cfg_cuda[i]; RET(1);
}
void *eglGetPlatformDisplay(unsigned platform, void *native, const intptr_t *attribs) {
  int f = enter("eglGetPlatformDisplay"); int i = device_index(native);
  if (platform != 0x313F) err("platform %x is not EGL_PLATFORM_DEVICE_EXT", platform);
  if (!attribs || attribs[0] != EGL_NONE) err("display attributes");
  if (f || i < 0) { egl_error = EGL_BAD_PARAMETER; RET((void *)NULL); }
  RET((void *)&displays[i]);
}
unsigned eglInitialize(void *dpy, int *major, int *minor) {
  int f = enter("eglInitialize"); struct display *d = dpy;
  if (d < displays || d >= displays + 4) { err("eglInitialize of a bad display"); RET(0u); }
  if (f) { egl_error = EGL_BAD_ALLOC; RET(0u); }
  if (!d->inited) { d->inited = 1; live++; }
  if (major) *major = 1;
  if (minor) *minor = 5;
  RET(1u);
}
unsigned eglTerminate(void *dpy) {
  enter("eglTerminate"); struct display *d = as_display(dpy, "eglTerminate");
  if (!d) RET(0u);
  if (has_live_objects(d)) err("eglTerminate with live contexts or images");
  d->inited = 0; live--; RET(1u);
}
unsigned eglBindAPI(unsigned api) {
  int f = enter("eglBindAPI"); if (api != 0x30A0) err("API %x is not OpenGL ES", api);
  if (f) { egl_error = EGL_BAD_PARAMETER; RET(0u); }
  bound_api = api; RET(1u);
}
void *eglCreateContext(void *dpy, void *config, void *share, const int *attribs) {
  int f = enter("eglCreateContext"); struct display *d = as_display(dpy, "eglCreateContext");
  if (config) err("a config (EGL_KHR_no_config_context needs none)");
  if (share) err("a shared context");
  if (bound_api != 0x30A0) err("eglCreateContext without OpenGL ES bound");
  int version = 0; for (const int *a = attribs; a && *a != EGL_NONE; a += 2) if (*a == 0x3098) version = a[1];
  if (version != 3) err("context version %d", version);
  if (f || !d) { egl_error = EGL_BAD_ALLOC; RET((void *)NULL); }
  for (int i = 0; i < 16; i++) if (!contexts[i].alive) { contexts[i].alive = 1; contexts[i].d = d; live++; RET((void *)&contexts[i]); }
  RET((void *)NULL);
}
static struct context *as_context(void *p, const char *what) {
  struct context *c = p;
  if (c < contexts || c >= contexts + 16 || !c->alive) { err("%s: bad context %p", what, p); return NULL; }
  return c;
}
unsigned eglDestroyContext(void *dpy, void *ctx) {
  enter("eglDestroyContext"); struct context *c = as_context(ctx, "eglDestroyContext");
  if (!as_display(dpy, "eglDestroyContext") || !c) RET(0u);
  if (cur == c) err("eglDestroyContext of the current context");
  /* As a driver does, the context's objects go with it (when it could not be made current to
     delete them); the tests count live textures separately to catch ones a session forgets. */
  for (int i = 0; i < 128; i++) if (textures[i].alive && textures[i].ctx == c) { free(textures[i].data); textures[i].data = NULL; textures[i].alive = 0; live--; }
  for (int i = 0; i < 16; i++) { if (programs[i].alive && programs[i].ctx == c) { programs[i].alive = 0; live--; } if (fbos[i].alive && fbos[i].ctx == c) { fbos[i].alive = 0; live--; } }
  for (int i = 0; i < 32; i++) if (shaders[i].alive && shaders[i].ctx == c) { shaders[i].alive = 0; live--; }
  c->alive = 0; live--; RET(1u);
}
unsigned eglMakeCurrent(void *dpy, void *draw, void *read, void *ctx) {
  int f = enter("eglMakeCurrent");
  if (!as_display(dpy, "eglMakeCurrent")) RET(0u);
  if (draw || read) err("eglMakeCurrent with a surface");
  if (!ctx) { cur = NULL; RET(1u); }
  struct context *c = as_context(ctx, "eglMakeCurrent");
  if (bound_api != 0x30A0) err("eglMakeCurrent without OpenGL ES bound");
  if (f || !c) { egl_error = EGL_BAD_MATCH; RET(0u); }
  cur = c; RET(1u);
}
int eglGetError(void) { int e = egl_error; egl_error = EGL_SUCCESS; return e; }
static int fakeQueryDmaBufFormats(void *dpy, int max, int *formats, int *n) {
  int f = enter("eglQueryDmaBufFormatsEXT");
  if (!as_display(dpy, "eglQueryDmaBufFormatsEXT") || f) { egl_error = EGL_BAD_PARAMETER; RET(0); }
  if (max == 0) { *n = cfg_nformats; RET(1); }
  int k = 0; for (; k < cfg_nformats && k < max; k++) formats[k] = (int)cfg_formats[k];
  *n = k; RET(1);
}
static int fakeQueryDmaBufModifiers(void *dpy, int format, int max, uint64_t *mods, unsigned *ext, int *n) {
  int f = enter("eglQueryDmaBufModifiersEXT");
  if (!as_display(dpy, "eglQueryDmaBufModifiersEXT") || f) { egl_error = EGL_BAD_PARAMETER; RET(0); }
  int known = 0; for (int i = 0; i < cfg_nformats; i++) known |= cfg_formats[i] == (uint32_t)format;
  if (!known) { egl_error = EGL_BAD_PARAMETER; RET(0); }
  if (max == 0) { *n = cfg_nmods; RET(1); }
  int k = 0; for (; k < cfg_nmods && k < max; k++) { mods[k] = cfg_mods[k]; if (ext) ext[k] = cfg_external[k]; }
  *n = k; RET(1);
}
void *eglCreateImage(void *dpy, void *ctx, unsigned target, void *buffer, const intptr_t *attribs) {
  int f = enter("eglCreateImage");
  if (!as_display(dpy, "eglCreateImage")) RET((void *)NULL);
  if (target != 0x3270 || ctx || buffer) err("eglCreateImage target %x context %p buffer %p", target, ctx, buffer);
  long w = -1, h = -1, fourcc = -1, fd = -1, offset = -1, pitch = -1, lo = -1, hi = -1;
  for (const intptr_t *a = attribs; a && *a != EGL_NONE; a += 2) {
    switch (*a) {
      case 0x3057: w = a[1]; break; case 0x3056: h = a[1]; break; case 0x3271: fourcc = a[1]; break;
      case 0x3272: fd = a[1]; break; case 0x3273: offset = a[1]; break; case 0x3274: pitch = a[1]; break;
      case 0x3443: lo = a[1]; break; case 0x3444: hi = a[1]; break;
      default: err("unexpected image attribute %lx", (long)*a);
    }
  }
  if (w <= 0 || h <= 0 || fourcc < 0 || fd < 0 || offset < 0 || pitch <= 0) { err("incomplete DMA-BUF attributes"); egl_error = EGL_BAD_PARAMETER; RET((void *)NULL); }
  if ((lo < 0) != (hi < 0)) err("half a modifier");
  struct stat st; if (fstat((int)fd, &st) != 0) { err("plane descriptor %ld is not open", fd); egl_error = EGL_BAD_PARAMETER; RET((void *)NULL); }
  if ((long)st.st_size < offset + pitch * h || pitch < w * 4) err("buffer of %ld bytes for %ldx%ld pitch %ld", (long)st.st_size, w, h, pitch);
  if (fourcc != 0x34325258 && fourcc != 0x34324258) err("fourcc %lx is not XR24 or XB24", fourcc);
  uint64_t mod = lo < 0 ? 0x00ffffffffffffffull : ((uint64_t)(uint32_t)hi << 32) | (uint32_t)lo;
  int listed = 0; for (int i = 0; i < cfg_nformats; i++) listed |= cfg_formats[i] == (uint32_t)fourcc;
  for (int i = 0; i < cfg_nreject; i++) if (cfg_reject[i] == mod) listed = 0;
  if (f || !listed) { egl_error = EGL_BAD_MATCH; RET((void *)NULL); }
  for (int i = 0; i < 64; i++) if (!images[i].alive) {
    images[i].alive = 1; images[i].fd = dup((int)fd); images[i].w = w; images[i].h = h; images[i].fourcc = fourcc; images[i].mod = mod;
    live++; import_fds++; imports++; stat_last_fourcc = (int)fourcc; stat_last_mod = mod;
    RET((void *)&images[i]);
  }
  RET((void *)NULL);
}
static struct image *as_image(void *p, const char *what) {
  struct image *im = p;
  if (im < images || im >= images + 64 || !im->alive) { err("%s: bad image %p", what, p); return NULL; }
  return im;
}
unsigned eglDestroyImage(void *dpy, void *img) {
  enter("eglDestroyImage"); struct image *im = as_image(img, "eglDestroyImage");
  if (!as_display(dpy, "eglDestroyImage") || !im) RET(0u);
  for (int i = 0; i < 128; i++) if (textures[i].alive && textures[i].img == im) textures[i].img = NULL; /* the texture keeps its storage */
  close(im->fd); im->alive = 0; live--; import_fds--; RET(1u);
}

void *eglGetProcAddress(const char *name);

/* ---- GL ---- */
unsigned glGetError(void) { int f = gl_enter("glGetError"); unsigned e = gl_error; gl_error = 0; if (f && cur) e = 0x0505; RET(e); }
const uint8_t *glGetString(unsigned name) {
  int f = gl_enter("glGetString"); if (f) RET((const uint8_t *)NULL);
  if (name == 0x1F03) RET((const uint8_t *)(cfg_no_image_ext ? "GL_EXT_texture_rg" : "GL_EXT_texture_rg GL_OES_EGL_image GL_OES_EGL_image_external"));
  RET((const uint8_t *)"OpenGL ES 3.2 fake");
}
void glGetIntegerv(unsigned name, int *v) { if (gl_enter("glGetIntegerv")) RETV; if (name == 0x0D33) *v = cfg_max_tex; else err("glGetIntegerv %x", name); RETV; }
static struct texture *as_texture(unsigned name, const char *what) {
  if (name == 0 || name > 128 || !textures[name - 1].alive) { err("%s: bad texture %u", what, name); return NULL; }
  if (textures[name - 1].ctx != cur) err("%s: texture %u of another context", what, name);
  return &textures[name - 1];
}
void glGenTextures(int n, unsigned *names) {
  if (gl_enter("glGenTextures")) RETV;
  for (int k = 0; k < n; k++) { names[k] = 0; for (int i = 0; i < 128; i++) if (!textures[i].alive) { memset(&textures[i], 0, sizeof textures[i]); textures[i].alive = 1; textures[i].ctx = cur; live++; names[k] = i + 1; break; } }
  RETV;
}
void glDeleteTextures(int n, const unsigned *names) {
  gl_enter("glDeleteTextures"); /* deletion always happens */
  for (int k = 0; k < n; k++) { struct texture *t = as_texture(names[k], "glDeleteTextures"); if (!t) continue; free(t->data); t->data = NULL; t->alive = 0; live--; if (bound_tex == names[k]) bound_tex = 0; }
  RETV;
}
void glBindTexture(unsigned target, unsigned name) {
  if (gl_enter("glBindTexture")) RETV;
  if (target != 0x0DE1) err("texture target %x", target);
  if (name && !as_texture(name, "glBindTexture")) RETV;
  bound_tex = name; RETV;
}
void glActiveTexture(unsigned unit) { if (gl_enter("glActiveTexture")) RETV; active_unit = unit - 0x84C0; RETV; }
void glTexParameteri(unsigned target, unsigned name, int value) {
  (void)target; (void)value;
  if (gl_enter("glTexParameteri")) RETV;
  if (!bound_tex) gl_bad("glTexParameteri %x with no texture bound", name);
  RETV;
}
void glTexStorage2D(unsigned target, int levels, unsigned fmt, int w, int h) {
  if (gl_enter("glTexStorage2D")) RETV;
  struct texture *t = bound_tex ? &textures[bound_tex - 1] : NULL;
  if (target != 0x0DE1 || levels != 1 || !t || t->data || t->img) { gl_bad("glTexStorage2D on texture %u", bound_tex); RETV; }
  if (fmt != 0x8229) err("output format %x is not R8", fmt);
  if (w > cfg_max_tex || h > cfg_max_tex) err("texture %dx%d above the limit", w, h);
  t->w = w; t->h = h; t->fmt = fmt; t->data = calloc((size_t)w, (size_t)h); RETV;
}
static void fakeImageTargetTexture(unsigned target, void *img) {
  if (gl_enter("glEGLImageTargetTexture2DOES")) RETV;
  struct image *im = as_image(img, "glEGLImageTargetTexture2DOES");
  struct texture *t = bound_tex ? &textures[bound_tex - 1] : NULL;
  if (target != 0x0DE1 || !t || !im) { gl_bad("glEGLImageTargetTexture2DOES target %x texture %u", target, bound_tex); RETV; }
  for (int i = 0; i < cfg_nmods; i++) if (cfg_mods[i] == im->mod && cfg_external[i]) { err("an external-only layout bound to GL_TEXTURE_2D"); gl_error = GL_INVALID_OPERATION; RETV; }
  t->img = im; t->w = im->w; t->h = im->h; RETV;
}
void glGenFramebuffers(int n, unsigned *names) {
  if (gl_enter("glGenFramebuffers")) RETV;
  for (int k = 0; k < n; k++) { names[k] = 0; for (int i = 0; i < 16; i++) if (!fbos[i].alive) { fbos[i].alive = 1; fbos[i].tex = 0; fbos[i].ctx = cur; live++; names[k] = i + 1; break; } }
  RETV;
}
void glDeleteFramebuffers(int n, const unsigned *names) {
  gl_enter("glDeleteFramebuffers");
  for (int k = 0; k < n; k++) { unsigned m = names[k]; if (m == 0 || m > 16 || !fbos[m - 1].alive) { err("bad framebuffer %u", m); continue; } fbos[m - 1].alive = 0; live--; if (bound_fbo == m) bound_fbo = 0; }
  RETV;
}
void glBindFramebuffer(unsigned target, unsigned name) {
  if (gl_enter("glBindFramebuffer")) RETV;
  if (target != 0x8D40) err("framebuffer target %x", target);
  if (name && (name > 16 || !fbos[name - 1].alive || fbos[name - 1].ctx != cur)) { err("bind of bad framebuffer %u", name); RETV; }
  bound_fbo = name; RETV;
}
void glFramebufferTexture2D(unsigned target, unsigned att, unsigned textarget, unsigned tex, int level) {
  if (gl_enter("glFramebufferTexture2D")) RETV;
  if (target != 0x8D40 || att != 0x8CE0 || textarget != 0x0DE1 || level != 0 || !bound_fbo) { gl_bad("glFramebufferTexture2D arguments"); RETV; }
  if (!as_texture(tex, "glFramebufferTexture2D")) RETV;
  fbos[bound_fbo - 1].tex = tex; RETV;
}
unsigned glCheckFramebufferStatus(unsigned target) {
  (void)target;
  if (gl_enter("glCheckFramebufferStatus")) RET(0u);
  if (!bound_fbo) RET(0x8CDDu);
  unsigned t = fbos[bound_fbo - 1].tex;
  RET(t && textures[t - 1].alive && textures[t - 1].data ? 0x8CD5u : 0x8CD6u);
}
unsigned glCreateShader(unsigned type) {
  if (gl_enter("glCreateShader")) RET(0u);
  if (type != 0x8B30 && type != 0x8B31) err("shader type %x", type);
  for (int i = 0; i < 32; i++) if (!shaders[i].alive) { shaders[i].alive = 1; shaders[i].type = type; shaders[i].compiled = 0; shaders[i].ctx = cur; live++; RET((unsigned)i + 1); }
  RET(0u);
}
static struct shader *as_shader(unsigned s, const char *what) {
  if (s == 0 || s > 32 || !shaders[s - 1].alive) { err("%s: bad shader %u", what, s); return NULL; }
  if (shaders[s - 1].ctx != cur) err("%s: shader %u of another context", what, s);
  return &shaders[s - 1];
}
void glShaderSource(unsigned s, int count, const char *const *text, const int *len) {
  if (gl_enter("glShaderSource")) RETV;
  struct shader *sh = as_shader(s, "glShaderSource"); if (!sh) RETV;
  if (count != 1 || !len || strncmp(text[0], "#version 300 es", 15)) err("shader source is not one GLSL ES 3.00 string");
  sh->compiled = -1; RETV;
}
void glCompileShader(unsigned s) {
  int f = gl_enter("glCompileShader"); struct shader *sh = as_shader(s, "glCompileShader"); if (!sh) RETV;
  /* Without a source (glShaderSource failed) the compile fails, as a driver's does. */
  sh->compiled = f || sh->compiled != -1 ? 0 : 1; if (f) gl_error = 0; /* a failed compile is not a GL error */ RETV;
}
void glGetShaderiv(unsigned s, unsigned name, int *v) {
  if (gl_enter("glGetShaderiv")) { *v = 0; RETV; }
  struct shader *sh = as_shader(s, "glGetShaderiv"); if (!sh) RETV;
  *v = name == 0x8B81 ? sh->compiled == 1 : name == 0x8B84 ? 9 : 0; RETV;
}
void glGetShaderInfoLog(unsigned s, int max, int *len, char *log) {
  (void)s;
  if (gl_enter("glGetShaderInfoLog")) { if (len) *len = 0; RETV; }
  int n = snprintf(log, max, "fake log"); if (len) *len = n < max ? n : max - 1; RETV;
}
void glDeleteShader(unsigned s) {
  gl_enter("glDeleteShader"); struct shader *sh = as_shader(s, "glDeleteShader"); if (!sh) RETV;
  sh->alive = 0; live--; RETV;
}
unsigned glCreateProgram(void) {
  if (gl_enter("glCreateProgram")) RET(0u);
  for (int i = 0; i < 16; i++) if (!programs[i].alive) { memset(&programs[i], 0, sizeof programs[i]); programs[i].alive = 1; programs[i].ctx = cur; live++; RET((unsigned)i + 1); }
  RET(0u);
}
static struct program *as_program(unsigned p, const char *what) {
  if (p == 0 || p > 16 || !programs[p - 1].alive) { err("%s: bad program %u", what, p); return NULL; }
  if (programs[p - 1].ctx != cur) err("%s: program %u of another context", what, p);
  return &programs[p - 1];
}
void glAttachShader(unsigned p, unsigned s) {
  if (gl_enter("glAttachShader")) RETV;
  struct program *pr = as_program(p, "glAttachShader"); struct shader *sh = as_shader(s, "glAttachShader");
  if (pr && sh && sh->compiled == 1) pr->shaders |= sh->type == 0x8B31 ? 1 : 2;
  RETV;
}
void glLinkProgram(unsigned p) {
  int f = gl_enter("glLinkProgram"); struct program *pr = as_program(p, "glLinkProgram"); if (!pr) RETV;
  pr->linked = !f && pr->shaders == 3; if (f) gl_error = 0; RETV;
}
void glGetProgramiv(unsigned p, unsigned name, int *v) {
  if (gl_enter("glGetProgramiv")) { *v = 0; RETV; }
  struct program *pr = as_program(p, "glGetProgramiv"); if (!pr) RETV;
  *v = name == 0x8B82 ? pr->linked : name == 0x8B84 ? 9 : 0; RETV;
}
void glGetProgramInfoLog(unsigned p, int max, int *len, char *log) {
  (void)p;
  if (gl_enter("glGetProgramInfoLog")) { if (len) *len = 0; RETV; }
  int n = snprintf(log, max, "fake log"); if (len) *len = n < max ? n : max - 1; RETV;
}
void glDeleteProgram(unsigned p) {
  gl_enter("glDeleteProgram"); struct program *pr = as_program(p, "glDeleteProgram"); if (!pr) RETV;
  pr->alive = 0; live--; if (used_program == p) used_program = 0; RETV;
}
void glUseProgram(unsigned p) {
  if (gl_enter("glUseProgram")) RETV;
  if (p) { struct program *pr = as_program(p, "glUseProgram"); if (!pr) RETV; if (!pr->linked) err("using an unlinked program"); }
  used_program = p; RETV;
}
int glGetUniformLocation(unsigned p, const char *name) {
  if (gl_enter("glGetUniformLocation")) RET(-1);
  struct program *pr = as_program(p, "glGetUniformLocation"); if (!pr || !pr->linked) RET(-1);
  RET(!strcmp(name, "src") ? 0 : !strcmp(name, "src_size") ? 1 : !strcmp(name, "dst_size") ? 2 : !strcmp(name, "full") ? 3 : -1);
}
void glUniform1i(int loc, int v) {
  if (gl_enter("glUniform1i")) RETV;
  if (!used_program) { gl_bad("glUniform1i with no program in use"); RETV; }
  struct program *pr = &programs[used_program - 1];
  if (loc == 0) { pr->src_unit = v; pr->set |= 1; } else if (loc == 3) { pr->full = v; pr->set |= 8; } else err("glUniform1i location %d", loc);
  RETV;
}
void glUniform2i(int loc, int a, int b) {
  if (gl_enter("glUniform2i")) RETV;
  if (!used_program) { gl_bad("glUniform2i with no program in use"); RETV; }
  struct program *pr = &programs[used_program - 1];
  if (loc == 1) { pr->src_w = a; pr->src_h = b; pr->set |= 2; } else if (loc == 2) { pr->dst_w = a; pr->dst_h = b; pr->set |= 4; } else err("glUniform2i location %d", loc);
  RETV;
}
void glViewport(int x, int y, int w, int h) { if (gl_enter("glViewport")) RETV; if (x || y) err("viewport origin"); vp_w = w; vp_h = h; RETV; }
void glDrawArrays(unsigned mode, int first, int count) {
  if (gl_enter("glDrawArrays")) RETV;
  if (mode != 4 || first != 0 || count != 3) err("draw %u %d %d", mode, first, count);
  if (!used_program) { gl_bad("draw with no program"); RETV; }
  struct program *pr = &programs[used_program - 1];
  if (pr->set != 15 || pr->src_unit != 0 || active_unit != 0) { gl_bad("draw with uniforms %x unit %d/%u", pr->set, pr->src_unit, active_unit); RETV; }
  if (!bound_fbo || !fbos[bound_fbo - 1].tex) { gl_bad("draw with no framebuffer"); RETV; }
  struct texture *out = &textures[fbos[bound_fbo - 1].tex - 1];
  struct texture *src = bound_tex ? &textures[bound_tex - 1] : NULL;
  if (!src || !src->img) { gl_bad("draw from texture %u without an image", bound_tex); RETV; }
  if (src == out) err("draw from the output texture");
  if ((uint32_t)pr->src_w != src->w || (uint32_t)pr->src_h != src->h) gl_bad("src_size %dx%d for a %ux%u image", pr->src_w, pr->src_h, src->w, src->h);
  if (vp_w != (int)out->w || vp_h != (int)out->h) gl_bad("viewport %dx%d for a %ux%u output", vp_w, vp_h, out->w, out->h);
  int nv12 = (int)out->w == pr->dst_w && (int)out->h == pr->dst_h * 3 / 2;
  int yuv444 = (int)out->w == pr->dst_w * 2 && (int)out->h == pr->dst_h * 3;
  if (!nv12 && !yuv444) err("output %ux%u for a %dx%d picture", out->w, out->h, pr->dst_w, pr->dst_h);
  if (cfg_draw_fails) { gl_error = GL_INVALID_OPERATION; RETV; }
  draws++;
  stat_src_w = pr->src_w; stat_src_h = pr->src_h; stat_dst_w = pr->dst_w; stat_dst_h = pr->dst_h; stat_full = pr->full;
  stat_vp_w = vp_w; stat_vp_h = vp_h; stat_out_w = out->w; stat_out_h = out->h;
  /* A pattern the tests find in the encoder's input: the draw number plus the position. */
  for (uint32_t y = 0; y < out->h; y++) for (uint32_t x = 0; x < out->w; x++) out->data[y * out->w + x] = (uint8_t)(draws * 16 + x + 3 * y);
  RETV;
}
/* Present for the loader; only the real-driver tests call them. */
void glTexImage2D(void) { err("glTexImage2D called"); }
void glReadPixels(void) { err("glReadPixels called"); }
void glFinish(void) { err("glFinish called"); }

void *eglGetProcAddress(const char *name) {
  if (enter("eglGetProcAddress")) RET((void *)NULL);
  void *p = NULL;
  if (!strcmp(name, "eglQueryDevicesEXT")) p = (void *)fakeQueryDevices;
  else if (!strcmp(name, "eglQueryDeviceStringEXT")) p = (void *)fakeQueryDeviceString;
  else if (!strcmp(name, "eglQueryDeviceAttribEXT")) p = (void *)fakeQueryDeviceAttrib;
  else if (!strcmp(name, "eglQueryDmaBufFormatsEXT")) p = cfg_no_dmabuf_ext ? NULL : (void *)fakeQueryDmaBufFormats;
  else if (!strcmp(name, "eglQueryDmaBufModifiersEXT")) p = cfg_no_dmabuf_ext ? NULL : (void *)fakeQueryDmaBufModifiers;
  else if (!strcmp(name, "glEGLImageTargetTexture2DOES")) p = cfg_no_image_ext ? NULL : (void *)fakeImageTargetTexture;
  RET(p);
}
"##;

/// Calls into the stand-in's control functions; one test at a time holds it.
pub(crate) struct FakeEgl {
    lib: Library,
    path: PathBuf,
}

type FnSpec = unsafe extern "C" fn(*const std::ffi::c_char);
type FnFail = unsafe extern "C" fn(*const std::ffi::c_char, std::ffi::c_int);
type FnText = unsafe extern "C" fn() -> *const std::ffi::c_char;
type FnCount = unsafe extern "C" fn() -> std::ffi::c_int;
type FnStat = unsafe extern "C" fn(*const std::ffi::c_char) -> std::ffi::c_int;

fn cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap()
}

impl FakeEgl {
    /// The stand-in, reset to one NVIDIA device (CUDA device 0) whose render node is `node`.
    pub(crate) fn get(node: &std::path::Path) -> (MutexGuard<'static, ()>, FakeEgl) {
        static SERIAL: Mutex<()> = Mutex::new(());
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let path = PATH
            .get_or_init(|| build_fake("egl-fake", FAKE_EGL_C, &[]))
            .clone();
        let lib = Library::open(path.to_str().unwrap()).unwrap();
        let fake = FakeEgl { lib, path };
        fake.reset("");
        // SAFETY: control function of the stand-in.
        unsafe {
            fake.lib.function::<FnSpec>("fake_egl_set_node").unwrap()(
                cstr(node.to_str().unwrap()).as_ptr(),
            )
        };
        (guard, fake)
    }

    /// Library names of the stand-in, for both EGL and GL.
    pub(crate) fn names(&self) -> EglLibNames {
        let path = self.path.to_str().unwrap().to_string();
        EglLibNames {
            egl: path.clone(),
            gles: path,
        }
    }

    /// Resets the stand-in. `devices=<n>`, `cuda=<d0>,<d1>` (-1: not NVIDIA), `formats=`,
    /// `mods=<m>[:<external only>],...`, `reject=<m>,...` (imports that fail), `draw_fails=1`,
    /// `max_tex=<n>`, `no_device_ext=1`, `no_dmabuf_ext=1`, `no_image_ext=1`.
    pub(crate) fn reset(&self, spec: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_egl_reset").unwrap()(cstr(spec).as_ptr()) }
    }

    /// Changes `reject=` or `draw_fails=` keeping every object.
    pub(crate) fn config(&self, spec: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_egl_config").unwrap()(cstr(spec).as_ptr()) }
    }

    pub(crate) fn fail(&self, f: &str, nth: i32) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnFail>("fake_egl_fail").unwrap()(cstr(f).as_ptr(), nth) }
    }

    fn text(&self, f: &str) -> String {
        // SAFETY: the stand-in's text functions return static NUL-terminated buffers.
        unsafe {
            let f: FnText = self.lib.function(f).unwrap();
            std::ffi::CStr::from_ptr(f()).to_string_lossy().into_owned()
        }
    }

    pub(crate) fn log(&self) -> String {
        self.text("fake_egl_log")
    }

    pub(crate) fn errors(&self) -> String {
        self.text("fake_egl_errors")
    }

    /// Live displays, contexts, images, textures, shaders, programs and framebuffers.
    pub(crate) fn live(&self) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnCount>("fake_egl_live").unwrap()() }
    }

    /// A counter or the last value of something (see `fake_egl_stat`).
    pub(crate) fn stat(&self, name: &str) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnStat>("fake_egl_stat").unwrap()(cstr(name).as_ptr()) }
    }

    /// The stand-in's functions the CUDA stand-in reads textures with.
    pub(crate) fn hooks(&self) -> (*const std::ffi::c_void, *const std::ffi::c_void) {
        // SAFETY: looked up as plain addresses, called only by the CUDA stand-in with their C
        // prototypes.
        unsafe {
            (
                self.lib
                    .function::<*const std::ffi::c_void>("fake_egl_texture")
                    .unwrap(),
                self.lib
                    .function::<*const std::ffi::c_void>("fake_egl_current")
                    .unwrap(),
            )
        }
    }
}
