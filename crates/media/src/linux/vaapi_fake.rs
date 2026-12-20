//! Tests of the VA-API backend against a stand-in libva written in C here and built with the
//! system C compiler. The stand-in checks call order, object ids, buffer sizes and the content
//! of the parameter buffers, counts live objects, can fail any call or hang one, and returns
//! the packed headers it was given as the coded picture so the headers can be parsed by FFmpeg.

use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::backend::{BackendError, Codec, EncodedUnit, EncoderBackend, OpenParams};
use super::dmabuf::{self, DmaBufFrame, Route, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888};
use super::encoder::encodes_chroma444;
use super::gbm::GbmDevice;
use super::gbm_fake::FakeGbm;
use super::gpu::{self, Library};
use super::vaapi::{import_caps_with, probe_system, VaEncoder, VaSystem};
use super::vaapi_sys::*;
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;

const FAKE_VA_C: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <pthread.h>
#include <unistd.h>
#include <stddef.h>
#include <fcntl.h>
#include <sys/stat.h>

typedef int VAStatus;
#define OK 0
#define FAIL 1
#define INVALID 0xffffffffu
#define NOT_SUPPORTED 0x80000000u
#define MAXOBJ 4096

enum kind { K_NONE, K_CONFIG, K_CONTEXT, K_SURFACE, K_BUFFER, K_IMAGE };
struct obj {
  int kind; int alive; int display;
  /* config */ int profile, entrypoint;
  /* context */ uint32_t config, targets[8]; int ntargets; int w, h;
  /* surface */ uint32_t rt, fourcc; int sw, sh;
  /* buffer */ uint32_t context; int type; uint8_t *data; size_t size; int mapped; void *segment;
  /* image */ uint32_t image_buf, img_fourcc, surface; int derived;
  /* imported surface */ int imported, import_fd; uint64_t import_mod;
};
/* VADRMPRIMESurfaceDescriptor, checked against the Rust struct. */
struct drm_obj { int fd; uint32_t size; uint64_t modifier; };
struct drm_layer { uint32_t drm_format, num_planes, object_index[4], offset[4], pitch[4]; };
struct drm_desc { uint32_t fourcc, width, height, num_objects; struct drm_obj objects[4]; uint32_t num_layers; struct drm_layer layers[4]; };
_Static_assert(sizeof(struct drm_desc) == SZ_DRM_DESC, "descriptor size");
_Static_assert(offsetof(struct drm_desc, num_layers) == OFF_DRM_NUM_LAYERS, "descriptor layers");
_Static_assert(offsetof(struct drm_desc, layers) == OFF_DRM_LAYERS, "descriptor layers");
struct rect { int16_t x, y; uint16_t w, h; };
#define BGRX 0x58524742u
#define DRM_XR24 0x34325258u
#define DRM_XB24 0x34324258u
static struct obj objs[MAXOBJ];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static char logbuf[1 << 20]; static size_t loglen;
static char errbuf[1 << 16]; static size_t errlen;
static char cfg_vendor[256] = "Intel iHD driver for Intel(R) Gen Graphics - fake";
static int cfg_profiles[16] = {7, 6, 13, 17}; static int cfg_nprofiles = 4;
static int cfg_eps[4] = {8, 6}; static int cfg_neps = 2;
static uint32_t cfg_rc = 2 | 4 | 16, cfg_packed = 1 | 2 | 4 | 8, cfg_maxw = 4096, cfg_maxh = 4096;
static int cfg_vpp = 1, cfg_derive = 1, cfg_emit_ps = 0, cfg_vpp_fails = 0, cfg_full = 0;
static uint8_t last_rc[4 + SZ_RC];
static uint32_t cfg_features = NOT_SUPPORTED, cfg_blocks = NOT_SUPPORTED, cfg_pred = NOT_SUPPORTED;
static char fail_fn[64]; static int fail_nth; static char hang_fn[64]; static volatile int hang_release;
static int calls_seen[64]; static char call_names[64][48]; static int ncall_names;
static int displays_alive, display_inited[16], ndisplays;
static int dpy_ids[16];
/* encode picture state */
static uint32_t pic_target; static int in_picture; static uint32_t pic_context;
static uint32_t pic_bufs[64]; static int npic_bufs;
static uint32_t last_curr = INVALID; static int pictures_done; static int idr_done;
/* DMA-BUF imports: modifiers the driver refuses, failing conversions, counters. */
static uint64_t cfg_reject_mods[16]; static int cfg_nreject; static int cfg_import_vpp_fails;
static int stat_imports, stat_import_fds, stat_image_maps, stat_put_images, stat_import_vpp;
static int last_vpp[8];
static uint8_t out[1 << 20]; static size_t outlen;

static void err(const char *f, ...) {
  va_list ap; va_start(ap, f);
  errlen += vsnprintf(errbuf + errlen, sizeof errbuf - errlen, f, ap);
  va_end(ap);
  if (errlen < sizeof errbuf - 2) { errbuf[errlen++] = '\n'; errbuf[errlen] = 0; }
}
static int counter(const char *fn) {
  for (int i = 0; i < ncall_names; i++) if (!strcmp(call_names[i], fn)) return ++calls_seen[i];
  if (ncall_names < 64) { strcpy(call_names[ncall_names], fn); calls_seen[ncall_names] = 1; ncall_names++; }
  return 1;
}
/* Logs the call and says whether it must fail. */
static int enter(const char *fn) {
  int n = counter(fn);
  loglen += snprintf(logbuf + loglen, sizeof logbuf - loglen, "%s#%d\n", fn, n);
  return fail_fn[0] && !strcmp(fail_fn, fn) && n == fail_nth;
}
static void maybe_hang(const char *fn) {
  if (hang_fn[0] && !strcmp(hang_fn, fn)) { while (!hang_release) usleep(1000); }
}
static uint32_t new_obj(int kind, int dpy) {
  for (uint32_t i = 1; i < MAXOBJ; i++) if (!objs[i].alive) {
    memset(&objs[i], 0, sizeof objs[i]); objs[i].kind = kind; objs[i].alive = 1; objs[i].display = dpy; return i; }
  err("out of objects"); return INVALID;
}
static struct obj *get(uint32_t id, int kind, const char *what) {
  if (id == 0 || id >= MAXOBJ || !objs[id].alive || objs[id].kind != kind) { err("%s: bad id %u", what, id); return NULL; }
  return &objs[id];
}
static int dpy_index(void *dpy) {
  for (int i = 0; i < ndisplays; i++) if ((void *)&dpy_ids[i] == dpy) return i;
  err("unknown display %p", dpy); return -1;
}
static uint32_t rd32(const uint8_t *p, size_t off) { uint32_t v; memcpy(&v, p + off, 4); return v; }

/* ---- control ---- */
static void parse_list(const char *v, int *list, int *n, int max) {
  *n = 0; while (*v && *n < max) { list[(*n)++] = (int)strtol(v, (char **)&v, 0); if (*v == ',') v++; else break; }
}
void fake_va_config(const char *spec);
void fake_va_reset(const char *spec) {
  pthread_mutex_lock(&lock);
  for (int i = 0; i < MAXOBJ; i++) {
    free(objs[i].data); free(objs[i].segment);
    if (objs[i].alive && objs[i].imported) close(objs[i].import_fd);
  }
  memset(objs, 0, sizeof objs);
  loglen = 0; logbuf[0] = 0; errlen = 0; errbuf[0] = 0;
  fail_fn[0] = 0; fail_nth = 0; hang_fn[0] = 0; hang_release = 0; ncall_names = 0;
  displays_alive = 0; ndisplays = 0; in_picture = 0; last_curr = INVALID; pictures_done = 0; idr_done = 0;
  strcpy(cfg_vendor, "Intel iHD driver for Intel(R) Gen Graphics - fake");
  cfg_profiles[0] = 7; cfg_profiles[1] = 6; cfg_profiles[2] = 13; cfg_profiles[3] = 17; cfg_nprofiles = 4;
  cfg_eps[0] = 8; cfg_eps[1] = 6; cfg_neps = 2; cfg_rc = 2 | 4 | 16; cfg_packed = 1 | 2 | 4 | 8;
  cfg_maxw = 4096; cfg_maxh = 4096; cfg_vpp = 1; cfg_derive = 1; cfg_emit_ps = 0; cfg_vpp_fails = 0;
  cfg_full = 0; memset(last_rc, 0, sizeof last_rc);
  cfg_features = cfg_blocks = cfg_pred = NOT_SUPPORTED;
  cfg_nreject = 0; cfg_import_vpp_fails = 0;
  stat_imports = stat_import_fds = stat_image_maps = stat_put_images = stat_import_vpp = 0;
  memset(last_vpp, 0, sizeof last_vpp);
  pthread_mutex_unlock(&lock);
  fake_va_config(spec);
}
/* Changes settings without resetting anything else. */
void fake_va_config(const char *spec) {
  pthread_mutex_lock(&lock);
  char buf[1024]; snprintf(buf, sizeof buf, "%s", spec ? spec : "");
  for (char *save = NULL, *tok = strtok_r(buf, ";", &save); tok; tok = strtok_r(NULL, ";", &save)) {
    char *eq = strchr(tok, '='); if (!eq) continue; *eq = 0; const char *k = tok, *v = eq + 1;
    if (!strcmp(k, "vendor")) snprintf(cfg_vendor, sizeof cfg_vendor, "%s", v);
    else if (!strcmp(k, "profiles")) parse_list(v, cfg_profiles, &cfg_nprofiles, 16);
    else if (!strcmp(k, "eps")) parse_list(v, cfg_eps, &cfg_neps, 4);
    else if (!strcmp(k, "rc")) cfg_rc = strtoul(v, 0, 0);
    else if (!strcmp(k, "packed")) cfg_packed = strtoul(v, 0, 0);
    else if (!strcmp(k, "maxw")) cfg_maxw = strtoul(v, 0, 0);
    else if (!strcmp(k, "maxh")) cfg_maxh = strtoul(v, 0, 0);
    else if (!strcmp(k, "vpp")) cfg_vpp = atoi(v);
    else if (!strcmp(k, "derive")) cfg_derive = atoi(v);
    else if (!strcmp(k, "emit_ps")) cfg_emit_ps = atoi(v);
    else if (!strcmp(k, "vpp_fails")) cfg_vpp_fails = atoi(v);
    else if (!strcmp(k, "full")) cfg_full = atoi(v);
    else if (!strcmp(k, "features")) cfg_features = strtoul(v, 0, 0);
    else if (!strcmp(k, "blocks")) cfg_blocks = strtoul(v, 0, 0);
    else if (!strcmp(k, "pred")) cfg_pred = strtoul(v, 0, 0);
    else if (!strcmp(k, "import_vpp_fails")) cfg_import_vpp_fails = atoi(v);
    else if (!strcmp(k, "reject_mods")) {
      cfg_nreject = 0;
      while (*v && cfg_nreject < 16) { cfg_reject_mods[cfg_nreject++] = strtoull(v, (char **)&v, 0); if (*v == ',') v++; else break; }
    }
  }
  pthread_mutex_unlock(&lock);
}
void fake_va_fail(const char *fn, int nth) { pthread_mutex_lock(&lock); snprintf(fail_fn, sizeof fail_fn, "%s", fn); fail_nth = nth; pthread_mutex_unlock(&lock); }
void fake_va_hang(const char *fn) { snprintf(hang_fn, sizeof hang_fn, "%s", fn); }
void fake_va_release_hang(void) { hang_release = 1; }
const char *fake_va_log(void) { return logbuf; }
const char *fake_va_errors(void) { return errbuf; }
const uint8_t *fake_va_last_rc(void) { return last_rc; }
int fake_va_stat(const char *k) {
  if (!strcmp(k, "imports")) return stat_imports;
  if (!strcmp(k, "import_fds")) return stat_import_fds;
  if (!strcmp(k, "image_maps")) return stat_image_maps;
  if (!strcmp(k, "put_images")) return stat_put_images;
  if (!strcmp(k, "import_vpp")) return stat_import_vpp;
  static const char *names[8] = {"src_w", "src_h", "out_w", "out_h", "filter", "src_fourcc", "src_imported", "out_range"};
  for (int i = 0; i < 8; i++) if (!strcmp(k, names[i])) return last_vpp[i];
  return -1;
}
int fake_va_live(void) {
  int n = displays_alive;
  for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive) n++;
  return n;
}

/* ---- libva-drm ---- */
void *vaGetDisplayDRM(int fd) {
  pthread_mutex_lock(&lock); int f = enter("vaGetDisplayDRM");
  void *r = NULL;
  if (fd < 0) err("vaGetDisplayDRM: bad fd");
  else if (!f && ndisplays < 16) { display_inited[ndisplays] = 0; dpy_ids[ndisplays] = 0; r = &dpy_ids[ndisplays++]; displays_alive++; }
  pthread_mutex_unlock(&lock); return r;
}

/* ---- libva ---- */
#define BEGIN(name) pthread_mutex_lock(&lock); int failing = enter(name); (void)failing; int di = dpy_index(dpy); \
  if (di < 0) { pthread_mutex_unlock(&lock); return FAIL; }
#define NEED_INIT(name) if (!display_inited[di]) { err("%s before vaInitialize", name); }
#define END(st) do { VAStatus s_ = (st); pthread_mutex_unlock(&lock); return s_; } while (0)

typedef void (*msgcb)(void *, const char *);
msgcb vaSetErrorCallback(void *dpy, msgcb cb, void *u) { (void)dpy; (void)u; return cb; }
msgcb vaSetInfoCallback(void *dpy, msgcb cb, void *u) { (void)dpy; (void)u; return cb; }
const char *vaErrorStr(VAStatus s) { return s == 0 ? "success" : "operation failed"; }

VAStatus vaInitialize(void *dpy, int *major, int *minor) {
  maybe_hang("vaInitialize");
  BEGIN("vaInitialize");
  if (failing) END(FAIL);
  if (display_inited[di]) err("vaInitialize twice");
  display_inited[di] = 1; *major = 1; *minor = 14; END(OK);
}
VAStatus vaTerminate(void *dpy) {
  BEGIN("vaTerminate");
  for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].display == di) err("vaTerminate with object %u (kind %d) alive", i, objs[i].kind);
  if (dpy_ids[di] == -1) err("vaTerminate twice");
  dpy_ids[di] = -1; display_inited[di] = 0; displays_alive--; END(OK);
}
const char *vaQueryVendorString(void *dpy) { (void)dpy; return cfg_vendor; }
int vaMaxNumProfiles(void *dpy) { (void)dpy; return 16; }
int vaMaxNumEntrypoints(void *dpy) { (void)dpy; return 4; }
int vaMaxNumImageFormats(void *dpy) { (void)dpy; return 4; }

VAStatus vaQueryConfigProfiles(void *dpy, int *list, int *n) {
  BEGIN("vaQueryConfigProfiles"); NEED_INIT("vaQueryConfigProfiles");
  if (failing) END(FAIL);
  int k = 0;
  for (int i = 0; i < cfg_nprofiles; i++) list[k++] = cfg_profiles[i];
  if (cfg_vpp) list[k++] = -1;
  *n = k; END(OK);
}
static int has_profile(int p) { if (p == -1) return cfg_vpp; for (int i = 0; i < cfg_nprofiles; i++) if (cfg_profiles[i] == p) return 1; return 0; }
VAStatus vaQueryConfigEntrypoints(void *dpy, int profile, int *list, int *n) {
  BEGIN("vaQueryConfigEntrypoints"); NEED_INIT("vaQueryConfigEntrypoints");
  if (failing || !has_profile(profile)) END(FAIL);
  if (profile == -1) { list[0] = 10; *n = 1; END(OK); }
  for (int i = 0; i < cfg_neps; i++) list[i] = cfg_eps[i];
  *n = cfg_neps; END(OK);
}
struct attrib { int type; uint32_t value; };
VAStatus vaGetConfigAttributes(void *dpy, int profile, int ep, struct attrib *a, int n) {
  BEGIN("vaGetConfigAttributes"); NEED_INIT("vaGetConfigAttributes");
  if (failing || !has_profile(profile)) END(FAIL);
  (void)ep;
  for (int i = 0; i < n; i++) {
    switch (a[i].type) {
      case 0: a[i].value = profile == 27 ? 0x400 | 0x4 : 1 | 0x20000; break;
      case 5: a[i].value = cfg_rc; break;
      case 10: a[i].value = cfg_packed; break;
      case 18: a[i].value = cfg_maxw; break;
      case 19: a[i].value = cfg_maxh; break;
      case 50: a[i].value = profile == 17 || profile == 27 ? cfg_features : NOT_SUPPORTED; break;
      case 51: a[i].value = profile == 17 || profile == 27 ? cfg_blocks : NOT_SUPPORTED; break;
      case 39: a[i].value = cfg_pred; break;
      default: a[i].value = NOT_SUPPORTED;
    }
  }
  END(OK);
}
VAStatus vaCreateConfig(void *dpy, int profile, int ep, struct attrib *a, int n, uint32_t *id) {
  BEGIN("vaCreateConfig"); NEED_INIT("vaCreateConfig");
  if (failing) END(FAIL);
  if (!has_profile(profile)) { err("vaCreateConfig: profile %d not offered", profile); END(FAIL); }
  if (profile == -1 ? ep != 10 : (ep != cfg_eps[0] && (cfg_neps < 2 || ep != cfg_eps[1]))) { err("vaCreateConfig: entrypoint %d", ep); END(FAIL); }
  for (int i = 0; i < n; i++) {
    if (a[i].type == 0 && a[i].value != (profile == 27 ? 0x400u : 1u)) err("vaCreateConfig: RT format %u for profile %d", a[i].value, profile);
    if (a[i].type == 5 && (a[i].value & ~cfg_rc || __builtin_popcount(a[i].value) != 1)) err("vaCreateConfig: rate control %u", a[i].value);
    if (a[i].type == 10 && (a[i].value & ~cfg_packed)) err("vaCreateConfig: packed headers %u not offered", a[i].value);
  }
  uint32_t o = new_obj(K_CONFIG, di); objs[o].profile = profile; objs[o].entrypoint = ep; *id = o; END(OK);
}
VAStatus vaDestroyConfig(void *dpy, uint32_t id) {
  BEGIN("vaDestroyConfig");
  struct obj *o = get(id, K_CONFIG, "vaDestroyConfig"); if (!o) END(FAIL);
  for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].kind == K_CONTEXT && objs[i].config == id) err("vaDestroyConfig: context %d still uses it", i);
  o->alive = 0; END(OK);
}
struct surf_attrib { int type; uint32_t flags; int vtype; int pad; union { int32_t i; void *p; } v; };
VAStatus vaCreateSurfaces(void *dpy, unsigned rt, unsigned w, unsigned h, uint32_t *ids, unsigned n, struct surf_attrib *a, unsigned na) {
  BEGIN("vaCreateSurfaces"); NEED_INIT("vaCreateSurfaces");
  if (failing) END(FAIL);
  if (w > cfg_maxw || h > cfg_maxh || w == 0 || h == 0) { err("vaCreateSurfaces: size %ux%u", w, h); END(FAIL); }
  uint32_t fourcc = rt == 1 ? 0x3231564e : rt == 0x400 ? Y410 : 0x58524742;
  uint32_t memtype = 0; struct drm_desc *desc = NULL; int has_fourcc = 0;
  for (unsigned i = 0; i < na; i++) {
    int vtype = a[i].type == 7 ? 3 : 1;
    if (a[i].type != 1 && a[i].type != 6 && a[i].type != 7) err("vaCreateSurfaces: attribute type %d", a[i].type);
    if (a[i].flags != 2 || a[i].vtype != vtype) err("vaCreateSurfaces: attribute %d flags %u type %d", a[i].type, a[i].flags, a[i].vtype);
    if (a[i].type == 1) { fourcc = (uint32_t)a[i].v.i; has_fourcc = 1; }
    if (a[i].type == 6) memtype = (uint32_t)a[i].v.i;
    if (a[i].type == 7) desc = a[i].v.p;
  }
  if (memtype == 0x40000000) {
    /* Import of one DMA-BUF RGB picture: one object, one layer, one plane. */
    if (!desc) { err("vaCreateSurfaces: import without a descriptor"); END(FAIL); }
    if (n != 1) err("vaCreateSurfaces: import of %u surfaces", n);
    if (rt != 0x20000) err("vaCreateSurfaces: import with rt %u", rt);
    if (desc->fourcc != BGRX && desc->fourcc != RGBX) { err("vaCreateSurfaces: import fourcc %x", desc->fourcc); END(FAIL); }
    if (has_fourcc && fourcc != desc->fourcc) err("vaCreateSurfaces: import pixel format %x, descriptor %x", fourcc, desc->fourcc);
    if (desc->width != w || desc->height != h) err("vaCreateSurfaces: import %ux%u, descriptor %ux%u", w, h, desc->width, desc->height);
    struct drm_layer *l = &desc->layers[0];
    if (desc->num_objects != 1 || desc->num_layers != 1 || l->num_planes != 1 || l->object_index[0] != 0) {
      err("vaCreateSurfaces: import of %u objects, %u layers, %u planes", desc->num_objects, desc->num_layers, l->num_planes); END(FAIL); }
    if (l->drm_format != (desc->fourcc == BGRX ? DRM_XR24 : DRM_XB24)) err("vaCreateSurfaces: DRM format %x for %x", l->drm_format, desc->fourcc);
    int fd = desc->objects[0].fd; struct stat st;
    if (fd < 0 || fcntl(fd, F_GETFD) == -1 || fstat(fd, &st) != 0) { err("vaCreateSurfaces: import descriptor %d is not open", fd); END(FAIL); }
    uint64_t need = (uint64_t)l->offset[0] + (uint64_t)l->pitch[0] * h;
    if (l->pitch[0] < w * 4 || need > desc->objects[0].size || desc->objects[0].size > (uint64_t)st.st_size)
      err("vaCreateSurfaces: import pitch %u, object %u bytes, file %lld bytes", l->pitch[0], desc->objects[0].size, (long long)st.st_size);
    uint64_t mod = desc->objects[0].modifier;
    for (int i = 0; i < cfg_nreject; i++) if (cfg_reject_mods[i] == mod) END(FAIL);
    uint32_t o = new_obj(K_SURFACE, di); objs[o].rt = rt; objs[o].fourcc = desc->fourcc; objs[o].sw = w; objs[o].sh = h;
    objs[o].imported = 1; objs[o].import_fd = dup(fd); objs[o].import_mod = mod;
    stat_imports++; stat_import_fds++; ids[0] = o;
    END(OK);
  }
  if (memtype || desc) err("vaCreateSurfaces: memory type %x", memtype);
  if ((rt == 1) != (fourcc == 0x3231564e) || (rt == 0x400) != (fourcc == Y410)) err("vaCreateSurfaces: rt %u with fourcc %x", rt, fourcc);
  for (unsigned i = 0; i < n; i++) {
    uint32_t o = new_obj(K_SURFACE, di); objs[o].rt = rt; objs[o].fourcc = fourcc; objs[o].sw = w; objs[o].sh = h; ids[i] = o; }
  END(OK);
}
VAStatus vaDestroySurfaces(void *dpy, uint32_t *ids, int n) {
  BEGIN("vaDestroySurfaces");
  for (int k = 0; k < n; k++) {
    struct obj *o = get(ids[k], K_SURFACE, "vaDestroySurfaces"); if (!o) continue;
    for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].kind == K_CONTEXT)
      for (int t = 0; t < objs[i].ntargets; t++) if (objs[i].targets[t] == ids[k]) err("vaDestroySurfaces: context %d still renders to %u", i, ids[k]);
    for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].kind == K_IMAGE && objs[i].derived && objs[i].surface == ids[k]) err("vaDestroySurfaces: derived image %d alive", i);
    if (o->imported) { close(o->import_fd); stat_import_fds--; }
    o->alive = 0;
  }
  END(OK);
}
VAStatus vaCreateContext(void *dpy, uint32_t cfg, int w, int h, int flag, uint32_t *targets, int n, uint32_t *id) {
  BEGIN("vaCreateContext"); NEED_INIT("vaCreateContext");
  if (failing) END(FAIL);
  if (!get(cfg, K_CONFIG, "vaCreateContext")) END(FAIL);
  if (flag != 1) err("vaCreateContext: flag %d", flag);
  if (n < 1 || n > 8) { err("vaCreateContext: %d targets", n); END(FAIL); }
  for (int i = 0; i < n; i++) if (!get(targets[i], K_SURFACE, "vaCreateContext target")) END(FAIL);
  if (objs[cfg].profile == -1 && cfg_vpp_fails) END(FAIL);
  uint32_t o = new_obj(K_CONTEXT, di); objs[o].config = cfg; objs[o].w = w; objs[o].h = h; objs[o].ntargets = n;
  memcpy(objs[o].targets, targets, n * 4); *id = o; END(OK);
}
VAStatus vaDestroyContext(void *dpy, uint32_t id) {
  BEGIN("vaDestroyContext");
  struct obj *o = get(id, K_CONTEXT, "vaDestroyContext"); if (!o) END(FAIL);
  for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].kind == K_BUFFER && objs[i].context == id) err("vaDestroyContext: buffer %d (type %d) alive", i, objs[i].type);
  o->alive = 0; END(OK);
}
static size_t expected_size(int profile, int type, const uint8_t *data) {
  int hevc = profile == 17 || profile == 27;
  switch (type) {
    case 22: return hevc ? SZ_SEQ_HEVC : SZ_SEQ_H264;
    case 23: return hevc ? SZ_PIC_HEVC : SZ_PIC_H264;
    case 24: return hevc ? SZ_SLICE_HEVC : SZ_SLICE_H264;
    case 25: return SZ_PACKED_PARAM;
    case 27: switch (rd32(data, 0)) { case 1: return 4 + SZ_RC; case 5: return 4 + SZ_HRD; case 0: return 4 + SZ_FPS; default: return 0; }
    case 41: return SZ_PIPELINE;
    default: return (size_t)-1;
  }
}
VAStatus vaCreateBuffer(void *dpy, uint32_t ctx, int type, unsigned size, unsigned n, void *data, uint32_t *id) {
  BEGIN("vaCreateBuffer"); NEED_INIT("vaCreateBuffer");
  if (failing) END(FAIL);
  struct obj *c = get(ctx, K_CONTEXT, "vaCreateBuffer"); if (!c) END(FAIL);
  if (n != 1) err("vaCreateBuffer: %u elements", n);
  int profile = objs[c->config].profile;
  if (type == 21) { if (data) err("coded buffer with data"); if (size < (unsigned)(c->w * c->h)) err("coded buffer too small"); }
  else if (!data) { err("vaCreateBuffer type %d without data", type); END(FAIL); }
  else if (type != 26) {
    size_t want = expected_size(profile, type, data);
    if (want == (size_t)-1) err("vaCreateBuffer: unexpected type %d", type);
    else if (want != size) err("vaCreateBuffer: type %d size %u, header size %zu", type, size, want);
  }
  if ((type == 41) != (profile == -1)) err("vaCreateBuffer: type %d on a %s context", type, profile == -1 ? "video processing" : "encode");
  if (type == 27 && data && size == 4 + SZ_RC && rd32(data, 0) == 1) memcpy(last_rc, data, size);
  uint32_t o = new_obj(K_BUFFER, di); objs[o].context = ctx; objs[o].type = type; objs[o].size = size;
  objs[o].data = calloc(1, size ? size : 1); if (data) memcpy(objs[o].data, data, size);
  *id = o; END(OK);
}
VAStatus vaDestroyBuffer(void *dpy, uint32_t id) {
  BEGIN("vaDestroyBuffer");
  struct obj *o = get(id, K_BUFFER, "vaDestroyBuffer"); if (!o) END(FAIL);
  if (o->mapped) err("vaDestroyBuffer: buffer %u still mapped", id);
  for (int i = 0; in_picture && i < npic_bufs; i++) if (pic_bufs[i] == id) err("vaDestroyBuffer %u inside a picture", id);
  free(o->data); o->data = NULL; free(o->segment); o->segment = NULL; o->alive = 0; END(OK);
}
VAStatus vaMapBuffer(void *dpy, uint32_t id, void **p) {
  BEGIN("vaMapBuffer");
  if (failing) END(FAIL);
  struct obj *o = get(id, K_BUFFER, "vaMapBuffer"); if (!o) END(FAIL);
  if (o->mapped) err("vaMapBuffer: %u mapped twice", id);
  o->mapped = 1;
  if (o->type == 1000) stat_image_maps++;
  if (o->type == 21) {
    free(o->segment); o->segment = calloc(1, SZ_SEGMENT);
    uint8_t *s = o->segment; uint32_t sz = (uint32_t)outlen; memcpy(s, &sz, 4);
    void *buf = o->data; memcpy(o->data, out, outlen < o->size ? outlen : o->size); memcpy(s + OFF_SEG_BUF, &buf, sizeof buf);
    *p = s;
  } else *p = o->data;
  END(OK);
}
VAStatus vaUnmapBuffer(void *dpy, uint32_t id) {
  BEGIN("vaUnmapBuffer");
  struct obj *o = get(id, K_BUFFER, "vaUnmapBuffer"); if (!o) END(FAIL);
  if (!o->mapped) err("vaUnmapBuffer: %u not mapped", id);
  /* A Y410 upload must have written every pixel of the picture: alpha is opaque everywhere. */
  for (int i = 1; i < MAXOBJ; i++) if (objs[i].alive && objs[i].kind == K_IMAGE && objs[i].image_buf == id && objs[i].img_fourcc == Y410) {
    uint32_t pitch = ((uint32_t)objs[i].sw * 4 + 63) & ~63u;
    for (int y = 0; y < objs[i].sh; y++) for (int x = 0; x < objs[i].sw; x++)
      if ((rd32(o->data, (size_t)y * pitch + (size_t)x * 4) >> 30) != 3) { err("Y410 pixel %d,%d not written", x, y); y = objs[i].sh; break; }
  }
  o->mapped = 0;
  END(failing ? FAIL : OK);
}
VAStatus vaBeginPicture(void *dpy, uint32_t ctx, uint32_t target) {
  BEGIN("vaBeginPicture");
  if (failing) END(FAIL);
  struct obj *c = get(ctx, K_CONTEXT, "vaBeginPicture"); if (!c) END(FAIL);
  if (!get(target, K_SURFACE, "vaBeginPicture target")) END(FAIL);
  int ok = 0; for (int t = 0; t < c->ntargets; t++) ok |= c->targets[t] == target;
  if (!ok) err("vaBeginPicture: surface %u is not a target of context %u", target, ctx);
  if (in_picture) err("vaBeginPicture inside a picture");
  in_picture = 1; pic_context = ctx; pic_target = target; npic_bufs = 0; END(OK);
}
VAStatus vaRenderPicture(void *dpy, uint32_t ctx, uint32_t *ids, int n) {
  BEGIN("vaRenderPicture");
  if (!in_picture || ctx != pic_context) err("vaRenderPicture outside its picture");
  for (int i = 0; i < n; i++) {
    struct obj *b = get(ids[i], K_BUFFER, "vaRenderPicture");
    if (b && b->context != ctx) err("vaRenderPicture: buffer %u of context %u", ids[i], b->context);
    if (npic_bufs < 64) pic_bufs[npic_bufs++] = ids[i];
  }
  END(failing ? FAIL : OK);
}
static void emit(const uint8_t *p, size_t n) { if (outlen + n < sizeof out) { memcpy(out + outlen, p, n); outlen += n; } }
static void check_encode(struct obj *c) {
  int profile = objs[c->config].profile, hevc = profile == 17 || profile == 27;
  const uint8_t *seq = 0, *pic = 0, *slice = 0, *packed_param = 0;
  int nslices = 0, idr, has_rc = 0, has_hrd = 0;
  uint8_t sets[4096]; size_t setlen = 0; uint8_t sh[512]; size_t shlen = 0;
  outlen = 0;
  for (int i = 0; i < npic_bufs; i++) {
    struct obj *b = &objs[pic_bufs[i]];
    if (!b->alive) continue;
    switch (b->type) {
      case 22: seq = b->data; break;
      case 23: if (pic) err("two picture parameter buffers"); pic = b->data; break;
      case 24: slice = b->data; nslices++; break;
      case 25: packed_param = b->data; break;
      case 26: {
        if (!packed_param) { err("packed data without parameter buffer"); break; }
        uint32_t t = rd32(packed_param, 0), bits = rd32(packed_param, 4);
        if (packed_param[8] != 1) err("packed header without emulation bytes flag");
        if (bits > b->size * 8 || bits + 8 <= b->size * 8) err("packed header %u bits in %zu bytes", bits, b->size);
        if (t == 1) { if (!(cfg_packed & 1)) err("packed sequence header not taken"); memcpy(sets + setlen, b->data, b->size); setlen += b->size; }
        else if (t == 3) {
          if (!(cfg_packed & 4)) err("packed slice header not taken");
          memcpy(sh, b->data, b->size); shlen = b->size;
          /* The driver goes on from the exact bit length: CABAC alignment bits are ones. */
          if (bits % 8) sh[shlen - 1] |= (uint8_t)((1u << (8 - bits % 8)) - 1);
        }
        else err("packed header type %u", t);
        packed_param = 0; break; }
      case 27: { uint32_t t = rd32(b->data, 0);
        if (t == 1) { has_rc = 1; if (rd32(b->data, 4) == 0) err("rate control without bitrate"); }
        if (t == 5) { has_hrd = 1; if (rd32(b->data, 8) == 0) err("HRD without buffer size"); }
        break; }
      default: err("unexpected buffer type %d in a picture", b->type);
    }
  }
  if (!pic || nslices != 1) { err("picture needs one picture and one slice buffer (got %d slices)", nslices); return; }
  uint32_t coded = rd32(pic, hevc ? OFF_PIC_HEVC_CODED : OFF_PIC_H264_CODED);
  struct obj *cb = get(coded, K_BUFFER, "coded_buf");
  if (cb && cb->type != 21) err("coded_buf %u is not a coded buffer", coded);
  uint32_t fields = rd32(pic, hevc ? OFF_PIC_HEVC_FIELDS : OFF_PIC_H264_FIELDS);
  idr = fields & 1;
  uint32_t curr = rd32(pic, 0);
  int is_target = 0; for (int t = 0; t < c->ntargets; t++) is_target |= c->targets[t] == curr;
  if (!is_target || curr == pic_target) err("reconstructed picture %u is not a separate target", curr);
  uint32_t ref = rd32(pic, hevc ? OFF_PIC_HEVC_REF0 : OFF_PIC_H264_REF0);
  uint32_t lref = rd32(slice, hevc ? OFF_SLICE_HEVC_L0 : OFF_SLICE_H264_L0);
  int stype = slice[hevc ? OFF_SLICE_HEVC_TYPE : OFF_SLICE_H264_TYPE];
  if (pictures_done == 0 && !idr) err("first picture is not an IDR");
  if (idr) {
    if (!seq) err("IDR without sequence parameters");
    if (!has_rc || !has_hrd) err("IDR without rate control");
    if (ref != INVALID) err("IDR with a reference");
    if (stype != 2) err("IDR slice type %d", stype);
    if (hevc ? rd32(seq, OFF_SEQ_HEVC_W) & 0xffff : rd32(seq, OFF_SEQ_H264_WMBS) & 0xffff) {} else err("sequence without size");
    if (hevc && seq) {
      /* Main: 8-bit 4:2:0; Main 4:4:4 10: range extensions profile, 10-bit 4:4:4. */
      int c444 = profile == 27; uint32_t f = rd32(seq, OFF_SEQ_HEVC_FIELDS);
      uint32_t chroma = (f >> S_SEQ_CHROMA) & 3, luma = (f >> S_SEQ_LUMA_DEPTH) & 7, cdepth = (f >> S_SEQ_CHROMA_DEPTH) & 7;
      if (seq[0] != (c444 ? 4 : 1)) err("HEVC profile %d for VA profile %d", seq[0], profile);
      if (chroma != (c444 ? 3u : 1u) || luma != (c444 ? 2u : 0u) || cdepth != luma) err("HEVC chroma %u depths %u/%u for VA profile %d", chroma, luma, cdepth, profile);
    }
  } else {
    if (ref != last_curr || lref != last_curr) err("P picture references %u/%u, previous was %u", ref, lref, last_curr);
    if (curr == last_curr) err("P picture overwrites its reference");
    if (hevc) { if (stype != 1 && stype != 0) err("HEVC P slice type %d", stype);
      if (stype == 0 && rd32(slice, OFF_SLICE_HEVC_L1) != last_curr) err("GPB list 1 differs"); }
    else if (stype != 0) err("H.264 P slice type %d", stype);
  }
  struct obj *in = get(pic_target, K_SURFACE, "input");
  if (in && in->fourcc != (profile == 27 ? Y410 : 0x3231564e)) err("input surface %x for VA profile %d", in->fourcc, profile);
  last_curr = curr; pictures_done++;
  /* What a driver writes: parameter sets, then the slice. */
  if (idr) {
    if (setlen) emit(sets, setlen);
    else if (cfg_emit_ps == 2 || (cfg_emit_ps == 1 && idr_done == 0)) {
      static const uint8_t avc[] = {0,0,0,1,0x67,0x64,0,0x28,0xac, 0,0,0,1,0x68,0xee,0x3c,0x80};
      static const uint8_t hv[] = {0,0,0,1,0x40,1,0x0c, 0,0,0,1,0x42,1,1, 0,0,0,1,0x44,1,0xc1};
      if (hevc) emit(hv, sizeof hv); else emit(avc, sizeof avc);
    }
    idr_done++;
  }
  if (shlen) emit(sh, shlen);
  else { uint8_t h[6] = {0, 0, 0, 1, 0, 0};
    if (hevc) { h[4] = (idr ? 19 : 1) << 1; h[5] = 1; emit(h, 6); } else { h[4] = idr ? 0x65 : 0x41; emit(h, 5); } }
  static const uint8_t data[16] = {0x88, 0x84, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x80};
  emit(data, sizeof data);
}
/* Checks a video processing picture; nonzero when it must fail. */
static int check_vpp(void) {
  int bad = 0;
  struct obj *t = get(pic_target, K_SURFACE, "pipeline target");
  for (int i = 0; i < npic_bufs; i++) {
    struct obj *b = &objs[pic_bufs[i]];
    if (!b->alive || b->type != 41) { err("video processing picture with buffer type %d", b->type); continue; }
    uint32_t src = rd32(b->data, 0);
    struct obj *s = get(src, K_SURFACE, "pipeline surface");
    if (s && s->fourcc != BGRX && !(s->imported && s->fourcc == RGBX)) err("pipeline source %x is not BGRX (or imported RGBX)", s->fourcc);
    const struct rect *sr, *orr;
    memcpy(&sr, b->data + OFF_PIPE_REGION, sizeof sr); memcpy(&orr, b->data + OFF_PIPE_OUT_REGION, sizeof orr);
    if (!sr || !orr) { err("pipeline without a source or output region"); continue; }
    if (s && (sr->x < 0 || sr->y < 0 || sr->x + sr->w > s->sw || sr->y + sr->h > s->sh || !sr->w || !sr->h))
      err("source region %ux%u at %d,%d outside the %dx%d source", sr->w, sr->h, sr->x, sr->y, s->sw, s->sh);
    if (t && (orr->x < 0 || orr->y < 0 || orr->x + orr->w > t->sw || orr->y + orr->h > t->sh || !orr->w || !orr->h))
      err("output region %ux%u at %d,%d outside the %dx%d target", orr->w, orr->h, orr->x, orr->y, t->sw, t->sh);
    if (rd32(b->data, OFF_PIPE_IN_STD) != 8) err("pipeline input is not sRGB");
    if (b->data[OFF_PIPE_IN_RANGE] != 2) err("pipeline input range is %d", b->data[OFF_PIPE_IN_RANGE]);
    if (rd32(b->data, OFF_PIPE_OUT_STD) != 2) err("pipeline output is not BT.709");
    if (b->data[OFF_PIPE_OUT_RANGE] != (cfg_full ? 2 : 1)) err("pipeline output range is %d", b->data[OFF_PIPE_OUT_RANGE]);
    uint32_t filter = rd32(b->data, OFF_PIPE_FILTER);
    int scaled = sr->w != orr->w || sr->h != orr->h;
    if (filter != (scaled ? 0x200u : 0u)) err("pipeline filter flags %x for %ux%u to %ux%u", filter, sr->w, sr->h, orr->w, orr->h);
    int rec[8] = {sr->w, sr->h, orr->w, orr->h, (int)filter, s ? (int)s->fourcc : 0, s ? s->imported : 0, b->data[OFF_PIPE_OUT_RANGE]};
    memcpy(last_vpp, rec, sizeof rec);
    if (s && s->imported) { stat_import_vpp++; if (cfg_import_vpp_fails) bad = 1; }
  }
  return bad;
}
VAStatus vaEndPicture(void *dpy, uint32_t ctx) {
  BEGIN("vaEndPicture");
  if (!in_picture || ctx != pic_context) err("vaEndPicture without vaBeginPicture");
  struct obj *c = get(ctx, K_CONTEXT, "vaEndPicture");
  int bad = 0;
  if (c && !failing) { if (objs[c->config].profile == -1) bad = check_vpp(); else check_encode(c); }
  in_picture = 0;
  END(failing || bad ? FAIL : OK);
}
VAStatus vaSyncSurface(void *dpy, uint32_t s) {
  BEGIN("vaSyncSurface");
  if (!get(s, K_SURFACE, "vaSyncSurface")) END(FAIL);
  END(failing ? FAIL : OK);
}
struct image_format { uint32_t fourcc, byte_order, bpp, depth, r, g, b, a, res[4]; };
VAStatus vaQueryImageFormats(void *dpy, struct image_format *f, int *n) {
  BEGIN("vaQueryImageFormats");
  if (failing) END(FAIL);
  memset(f, 0, 3 * sizeof *f); f[0].fourcc = 0x3231564e; f[1].fourcc = 0x58524742; f[2].fourcc = Y410; *n = 3; END(OK);
}
static void fill_image(uint8_t *img, uint32_t id, uint32_t fourcc, int w, int h, uint32_t buf) {
  memset(img, 0, SZ_IMAGE);
  memcpy(img + 0, &id, 4); memcpy(img + 4, &fourcc, 4); memcpy(img + OFF_IMG_BUF, &buf, 4);
  uint16_t w16 = w, h16 = h; memcpy(img + OFF_IMG_W, &w16, 2); memcpy(img + OFF_IMG_W + 2, &h16, 2);
  int nv12 = fourcc == 0x3231564e; uint32_t pitch = ((nv12 ? w : w * 4) + 63) & ~63u; /* BGRX and Y410: 4 bytes */
  uint32_t planes = nv12 ? 2 : 1, off1 = pitch * h, size = nv12 ? pitch * h * 3 / 2 : pitch * h;
  memcpy(img + OFF_IMG_DATA_SIZE, &size, 4); memcpy(img + OFF_IMG_PLANES, &planes, 4);
  memcpy(img + OFF_IMG_PITCHES, &pitch, 4); memcpy(img + OFF_IMG_PITCHES + 4, &pitch, 4);
  memcpy(img + OFF_IMG_OFFSETS + 4, &off1, 4);
}
static VAStatus make_image(int di, uint32_t fourcc, int w, int h, uint8_t *img, uint32_t surface, int derived) {
  uint32_t io = new_obj(K_IMAGE, di), bo = new_obj(K_BUFFER, di);
  int nv12 = fourcc == 0x3231564e; uint32_t pitch = ((nv12 ? w : w * 4) + 63) & ~63u;
  size_t size = nv12 ? (size_t)pitch * h * 3 / 2 : (size_t)pitch * h;
  objs[bo].type = 1000; objs[bo].size = size; objs[bo].data = calloc(1, size);
  objs[io].image_buf = bo; objs[io].img_fourcc = fourcc; objs[io].surface = surface; objs[io].derived = derived;
  objs[io].sw = w; objs[io].sh = h;
  fill_image(img, io, fourcc, w, h, bo); return OK;
}
VAStatus vaDeriveImage(void *dpy, uint32_t surface, uint8_t *img) {
  BEGIN("vaDeriveImage");
  struct obj *s = get(surface, K_SURFACE, "vaDeriveImage"); if (!s) END(FAIL);
  if (failing || !cfg_derive) END(FAIL);
  END(make_image(di, s->fourcc, s->sw, s->sh, img, surface, 1));
}
VAStatus vaCreateImage(void *dpy, struct image_format *f, int w, int h, uint8_t *img) {
  BEGIN("vaCreateImage");
  if (failing) END(FAIL);
  if (f->fourcc != 0x3231564e && f->fourcc != 0x58524742 && f->fourcc != Y410) { err("vaCreateImage fourcc %x", f->fourcc); END(FAIL); }
  END(make_image(di, f->fourcc, w, h, img, INVALID, 0));
}
VAStatus vaDestroyImage(void *dpy, uint32_t id) {
  BEGIN("vaDestroyImage");
  struct obj *o = get(id, K_IMAGE, "vaDestroyImage"); if (!o) END(FAIL);
  struct obj *b = get(o->image_buf, K_BUFFER, "image buffer");
  if (b) { if (b->mapped) err("vaDestroyImage: still mapped"); free(b->data); b->data = NULL; b->alive = 0; }
  o->alive = 0; END(OK);
}
VAStatus vaPutImage(void *dpy, uint32_t surface, uint32_t image, int sx, int sy, unsigned sw, unsigned sh, int dx, int dy, unsigned dw, unsigned dh) {
  BEGIN("vaPutImage");
  if (failing) END(FAIL);
  struct obj *s = get(surface, K_SURFACE, "vaPutImage"); struct obj *i = get(image, K_IMAGE, "vaPutImage image");
  if (!s || !i) END(FAIL);
  stat_put_images++;
  if (s->fourcc != i->img_fourcc) err("vaPutImage: image %x into surface %x", i->img_fourcc, s->fourcc);
  if (sx || sy || dx || dy || sw != dw || sh != dh || (int)sw > i->sw || (int)sh > i->sh || (int)dw > s->sw || (int)dh > s->sh)
    err("vaPutImage: rectangle %ux%u into %dx%d", sw, sh, s->sw, s->sh);
  END(OK);
}
"#;

/// First bit of a bit field.
fn shift(bits: gpu::Bits) -> usize {
    let mut word = 0;
    bits.set(&mut word, 1);
    word.trailing_zeros() as usize
}

/// Byte offsets and sizes the stand-in reads, from the structs checked against the headers.
fn layout_defines() -> Vec<String> {
    use VAEncSequenceParameterBufferHEVC_seq_fields as seq_fields;
    let d = |name: &str, value: usize| format!("-D{name}={value}");
    vec![
        d("SZ_SEQ_H264", size_of::<VAEncSequenceParameterBufferH264>()),
        d("SZ_PIC_H264", size_of::<VAEncPictureParameterBufferH264>()),
        d("SZ_SLICE_H264", size_of::<VAEncSliceParameterBufferH264>()),
        d("SZ_SEQ_HEVC", size_of::<VAEncSequenceParameterBufferHEVC>()),
        d("SZ_PIC_HEVC", size_of::<VAEncPictureParameterBufferHEVC>()),
        d("SZ_SLICE_HEVC", size_of::<VAEncSliceParameterBufferHEVC>()),
        d(
            "SZ_PACKED_PARAM",
            size_of::<VAEncPackedHeaderParameterBuffer>(),
        ),
        d("SZ_PIPELINE", size_of::<VAProcPipelineParameterBuffer>()),
        d("SZ_RC", size_of::<VAEncMiscParameterRateControl>()),
        d("SZ_HRD", size_of::<VAEncMiscParameterHRD>()),
        d("SZ_FPS", size_of::<VAEncMiscParameterFrameRate>()),
        d("SZ_IMAGE", size_of::<VAImage>()),
        d("SZ_SEGMENT", size_of::<VACodedBufferSegment>()),
        d("OFF_SEG_BUF", offset_of!(VACodedBufferSegment, buf)),
        d(
            "OFF_PIC_H264_CODED",
            offset_of!(VAEncPictureParameterBufferH264, coded_buf),
        ),
        d(
            "OFF_PIC_H264_FIELDS",
            offset_of!(VAEncPictureParameterBufferH264, pic_fields),
        ),
        d(
            "OFF_PIC_H264_REF0",
            offset_of!(VAEncPictureParameterBufferH264, ReferenceFrames),
        ),
        d(
            "OFF_PIC_HEVC_CODED",
            offset_of!(VAEncPictureParameterBufferHEVC, coded_buf),
        ),
        d(
            "OFF_PIC_HEVC_FIELDS",
            offset_of!(VAEncPictureParameterBufferHEVC, pic_fields),
        ),
        d(
            "OFF_PIC_HEVC_REF0",
            offset_of!(VAEncPictureParameterBufferHEVC, reference_frames),
        ),
        d(
            "OFF_SLICE_H264_TYPE",
            offset_of!(VAEncSliceParameterBufferH264, slice_type),
        ),
        d(
            "OFF_SLICE_H264_L0",
            offset_of!(VAEncSliceParameterBufferH264, RefPicList0),
        ),
        d(
            "OFF_SLICE_HEVC_TYPE",
            offset_of!(VAEncSliceParameterBufferHEVC, slice_type),
        ),
        d(
            "OFF_SLICE_HEVC_L0",
            offset_of!(VAEncSliceParameterBufferHEVC, ref_pic_list0),
        ),
        d(
            "OFF_SLICE_HEVC_L1",
            offset_of!(VAEncSliceParameterBufferHEVC, ref_pic_list1),
        ),
        d(
            "OFF_SEQ_H264_WMBS",
            offset_of!(VAEncSequenceParameterBufferH264, picture_width_in_mbs),
        ),
        d(
            "OFF_SEQ_HEVC_W",
            offset_of!(VAEncSequenceParameterBufferHEVC, pic_width_in_luma_samples),
        ),
        d(
            "OFF_SEQ_HEVC_FIELDS",
            offset_of!(VAEncSequenceParameterBufferHEVC, seq_fields),
        ),
        d("S_SEQ_CHROMA", shift(seq_fields::chroma_format_idc)),
        d("S_SEQ_LUMA_DEPTH", shift(seq_fields::bit_depth_luma_minus8)),
        d(
            "S_SEQ_CHROMA_DEPTH",
            shift(seq_fields::bit_depth_chroma_minus8),
        ),
        d("Y410", VA_FOURCC_Y410 as usize),
        d("OFF_IMG_BUF", offset_of!(VAImage, buf)),
        d("OFF_IMG_W", offset_of!(VAImage, width)),
        d("OFF_IMG_DATA_SIZE", offset_of!(VAImage, data_size)),
        d("OFF_IMG_PLANES", offset_of!(VAImage, num_planes)),
        d("OFF_IMG_PITCHES", offset_of!(VAImage, pitches)),
        d("OFF_IMG_OFFSETS", offset_of!(VAImage, offsets)),
        d(
            "OFF_PIPE_REGION",
            offset_of!(VAProcPipelineParameterBuffer, surface_region),
        ),
        d(
            "OFF_PIPE_OUT_REGION",
            offset_of!(VAProcPipelineParameterBuffer, output_region),
        ),
        d(
            "OFF_PIPE_IN_STD",
            offset_of!(VAProcPipelineParameterBuffer, surface_color_standard),
        ),
        d(
            "OFF_PIPE_FILTER",
            offset_of!(VAProcPipelineParameterBuffer, filter_flags),
        ),
        d(
            "OFF_PIPE_IN_RANGE",
            offset_of!(VAProcPipelineParameterBuffer, input_color_properties)
                + offset_of!(VAProcColorProperties, color_range),
        ),
        d("SZ_DRM_DESC", size_of::<VADRMPRIMESurfaceDescriptor>()),
        d(
            "OFF_DRM_NUM_LAYERS",
            offset_of!(VADRMPRIMESurfaceDescriptor, num_layers),
        ),
        d(
            "OFF_DRM_LAYERS",
            offset_of!(VADRMPRIMESurfaceDescriptor, layers),
        ),
        d("RGBX", VA_FOURCC_RGBX as usize),
        d(
            "OFF_PIPE_OUT_STD",
            offset_of!(VAProcPipelineParameterBuffer, output_color_standard),
        ),
        d(
            "OFF_PIPE_OUT_RANGE",
            offset_of!(VAProcPipelineParameterBuffer, output_color_properties)
                + offset_of!(VAProcColorProperties, color_range),
        ),
    ]
}

/// Builds a C stand-in library once per test run; returns its path.
pub(crate) fn build_fake(name: &str, source: &str, defines: &[String]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("polter-gpu-fakes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let c = dir.join(format!("{name}.c"));
    let so = dir.join(format!("lib{name}.so"));
    std::fs::write(&c, source).expect("write C source");
    let status = std::process::Command::new("cc")
        .args([
            "-shared",
            "-fPIC",
            "-O1",
            "-g",
            "-Wall",
            "-Werror",
            "-Wno-unused-function",
            "-o",
        ])
        .arg(&so)
        .arg(&c)
        .args(defines)
        .arg("-lpthread")
        .status()
        .expect("run cc");
    assert!(status.success(), "building {name} failed");
    so
}

/// Calls into the stand-in's control functions.
pub(crate) struct FakeVa {
    lib: Library,
    path: PathBuf,
}

type FnSpec = unsafe extern "C" fn(*const std::ffi::c_char);
type FnFail = unsafe extern "C" fn(*const std::ffi::c_char, std::ffi::c_int);
type FnText = unsafe extern "C" fn() -> *const std::ffi::c_char;
type FnCount = unsafe extern "C" fn() -> std::ffi::c_int;
type FnVoid = unsafe extern "C" fn();

fn cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap()
}

fn text(lib: &Library, f: &str) -> String {
    // SAFETY: the stand-in's text functions return static NUL-terminated buffers.
    unsafe {
        let f: FnText = lib.function(f).unwrap();
        std::ffi::CStr::from_ptr(f()).to_string_lossy().into_owned()
    }
}

impl FakeVa {
    pub(crate) fn get() -> (MutexGuard<'static, ()>, FakeVa) {
        static SERIAL: Mutex<()> = Mutex::new(());
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let path = PATH
            .get_or_init(|| build_fake("va-fake", FAKE_VA_C, &layout_defines()))
            .clone();
        let lib = Library::open(path.to_str().unwrap()).unwrap();
        (guard, FakeVa { lib, path })
    }

    pub(crate) fn reset(&self, spec: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_va_reset").unwrap()(cstr(spec).as_ptr()) }
    }

    /// Changes settings of the stand-in (keys as in [`Self::reset`]) without resetting it.
    pub(crate) fn config(&self, spec: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_va_config").unwrap()(cstr(spec).as_ptr()) }
    }

    /// A counter or a value of the last video-processing picture: `imports`, `import_fds`
    /// (open descriptors of imported surfaces), `image_maps`, `put_images`, `import_vpp`
    /// (pictures converted from imported surfaces), `src_w`, `src_h`, `out_w`, `out_h`,
    /// `filter`, `src_fourcc`, `src_imported`, `out_range`.
    pub(crate) fn stat(&self, name: &str) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe {
            self.lib
                .function::<unsafe extern "C" fn(*const std::ffi::c_char) -> std::ffi::c_int>(
                    "fake_va_stat",
                )
                .unwrap()(cstr(name).as_ptr())
        }
    }

    fn fail(&self, f: &str, nth: i32) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnFail>("fake_va_fail").unwrap()(cstr(f).as_ptr(), nth) }
    }

    fn hang(&self, f: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_va_hang").unwrap()(cstr(f).as_ptr()) }
    }

    fn release_hang(&self) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnVoid>("fake_va_release_hang").unwrap()() }
    }

    fn log(&self) -> String {
        text(&self.lib, "fake_va_log")
    }

    pub(crate) fn errors(&self) -> String {
        text(&self.lib, "fake_va_errors")
    }

    pub(crate) fn live(&self) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnCount>("fake_va_live").unwrap()() }
    }

    /// The last rate-control parameters the backend sent.
    fn last_rate_control(&self) -> VAMisc<VAEncMiscParameterRateControl> {
        // SAFETY: the stand-in keeps a copy of exactly this struct, as this code sent it.
        unsafe {
            let f = self
                .lib
                .function::<unsafe extern "C" fn() -> *const u8>("fake_va_last_rc")
                .unwrap();
            std::ptr::read_unaligned(f().cast())
        }
    }

    /// A system with this library as libva and libva-drm and `nodes` stand-in render nodes.
    pub(crate) fn system(&self, nodes: usize) -> VaSystem {
        let dir = self.path.parent().unwrap().join("dri");
        std::fs::create_dir_all(&dir).unwrap();
        let nodes = (0..nodes)
            .map(|i| {
                let p = dir.join(format!("renderD{}", 128 + i));
                std::fs::write(&p, b"").unwrap();
                (p, Some(0x8086))
            })
            .collect();
        VaSystem {
            libva: self.path.to_str().unwrap().into(),
            libva_drm: self.path.to_str().unwrap().into(),
            nodes,
        }
    }
}

fn params(codec: Codec, profile: ProfileLevel, width: u32, height: u32) -> OpenParams {
    OpenParams {
        width,
        height,
        codec,
        fps: 30,
        bitrate_bps: 4_000_000,
        profile,
        full_range: false,
        chroma444: false,
        max_qp: None,
    }
}

fn high() -> ProfileLevel {
    ProfileLevel::H264(H264Profile::High, H264Level::L4_0)
}

/// A frame with a gradient so the conversion has something to do.
pub(crate) fn frame(width: usize, height: usize) -> PixelBuffer {
    let stride = width * 4 + 64;
    let mut bytes = vec![0u8; stride * height];
    for y in 0..height {
        for x in 0..width {
            let at = y * stride + x * 4;
            bytes[at] = (x * 255 / width.max(1)) as u8;
            bytes[at + 1] = (y * 255 / height.max(1)) as u8;
            bytes[at + 2] = 128;
        }
    }
    PixelBuffer::from_bgrx(width, height, stride, Arc::new(bytes))
}

/// Encodes `count` frames, forcing an IDR at the indices in `idr`, changing the bitrate and
/// rate halfway. Returns the units.
fn run(
    enc: &mut dyn EncoderBackend,
    count: usize,
    idr: &[usize],
    width: usize,
    height: usize,
) -> Result<Vec<EncodedUnit>, BackendError> {
    let f = frame(width, height);
    let mut units = Vec::new();
    for i in 0..count {
        if i == count / 2 {
            enc.set_bitrate(2_000_000)?;
            enc.set_fps(60)?;
        }
        let mut unit = EncodedUnit::default();
        assert!(enc.encode(&f, idr.contains(&i), &mut unit)?);
        units.push(unit);
    }
    Ok(units)
}

fn nal_types(codec: Codec, unit: &EncodedUnit) -> Vec<u8> {
    gpu::nal_units(codec, &unit.data)
        .iter()
        .map(|n| n.0)
        .collect()
}

fn write_stream(name: &str, units: &[EncodedUnit]) -> PathBuf {
    let p = std::env::temp_dir().join(format!("polter-gpu-{}-{name}", std::process::id()));
    let all: Vec<u8> = units.iter().flat_map(|u| u.data.iter().copied()).collect();
    std::fs::write(&p, all).unwrap();
    p
}

/// FFmpeg's header parser on an elementary stream: its trace, or None without ffmpeg.
pub(crate) fn trace_headers(path: &Path, format: &str) -> Option<String> {
    let out = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "trace", "-f", format, "-i"])
        .arg(path)
        .args(["-c", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"])
        .output()
        .ok()?;
    // Only the header parser's lines: the decoder also runs and complains about the stand-in
    // slice data, which is not a real picture.
    let text = String::from_utf8_lossy(&out.stderr);
    Some(
        text.lines()
            .filter(|l| l.starts_with("[trace_headers"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// The value FFmpeg's trace gives a syntax element (the first one in the trace). Lines look
/// like `[trace_headers @ 0x..] 8           profile_idc          01000010 = 66`.
pub(crate) fn traced(trace: &str, element: &str) -> Option<i64> {
    trace.lines().find_map(|l| {
        let (_, rest) = l.split_once("] ")?;
        let mut words = rest.split_whitespace();
        words.next()?.parse::<u64>().ok()?;
        if words.next()? != element {
            return None;
        }
        l.rsplit('=').next()?.trim().parse().ok()
    })
}

#[test]
fn probe_finds_codecs_and_nothing_stays_open() {
    let (_g, fake) = FakeVa::get();
    fake.reset("maxw=4096;maxh=2304");
    let caps = probe_system(&fake.system(2)).unwrap();
    assert!(caps.h264 && caps.hevc);
    assert_eq!((caps.max_width, caps.max_height), (4096, 2304));
    assert_eq!(fake.live(), 0, "{}", fake.log());
    assert_eq!(fake.errors(), "");
    // Only constant-QP: not usable, and HEVC absent.
    fake.reset("rc=16;profiles=7");
    assert!(probe_system(&fake.system(1)).is_err());
    fake.reset("profiles=7");
    let caps = probe_system(&fake.system(1)).unwrap();
    assert!(caps.h264 && !caps.hevc);
    // No node at all, and a library that is not there.
    let mut sys = fake.system(1);
    sys.nodes.clear();
    assert!(probe_system(&sys)
        .unwrap_err()
        .contains("no GPU render node"));
    let mut sys = fake.system(1);
    sys.libva = "/nonexistent/libva.so.2".into();
    assert!(probe_system(&sys).unwrap_err().contains("not installed"));
    assert_eq!(fake.live(), 0);
}

#[test]
fn probe_of_a_hung_driver_times_out() {
    let (_g, fake) = FakeVa::get();
    fake.reset("");
    fake.hang("vaInitialize");
    let sys = fake.system(1);
    let start = std::time::Instant::now();
    let r = gpu::probe_with_timeout("VA-API", std::time::Duration::from_millis(300), move || {
        probe_system(&sys)
    });
    assert!(r.unwrap_err().contains("did not answer"));
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    // Let the parked probe finish so it frees what it opened.
    fake.release_hang();
    for _ in 0..200 {
        if fake.live() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fake.live(), 0);
}

fn check_session(
    fake: &FakeVa,
    spec: &str,
    codec: Codec,
    profile: ProfileLevel,
) -> Vec<EncodedUnit> {
    fake.reset(spec);
    let (w, h) = (1278, 718); // odd-ish sizes: cropped to even, padded to the block size
    let mut enc = VaEncoder::open(&fake.system(2), &params(codec, profile, w + 1, h + 1)).unwrap();
    assert!(enc.name().starts_with("VA-API ("), "{}", enc.name());
    let units = run(&mut enc, 8, &[5], w as usize, h as usize).unwrap();
    drop(enc);
    assert_eq!(fake.errors(), "", "{spec}");
    assert_eq!(fake.live(), 0, "{spec}: leaked objects\n{}", fake.log());
    let keys: Vec<bool> = units.iter().map(|u| u.key_frame).collect();
    assert_eq!(
        keys,
        [true, false, false, false, false, true, false, false],
        "{spec}"
    );
    let (sps, idr_type) = match codec {
        Codec::H264 => (vec![7, 8], 5),
        Codec::Hevc => (vec![32, 33, 34], 19),
    };
    for (i, u) in units.iter().enumerate() {
        let types = nal_types(codec, u);
        if u.key_frame {
            assert!(
                sps.iter().all(|t| types.contains(t)),
                "{spec}: unit {i} has {types:?}"
            );
            assert_eq!(types.last(), Some(&idr_type));
        } else {
            assert!(
                !types.iter().any(|t| sps.contains(t)),
                "{spec}: unit {i} has {types:?}"
            );
        }
    }
    units
}

#[test]
fn h264_session_on_intel() {
    let (_g, fake) = FakeVa::get();
    let units = check_session(&fake, "", Codec::H264, high());
    let log = fake.log();
    // Low-power entrypoint first, GPU conversion, per frame: process, encode, wait, read.
    assert!(
        log.contains("vaCreateConfig#1\nvaCreateSurfaces#1\nvaCreateContext#1\nvaCreateBuffer#1\n"),
        "{log}"
    );
    let frame_calls: Vec<&str> = log
        .lines()
        .filter(|l| {
            l.starts_with("vaBeginPicture")
                || l.starts_with("vaSyncSurface")
                || l.starts_with("vaMapBuffer#")
                || l.starts_with("vaEndPicture")
        })
        .take(5)
        .collect();
    assert_eq!(
        frame_calls,
        [
            "vaMapBuffer#1",
            "vaBeginPicture#1",
            "vaEndPicture#1",
            "vaBeginPicture#2",
            "vaEndPicture#2"
        ]
    );
    assert!(
        log.ends_with("vaTerminate#2\n") || log.contains("vaTerminate"),
        "{log}"
    );

    // FFmpeg parses the headers this backend wrote.
    let path = write_stream("va.h264", &units);
    if let Some(trace) = trace_headers(&path, "h264") {
        assert_eq!(traced(&trace, "profile_idc"), Some(100), "{trace}");
        assert_eq!(traced(&trace, "level_idc"), Some(40));
        assert_eq!(traced(&trace, "constraint_set4_flag"), Some(1));
        assert_eq!(traced(&trace, "video_full_range_flag"), Some(0));
        assert_eq!(traced(&trace, "colour_primaries"), Some(1));
        assert_eq!(traced(&trace, "matrix_coefficients"), Some(1));
        assert_eq!(traced(&trace, "max_dec_frame_buffering"), Some(1));
        assert_eq!(traced(&trace, "max_num_reorder_frames"), Some(0));
        assert_eq!(traced(&trace, "pic_width_in_mbs_minus1"), Some(79));
        assert_eq!(traced(&trace, "frame_crop_right_offset"), Some(1));
        assert_eq!(traced(&trace, "frame_crop_bottom_offset"), Some(1));
        assert_eq!(traced(&trace, "transform_8x8_mode_flag"), Some(1));
        assert_eq!(traced(&trace, "slice_type"), Some(7));
        assert!(trace.contains("Slice Header"), "{trace}");
        assert!(
            !trace.contains("Failed to read") && !trace.contains("Invalid"),
            "{trace}"
        );
    } else {
        eprintln!("ffmpeg not found: header parse skipped");
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn h264_baseline_and_main_streams() {
    let (_g, fake) = FakeVa::get();
    for (profile, idc) in [(H264Profile::Baseline, 66), (H264Profile::Main, 77)] {
        let units = check_session(
            &fake,
            "eps=6;vpp=0;derive=0",
            Codec::H264,
            ProfileLevel::H264(profile, H264Level::L3_1),
        );
        let path = write_stream("va-b.h264", &units);
        if let Some(trace) = trace_headers(&path, "h264") {
            assert_eq!(traced(&trace, "profile_idc"), Some(idc), "{trace}");
            assert_eq!(traced(&trace, "level_idc"), Some(31));
            assert_eq!(
                traced(&trace, "entropy_coding_mode_flag"),
                Some(i64::from(idc != 66))
            );
            assert!(!trace.contains("Failed to read"), "{trace}");
        }
        let _ = std::fs::remove_file(path);
    }
    // Constrained Baseline from a driver that only lists Main and High.
    let units = check_session(
        &fake,
        "profiles=6,7",
        Codec::H264,
        ProfileLevel::H264(H264Profile::Baseline, H264Level::Auto),
    );
    assert_eq!(units[0].data[5], 66);
}

#[test]
fn hevc_session_low_power_with_driver_block_sizes() {
    let (_g, fake) = FakeVa::get();
    // 64x64 CTU, 8x8 minimum CU, transforms 4..32, depth 2; SAO required, AMP optional;
    // P pictures only as B with equal lists.
    // Two bits each from bit 0: max CTU 64, min CTU 8, min CB 8, max TB 32, min TB 4, then
    // max inter depth 2 (bits 10..12) and max intra depth 2 (bits 14..16).
    let blocks = 3 | (3 << 6) | (2 << 10) | (2 << 14);
    let features = (2 << 6) | (1 << 4) | (1 << 22);
    let spec = format!("profiles=17;eps=8;features={features};blocks={blocks};pred=5");
    let units = check_session(&fake, &spec, Codec::Hevc, ProfileLevel::HevcMainAuto);
    let path = write_stream("va.hevc", &units);
    if let Some(trace) = trace_headers(&path, "hevc") {
        assert_eq!(traced(&trace, "general_profile_idc"), Some(1), "{trace}");
        assert_eq!(traced(&trace, "general_level_idc"), Some(93));
        assert_eq!(traced(&trace, "pic_width_in_luma_samples"), Some(1280));
        assert_eq!(traced(&trace, "conf_win_right_offset"), Some(1));
        assert_eq!(
            traced(&trace, "log2_diff_max_min_luma_coding_block_size"),
            Some(3)
        );
        assert_eq!(
            traced(&trace, "sample_adaptive_offset_enabled_flag"),
            Some(1)
        );
        assert_eq!(traced(&trace, "amp_enabled_flag"), Some(0));
        assert_eq!(traced(&trace, "colour_primaries"), Some(1));
        assert_eq!(traced(&trace, "video_full_range_flag"), Some(0));
        assert_eq!(traced(&trace, "sps_max_num_reorder_pics[0]"), Some(0));
        assert!(trace.contains("slice_sao_luma_flag"), "{trace}");
        assert!(
            trace.contains("mvd_l1_zero_flag"),
            "GPB slices are B: {trace}"
        );
        assert!(
            !trace.contains("Failed to read") && !trace.contains("Invalid"),
            "{trace}"
        );
    } else {
        eprintln!("ffmpeg not found: header parse skipped");
    }
    let _ = std::fs::remove_file(path);
    // Plain P slices with default tools on the normal entrypoint.
    let units = check_session(
        &fake,
        "profiles=17;eps=6",
        Codec::Hevc,
        ProfileLevel::HevcMainAuto,
    );
    let path = write_stream("va2.hevc", &units);
    if let Some(trace) = trace_headers(&path, "hevc") {
        assert!(!trace.contains("mvd_l1_zero_flag"), "{trace}");
        assert_eq!(traced(&trace, "cu_qp_delta_enabled_flag"), Some(1));
        assert!(!trace.contains("Failed to read"), "{trace}");
    }
    let _ = std::fs::remove_file(path);
    // A required tool this encoder does not write leaves HEVC to others.
    fake.reset("profiles=17;features=2");
    assert!(probe_system(&fake.system(1)).is_err());
}

#[test]
fn driver_written_parameter_sets() {
    let (_g, fake) = FakeVa::get();
    // No packed headers: the driver's own SPS/PPS on the first IDR are reused on later ones.
    let units = check_session(&fake, "packed=0;emit_ps=1", Codec::H264, high());
    assert_eq!(nal_types(Codec::H264, &units[5]), [7, 8, 5]);
    assert_eq!(units[5].data[..17], units[0].data[..17]);
    // A driver that never writes them cannot keep the contract: encode fails.
    fake.reset("packed=0;emit_ps=0");
    let mut enc = VaEncoder::open(&fake.system(1), &params(Codec::H264, high(), 640, 480)).unwrap();
    let mut unit = EncodedUnit::default();
    assert!(matches!(
        enc.encode(&frame(640, 480), false, &mut unit),
        Err(BackendError::Failed(_))
    ));
    drop(enc);
    assert_eq!(fake.live(), 0);
    assert_eq!(fake.errors(), "");
}

#[test]
fn several_gpus_and_sizes() {
    let (_g, fake) = FakeVa::get();
    // Too large for every node.
    fake.reset("maxw=1920;maxh=1088");
    let r = VaEncoder::open(&fake.system(2), &params(Codec::H264, high(), 3840, 2160));
    assert!(r.is_err());
    // The first node fails to initialize: the second one is used.
    fake.reset("");
    fake.fail("vaInitialize", 1);
    let enc = VaEncoder::open(&fake.system(2), &params(Codec::H264, high(), 640, 480)).unwrap();
    drop(enc);
    assert_eq!(fake.live(), 0);
    assert_eq!(fake.errors(), "");
    // Frames of another size than opened are scaled, not refused.
    fake.reset("vpp=0");
    let mut enc = VaEncoder::open(&fake.system(1), &params(Codec::H264, high(), 640, 480)).unwrap();
    let mut unit = EncodedUnit::default();
    assert!(enc.encode(&frame(800, 600), false, &mut unit).unwrap());
    assert!(enc.encode(&frame(320, 200), false, &mut unit).unwrap());
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0);
}

#[test]
fn video_processor_failure_falls_back_to_cpu_upload() {
    let (_g, fake) = FakeVa::get();
    check_session(&fake, "vpp_fails=1", Codec::H264, high());
    assert!(fake.log().contains("vaDeriveImage"));
    // The processor fails while running (the third picture is the second frame's colour
    // conversion): the CPU path takes over without an error.
    fake.reset("");
    fake.fail("vaEndPicture", 3);
    let mut enc = VaEncoder::open(&fake.system(1), &params(Codec::H264, high(), 640, 480)).unwrap();
    let units = run(&mut enc, 3, &[], 640, 480).unwrap();
    assert_eq!(units.len(), 3);
    drop(enc);
    assert_eq!(fake.live(), 0);
}

#[test]
fn full_range_and_qp_cap() {
    let (_g, fake) = FakeVa::get();
    for spec in ["full=1", "full=1;vpp=0"] {
        fake.reset(spec);
        let mut p = params(Codec::H264, high(), 640, 480);
        p.full_range = true;
        p.max_qp = Some(44);
        let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
        assert!(enc.full_range());
        let f = frame(640, 480);
        let mut units = Vec::new();
        let mut encode = |enc: &mut VaEncoder, idr: bool| {
            let mut unit = EncodedUnit::default();
            assert!(enc.encode(&f, idr, &mut unit).unwrap());
            units.push(unit);
        };
        encode(&mut enc, true);
        assert_eq!(fake.last_rate_control().param.max_qp, 44, "{spec}");
        enc.set_max_qp(None).unwrap();
        encode(&mut enc, false);
        assert_eq!(fake.last_rate_control().param.max_qp, 0, "{spec}");
        enc.set_max_qp(Some(30)).unwrap();
        encode(&mut enc, false);
        assert_eq!(fake.last_rate_control().param.max_qp, 30, "{spec}");
        drop(enc);
        assert_eq!(fake.errors(), "", "{spec}");
        assert_eq!(fake.live(), 0);
        let path = write_stream("va_full.h264", &units);
        if let Some(trace) = trace_headers(&path, "h264") {
            assert_eq!(traced(&trace, "video_full_range_flag"), Some(1), "{trace}");
            assert_eq!(traced(&trace, "matrix_coefficients"), Some(1));
        }
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn hevc_444_10_bit_where_the_driver_lists_it() {
    let (_g, fake) = FakeVa::get();
    for spec in [
        "profiles=27,17",
        "profiles=27;derive=0",
        "profiles=27;eps=6;pred=5",
    ] {
        fake.reset(spec);
        let mut p = params(Codec::Hevc, ProfileLevel::HevcMainAuto, 1279, 719);
        p.chroma444 = true;
        let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
        assert!(enc.chroma444() && !enc.full_range(), "{spec}");
        let units = run(&mut enc, 6, &[3], 1278, 718).unwrap();
        assert!(encodes_chroma444(&mut enc), "{spec}");
        drop(enc);
        assert_eq!(fake.errors(), "", "{spec}");
        assert_eq!(fake.live(), 0, "{spec}: leaked objects\n{}", fake.log());
        // The CPU converts: no video processor for 4:4:4.
        assert!(!fake.log().contains("vaCreateSurfaces#2"), "{spec}");
        let keys: Vec<bool> = units.iter().map(|u| u.key_frame).collect();
        assert_eq!(keys, [true, false, false, true, false, false]);
        // The SPS this backend wrote reads back as 10-bit 4:4:4, video range.
        let sps = gpu::nal_units(Codec::Hevc, &units[0].data)
            .into_iter()
            .find(|n| n.0 == 33)
            .map(|(_, begin, end)| units[0].data[begin + 4..end].to_vec())
            .unwrap();
        assert_eq!(
            crate::colour::hevc_sps_format(&sps),
            Some(crate::colour::StreamFormat::new(10, 3, Some(false)))
        );
        let path = write_stream("va444.hevc", &units);
        if let Some(trace) = trace_headers(&path, "hevc") {
            assert_eq!(traced(&trace, "general_profile_idc"), Some(4), "{trace}");
            assert_eq!(
                traced(&trace, "general_profile_compatibility_flag[4]"),
                Some(1)
            );
            assert_eq!(traced(&trace, "general_max_12bit_constraint_flag"), Some(1));
            assert_eq!(traced(&trace, "general_max_10bit_constraint_flag"), Some(1));
            assert_eq!(traced(&trace, "general_max_8bit_constraint_flag"), Some(0));
            assert_eq!(
                traced(&trace, "general_max_420chroma_constraint_flag"),
                Some(0)
            );
            assert_eq!(
                traced(&trace, "general_lower_bit_rate_constraint_flag"),
                Some(1)
            );
            assert_eq!(traced(&trace, "chroma_format_idc"), Some(3));
            assert_eq!(traced(&trace, "separate_colour_plane_flag"), Some(0));
            assert_eq!(traced(&trace, "bit_depth_luma_minus8"), Some(2));
            assert_eq!(traced(&trace, "bit_depth_chroma_minus8"), Some(2));
            assert_eq!(traced(&trace, "pic_width_in_luma_samples"), Some(1280));
            assert_eq!(traced(&trace, "conf_win_right_offset"), Some(1));
            assert_eq!(traced(&trace, "video_full_range_flag"), Some(0));
            assert_eq!(traced(&trace, "matrix_coefficients"), Some(1));
            assert!(trace.contains("Slice Segment Header"), "{trace}");
            assert!(
                !trace.contains("Failed to read") && !trace.contains("Invalid"),
                "{trace}"
            );
        } else {
            eprintln!("ffmpeg not found: header parse skipped");
        }
        let _ = std::fs::remove_file(path);
    }
    // A driver without Main 4:4:4 10 encodes Main 4:2:0, and the probe says no.
    fake.reset("profiles=17");
    let mut p = params(Codec::Hevc, ProfileLevel::HevcMainAuto, 640, 360);
    p.chroma444 = true;
    let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
    assert!(!enc.chroma444());
    assert!(!encodes_chroma444(&mut enc));
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0);
    // Nor is it used when not asked for, even where the driver has it.
    fake.reset("profiles=27,17");
    let enc = VaEncoder::open(
        &fake.system(1),
        &params(Codec::Hevc, ProfileLevel::HevcMainAuto, 640, 360),
    )
    .unwrap();
    assert!(!enc.chroma444());
    drop(enc);
    assert_eq!(fake.errors(), "");
}

/// Fails every call of a full session in turn: the backend must return an error (or carry on
/// where a fallback exists), never crash, and free everything.
#[test]
fn every_failing_call_is_survived_without_leaks() {
    let (_g, fake) = FakeVa::get();
    for spec in [
        "",
        "vpp=0;derive=0",
        "profiles=17;eps=8;pred=4",
        "profiles=27;derive=0",
    ] {
        let codec = if spec.contains("17") || spec.contains("27") {
            Codec::Hevc
        } else {
            Codec::H264
        };
        fake.reset(spec);
        let session = |fake: &FakeVa| -> Result<(), BackendError> {
            let mut p = params(codec, high(), 320, 240);
            p.chroma444 = spec.contains("27");
            let mut enc = VaEncoder::open(&fake.system(1), &p)?;
            let r = run(&mut enc, 4, &[2], 320, 240);
            drop(enc);
            let _ = fake;
            r.map(|_| ())
        };
        session(&fake).unwrap();
        let calls: Vec<(String, i32)> = fake
            .log()
            .lines()
            .filter_map(|l| {
                let (f, n) = l.split_once('#')?;
                Some((f.to_string(), n.parse().ok()?))
            })
            .collect();
        assert!(calls.len() > 40, "{spec}: {} calls", calls.len());
        for (f, n) in calls {
            fake.reset(spec);
            fake.fail(&f, n);
            let r = session(&fake);
            assert_eq!(
                fake.live(),
                0,
                "{spec}: failing {f}#{n} leaked\n{}",
                fake.log()
            );
            assert_eq!(fake.errors(), "", "{spec}: failing {f}#{n}: {r:?}");
        }
    }
}

const MOD_4_TILED: u64 = 0x0100_0000_0000_0009;
const MOD_Y_TILED: u64 = 0x0100_0000_0000_0002;

/// Clears the process-wide DMA-BUF failures when made and when dropped (made after the
/// stand-ins' guards, so dropped before them).
struct CleanFailures;

impl CleanFailures {
    fn new() -> CleanFailures {
        dmabuf::clear_failures();
        CleanFailures
    }
}

impl Drop for CleanFailures {
    fn drop(&mut self) {
        dmabuf::clear_failures();
    }
}

/// A DMA-BUF picture in a new buffer of the stand-in GBM, and its route.
fn gpu_frame(
    gbm: &Arc<GbmDevice>,
    (width, height): (u32, u32),
    fourcc: u32,
    modifier: u64,
    device: Option<u64>,
) -> (PixelBuffer, Arc<Route>) {
    let buffer = gbm.allocate(width, height, fourcc, &[modifier]).unwrap();
    assert_eq!(buffer.modifier, modifier);
    let planes = buffer.export().unwrap();
    let route = Route::new();
    let frame = DmaBufFrame {
        width,
        height,
        fourcc,
        modifier,
        planes,
        device,
        route: Arc::clone(&route),
        hold: Some(Box::new(buffer)),
    };
    (PixelBuffer::from_dmabuf(Arc::new(frame)), route)
}

/// Checks that nothing of the session or the probe is left in either stand-in.
fn all_freed(fake: &FakeVa, gbm: &FakeGbm, what: &str) {
    assert_eq!(fake.errors(), "", "{what}");
    assert_eq!(fake.live(), 0, "{what}: leaked objects\n{}", fake.log());
    assert_eq!(
        fake.stat("import_fds"),
        0,
        "{what}: imported buffers left open"
    );
    assert_eq!(gbm.live(), 0, "{what}: {}", gbm.log());
}

#[test]
fn dmabuf_probe_keeps_the_layouts_that_import() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    // GBM cannot make X tiling; the driver refuses Y tiling.
    gbm.reset(&format!("mods={MOD_4_TILED:#x},{MOD_Y_TILED:#x},0"));
    fake.reset(&format!("reject_mods={MOD_Y_TILED:#x}"));
    let sys = fake.system(2);
    let caps = import_caps_with(&sys, gbm.library()).unwrap();
    assert_eq!(caps.node, sys.nodes[0].0);
    assert_eq!(Some(caps.device), dmabuf::device_of(&sys.nodes[0].0));
    assert_eq!(
        caps.formats,
        [
            (DRM_FORMAT_XRGB8888, vec![MOD_4_TILED, 0]),
            (DRM_FORMAT_XBGR8888, vec![MOD_4_TILED, 0])
        ]
    );
    assert!(!caps.only_gpu, "two render nodes");
    assert_eq!(fake.stat("imports"), 4);
    assert_eq!(fake.stat("import_vpp"), 4);
    all_freed(&fake, &gbm, "probe");

    // One node, not Intel: linear buffers only.
    fake.reset("");
    let mut sys = fake.system(1);
    sys.nodes[0].1 = Some(0x1002);
    let caps = import_caps_with(&sys, gbm.library()).unwrap();
    assert!(caps.only_gpu);
    assert_eq!(
        caps.formats,
        [
            (DRM_FORMAT_XRGB8888, vec![0]),
            (DRM_FORMAT_XBGR8888, vec![0])
        ]
    );
    all_freed(&fake, &gbm, "linear probe");

    // Nothing to offer: no video processor, every layout refused, conversions that fail,
    // no GBM.
    for (va, gbm_spec, why) in [
        ("vpp=0", "", "video processor"),
        ("vpp_fails=1", "", "vaCreateContext"),
        (
            &format!("reject_mods={MOD_4_TILED:#x},{MOD_Y_TILED:#x},0") as &str,
            "",
            "imports no",
        ),
        ("import_vpp_fails=1", "", "imports no"),
        ("", "fail_device=1", "gbm_create_device"),
    ] {
        fake.reset(va);
        gbm.reset(&format!(
            "mods={MOD_4_TILED:#x},{MOD_Y_TILED:#x},0;{gbm_spec}"
        ));
        let e = import_caps_with(&fake.system(1), gbm.library()).unwrap_err();
        assert!(e.contains(why), "{va}: {e}");
        all_freed(&fake, &gbm, va);
    }
}

#[test]
fn dmabuf_pictures_are_imported_converted_and_scaled_on_the_gpu() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    gbm.reset(&format!("mods={MOD_4_TILED:#x},0"));
    for (full, fourcc, size) in [
        (false, DRM_FORMAT_XRGB8888, (1280, 720)),
        (true, DRM_FORMAT_XBGR8888, (1280, 720)),
        (false, DRM_FORMAT_XRGB8888, (640, 360)),
    ] {
        let what = format!("full {full}, {fourcc:08x}, {size:?}");
        fake.reset(if full { "full=1" } else { "" });
        let dev = gbm.device();
        let (full_size, route) = gpu_frame(&dev, (1280, 720), fourcc, MOD_4_TILED, None);
        // The size ladder: the encoder scales the picture to the session size.
        let picture = full_size.sized(size.0 as usize, size.1 as usize);
        drop(full_size);
        let mut p = params(Codec::H264, high(), size.0, size.1);
        p.full_range = full;
        let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
        assert!(enc.takes_gpu_picture(&picture), "{what}");
        let mut units = Vec::new();
        for i in 0..4 {
            let mut unit = EncodedUnit::default();
            assert!(enc.encode(&picture, i == 2, &mut unit).unwrap(), "{what}");
            units.push(unit);
        }
        let keys: Vec<bool> = units.iter().map(|u| u.key_frame).collect();
        assert_eq!(keys, [true, false, true, false], "{what}");
        assert_eq!(
            fake.stat("imports"),
            1,
            "{what}: the same buffer imports once"
        );
        assert_eq!(fake.stat("import_vpp"), 4, "{what}");
        // No copy through the CPU.
        assert_eq!(fake.stat("image_maps"), 0, "{what}");
        assert_eq!(fake.stat("put_images"), 0, "{what}");
        let scaled = size != (1280, 720);
        assert_eq!(
            [fake.stat("src_w"), fake.stat("src_h")],
            [1280, 720],
            "{what}"
        );
        assert_eq!(
            [fake.stat("out_w"), fake.stat("out_h")],
            [size.0 as i32, size.1 as i32],
            "{what}"
        );
        assert_eq!(
            fake.stat("filter"),
            if scaled { 0x200 } else { 0 },
            "{what}"
        );
        let va_fourcc = if fourcc == DRM_FORMAT_XRGB8888 {
            VA_FOURCC_BGRX
        } else {
            VA_FOURCC_RGBX
        };
        assert_eq!(fake.stat("src_fourcc") as u32, va_fourcc, "{what}");
        assert_eq!(fake.stat("src_imported"), 1);
        assert_eq!(fake.stat("out_range"), if full { 2 } else { 1 }, "{what}");
        assert!(!route.refused(), "{what}: {:?}", route.reason());
        assert_eq!(fake.stat("import_fds"), 1);
        drop(enc);
        drop((picture, dev));
        all_freed(&fake, &gbm, &what);
        let path = write_stream("va-dmabuf.h264", &units);
        if let Some(trace) = trace_headers(&path, "h264") {
            assert_eq!(
                traced(&trace, "video_full_range_flag"),
                Some(i64::from(full)),
                "{trace}"
            );
        }
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn imported_buffers_are_kept_for_a_capture_cycling_through_them() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    gbm.reset("mods=0");
    fake.reset("");
    let dev = gbm.device();
    let pictures: Vec<PixelBuffer> = (0..9)
        .map(|_| gpu_frame(&dev, (320, 240), DRM_FORMAT_XRGB8888, 0, None).0)
        .collect();
    let mut enc = VaEncoder::open(&fake.system(1), &params(Codec::H264, high(), 320, 240)).unwrap();
    let mut unit = EncodedUnit::default();
    for _ in 0..3 {
        for p in &pictures[..8] {
            assert!(enc.encode(p, false, &mut unit).unwrap());
        }
    }
    assert_eq!(fake.stat("imports"), 8);
    // A ninth buffer pushes out the least recently used one.
    assert!(enc.encode(&pictures[8], false, &mut unit).unwrap());
    assert!(enc.encode(&pictures[1], false, &mut unit).unwrap());
    assert_eq!(fake.stat("imports"), 9);
    assert_eq!(fake.stat("import_fds"), 8);
    assert!(enc.encode(&pictures[0], false, &mut unit).unwrap());
    assert_eq!(fake.stat("imports"), 10);
    assert_eq!(fake.stat("import_fds"), 8);
    drop(enc);
    drop((pictures, dev));
    all_freed(&fake, &gbm, "cache");
}

#[test]
fn gpu_pictures_the_session_cannot_import_are_not_taken() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    gbm.reset("mods=0");
    fake.reset("");
    let dev = gbm.device();
    let one = fake.system(1);
    let ours = dmabuf::device_of(&one.nodes[0].0);
    let size = (640, 480);
    let (same, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, ours);
    let (other, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, Some(0xfff0_0001));
    let (unknown, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, None);
    let p = params(Codec::H264, high(), 640, 480);
    let enc = VaEncoder::open(&one, &p).unwrap();
    assert!(enc.takes_gpu_picture(&same));
    assert!(!enc.takes_gpu_picture(&other), "another GPU's buffer");
    assert!(enc.takes_gpu_picture(&unknown), "the only GPU");
    assert!(
        !enc.takes_gpu_picture(&frame(640, 480)),
        "a picture in memory"
    );
    // A layout that failed before is not imported again.
    dmabuf::forbid_layout(DRM_FORMAT_XRGB8888, 0);
    assert!(!enc.takes_gpu_picture(&same));
    dmabuf::clear_failures();
    drop(enc);
    // With two GPUs, a buffer that does not say where it comes from stays in memory.
    let enc = VaEncoder::open(&fake.system(2), &p).unwrap();
    assert!(!enc.takes_gpu_picture(&unknown));
    assert!(enc.takes_gpu_picture(&same));
    drop(enc);
    // No video processor, or a 4:4:4 session: the CPU converts.
    fake.reset("vpp=0");
    let enc = VaEncoder::open(&one, &p).unwrap();
    assert!(!enc.takes_gpu_picture(&same));
    drop(enc);
    fake.reset("profiles=27,17");
    let mut p444 = params(Codec::Hevc, ProfileLevel::HevcMainAuto, 640, 480);
    p444.chroma444 = true;
    let enc = VaEncoder::open(&one, &p444).unwrap();
    assert!(enc.chroma444() && !enc.takes_gpu_picture(&same));
    drop(enc);
    drop((same, other, unknown, dev));
    all_freed(&fake, &gbm, "not taken");
}

#[test]
fn a_failed_import_goes_back_to_memory_and_keeps_the_session() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    gbm.reset(&format!("mods={MOD_4_TILED:#x},0"));
    let dev = gbm.device();
    let p = params(Codec::H264, high(), 640, 480);
    let size = (640, 480);

    // The conversion of a linear buffer fails mid-stream: it is read back and the picture is
    // a key frame.
    fake.reset("");
    let (linear, route) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, None);
    let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
    let mut unit = EncodedUnit::default();
    assert!(enc.encode(&linear, false, &mut unit).unwrap() && unit.key_frame);
    assert!(enc.encode(&linear, false, &mut unit).unwrap() && !unit.key_frame);
    fake.config("import_vpp_fails=1");
    assert!(enc.encode(&linear, false, &mut unit).unwrap());
    assert!(unit.key_frame, "the read-back picture starts over");
    assert!(route.refused());
    assert!(!dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, 0));
    assert!(dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, MOD_4_TILED));
    assert!(
        !enc.takes_gpu_picture(&linear),
        "no more imports in this session"
    );
    assert!(fake.stat("image_maps") > 0, "read back and uploaded");
    assert_eq!(fake.stat("import_fds"), 0, "imports dropped");
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && !unit.key_frame);
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0);
    dmabuf::clear_failures();

    // A tiled buffer the driver refuses cannot be read back: it is skipped and the next
    // picture (from memory) is a key frame.
    fake.reset("");
    let (first, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, MOD_4_TILED, None);
    let (second, route) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, MOD_4_TILED, None);
    let mut enc = VaEncoder::open(&fake.system(1), &p).unwrap();
    assert!(enc.encode(&first, false, &mut unit).unwrap());
    assert!(enc.encode(&first, false, &mut unit).unwrap());
    fake.config(&format!("reject_mods={MOD_4_TILED:#x}"));
    assert!(enc.takes_gpu_picture(&second));
    assert!(!enc.encode(&second, false, &mut unit).unwrap(), "skipped");
    assert!(route.refused());
    assert!(!dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, MOD_4_TILED));
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && unit.key_frame);
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && !unit.key_frame);
    drop(enc);
    drop((linear, first, second, dev));
    all_freed(&fake, &gbm, "failed import");
}

/// As `every_failing_call_is_survived_without_leaks`, for a session fed DMA-BUF pictures: no
/// failure of an import is an error of the session, and nothing is left open.
#[test]
fn every_failing_call_of_a_gpu_picture_session_is_survived_without_leaks() {
    let (_g, fake) = FakeVa::get();
    let (_gg, gbm) = FakeGbm::get();
    let _clean = CleanFailures::new();
    gbm.reset(&format!("mods={MOD_4_TILED:#x},0"));
    let dev = gbm.device();
    let pictures = [
        gpu_frame(&dev, (640, 480), DRM_FORMAT_XRGB8888, MOD_4_TILED, None).0,
        gpu_frame(&dev, (640, 480), DRM_FORMAT_XRGB8888, 0, None).0,
    ];
    let session = |fake: &FakeVa| -> Result<(), BackendError> {
        let mut enc = VaEncoder::open(&fake.system(1), &params(Codec::H264, high(), 320, 240))?;
        let mut unit = EncodedUnit::default();
        for i in 0..4 {
            let picture = pictures[i % 2].sized(320, 240);
            if !enc.takes_gpu_picture(&picture) {
                continue;
            }
            enc.encode(&picture, i == 2, &mut unit)?;
        }
        Ok(())
    };
    fake.reset("");
    session(&fake).unwrap();
    assert_eq!(fake.stat("imports"), 2);
    let calls: Vec<(String, i32)> = fake
        .log()
        .lines()
        .filter_map(|l| {
            let (f, n) = l.split_once('#')?;
            Some((f.to_string(), n.parse().ok()?))
        })
        .collect();
    for (f, n) in calls {
        dmabuf::clear_failures();
        fake.reset("");
        fake.fail(&f, n);
        let r = session(&fake);
        assert_eq!(fake.live(), 0, "failing {f}#{n} leaked\n{}", fake.log());
        assert_eq!(fake.stat("import_fds"), 0, "failing {f}#{n}");
        assert_eq!(fake.errors(), "", "failing {f}#{n}: {r:?}");
        // An import failure is never an error of the session.
        if f == "vaCreateSurfaces" && n > 2 {
            assert!(r.is_ok(), "failing {f}#{n}: {r:?}");
        }
    }
    drop((pictures, dev));
    assert_eq!(gbm.live(), 0);
}
