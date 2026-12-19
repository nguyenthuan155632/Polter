//! Tests of the NVENC backend against a stand-in CUDA driver and encode library written in C
//! here (one shared object exporting both APIs). The stand-in checks struct versions, call
//! order, that the session's CUDA context is current on the calling thread, handles and
//! buffer sizes; it counts live objects, can fail or hang any call, and keeps the last
//! initialize and reconfigure parameters so the tests can read the settings back.

use std::mem::{offset_of, size_of};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::backend::{BackendError, Codec, EncodedUnit, EncoderBackend, OpenParams};
use super::gpu::{self, Library};
use super::nvenc::{probe_with, NvEncoder, NvLibNames};
use super::nvenc_sys::*;
use super::vaapi_fake::{build_fake, frame};
use crate::limits::{H264Level, H264Profile, ProfileLevel};

const FAKE_NV_C: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <pthread.h>
#include <unistd.h>

typedef struct { uint32_t d1; uint16_t d2, d3; uint8_t d4[8]; } GUID;
#define OK 0
#define CU_FAIL 1
#define NV_FAIL 20 /* NV_ENC_ERR_GENERIC */
#define NV_INVALID_PARAM 8
#define NV_INVALID_VERSION 15

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static char logbuf[1 << 20]; static size_t loglen;
static char errbuf[1 << 16]; static size_t errlen;
static char fail_fn[64]; static int fail_nth; static char hang_fn[64]; static volatile int hang_release;
static int calls_seen[64]; static char call_names[64][48]; static int ncall_names;
static int cfg_devices = 1, cfg_h264 = 1, cfg_hevc = 1, cfg_maxw = 4096, cfg_maxh = 4096, cfg_no_ull = 0;
static int cfg_init_fails_on_device0 = 0, cfg_emit_ps = 1;
static uint32_t cfg_maxver = (12 << 4) | 2;
static int inited;
static int live;
static uint8_t last_init[SZ_INIT], last_config[SZ_CONFIG], last_reconf[SZ_RECONF], last_reconf_config[SZ_CONFIG];
static int reconf_count, frames, idrs;

#define MAXCTX 16
struct ctx { int alive, device; void *session; };
static struct ctx ctxs[MAXCTX];
static __thread struct ctx *stack[8]; static __thread int depth;

struct mem { int alive; uint8_t *data; size_t pitch, height; int registered; };
static struct mem mems[64];

struct session {
  int alive, initialized, closed; struct ctx *ctx; int codec_hevc; uint32_t w, h, fmt;
  int registered_alive, bitstream_alive, mapped_alive;
  int reg_mem; uint32_t reg_pitch; int mapped; int locked; uint8_t out[4096]; uint32_t outlen; int pic_type;
  uint32_t repeat_ps;
};
static struct session sessions[8];
static uint8_t reg_tag, bs_tag, map_tag; /* addresses used as handles */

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
static int enter(const char *fn) {
  if (hang_fn[0] && !strcmp(hang_fn, fn)) { while (!hang_release) usleep(1000); }
  pthread_mutex_lock(&lock);
  int n = counter(fn);
  loglen += snprintf(logbuf + loglen, sizeof logbuf - loglen, "%s#%d\n", fn, n);
  return fail_fn[0] && !strcmp(fail_fn, fn) && n == fail_nth;
}
#define RET(v) do { int r_ = (v); pthread_mutex_unlock(&lock); return r_; } while (0)
static uint32_t rd32(const void *p, size_t off) { uint32_t v; memcpy(&v, (const uint8_t *)p + off, 4); return v; }
static void *rdptr(const void *p, size_t off) { void *v; memcpy(&v, (const uint8_t *)p + off, sizeof v); return v; }
static void wr32(void *p, size_t off, uint32_t v) { memcpy((uint8_t *)p + off, &v, 4); }
static void wrptr(void *p, size_t off, const void *v) { memcpy((uint8_t *)p + off, &v, sizeof v); }

/* ---- control ---- */
void fake_nv_reset(const char *spec) {
  pthread_mutex_lock(&lock);
  for (int i = 0; i < 64; i++) free(mems[i].data);
  memset(mems, 0, sizeof mems); memset(ctxs, 0, sizeof ctxs); memset(sessions, 0, sizeof sessions);
  loglen = 0; logbuf[0] = 0; errlen = 0; errbuf[0] = 0; fail_fn[0] = 0; hang_fn[0] = 0; hang_release = 0;
  ncall_names = 0; live = 0; inited = 0; reconf_count = 0; frames = 0; idrs = 0;
  memset(last_init, 0, sizeof last_init); memset(last_config, 0, sizeof last_config);
  cfg_devices = 1; cfg_h264 = 1; cfg_hevc = 1; cfg_maxw = 4096; cfg_maxh = 4096; cfg_no_ull = 0;
  cfg_init_fails_on_device0 = 0; cfg_emit_ps = 1; cfg_maxver = (12 << 4) | 2;
  char buf[512]; snprintf(buf, sizeof buf, "%s", spec ? spec : "");
  for (char *save = NULL, *tok = strtok_r(buf, ";", &save); tok; tok = strtok_r(NULL, ";", &save)) {
    char *eq = strchr(tok, '='); if (!eq) continue; *eq = 0; const char *k = tok; long v = strtol(eq + 1, 0, 0);
    if (!strcmp(k, "devices")) cfg_devices = v;
    else if (!strcmp(k, "h264")) cfg_h264 = v;
    else if (!strcmp(k, "hevc")) cfg_hevc = v;
    else if (!strcmp(k, "maxw")) cfg_maxw = v;
    else if (!strcmp(k, "maxh")) cfg_maxh = v;
    else if (!strcmp(k, "no_ull")) cfg_no_ull = v;
    else if (!strcmp(k, "maxver")) cfg_maxver = v;
    else if (!strcmp(k, "bad_device0")) cfg_init_fails_on_device0 = v;
    else if (!strcmp(k, "emit_ps")) cfg_emit_ps = v;
  }
  pthread_mutex_unlock(&lock);
}
void fake_nv_fail(const char *fn, int nth) { pthread_mutex_lock(&lock); snprintf(fail_fn, sizeof fail_fn, "%s", fn); fail_nth = nth; pthread_mutex_unlock(&lock); }
void fake_nv_hang(const char *fn) { snprintf(hang_fn, sizeof hang_fn, "%s", fn); }
void fake_nv_release_hang(void) { hang_release = 1; }
const char *fake_nv_log(void) { return logbuf; }
const char *fake_nv_errors(void) { return errbuf; }
int fake_nv_live(void) { return live; }
const uint8_t *fake_nv_last_init(void) { return last_init; }
const uint8_t *fake_nv_last_config(void) { return last_config; }
const uint8_t *fake_nv_last_reconf(void) { return last_reconf; }
const uint8_t *fake_nv_last_reconf_config(void) { return last_reconf_config; }
int fake_nv_reconf_count(void) { return reconf_count; }

/* ---- CUDA driver ---- */
int cuInit(unsigned flags) { int f = enter("cuInit"); if (flags) err("cuInit flags"); if (f) RET(CU_FAIL); inited = 1; RET(OK); }
int cuDeviceGetCount(int *n) { int f = enter("cuDeviceGetCount"); if (!inited) err("cuDeviceGetCount before cuInit"); if (f) RET(CU_FAIL); *n = cfg_devices; RET(OK); }
int cuDeviceGet(int *d, int ordinal) { int f = enter("cuDeviceGet"); if (f || ordinal >= cfg_devices) RET(CU_FAIL); *d = ordinal; RET(OK); }
int cuDeviceGetName(char *name, int len, int d) { int f = enter("cuDeviceGetName"); if (f) RET(CU_FAIL); snprintf(name, len, "Fake RTX %d", d); RET(OK); }
int cuCtxCreate_v2(void **out, unsigned flags, int device) {
  int f = enter("cuCtxCreate_v2"); (void)flags;
  if (f) RET(CU_FAIL);
  for (int i = 0; i < MAXCTX; i++) if (!ctxs[i].alive) {
    ctxs[i].alive = 1; ctxs[i].device = device; ctxs[i].session = NULL; live++;
    if (depth < 8) stack[depth++] = &ctxs[i];
    *out = &ctxs[i]; RET(OK);
  }
  RET(CU_FAIL);
}
static struct ctx *as_ctx(void *p, const char *what) {
  struct ctx *c = p;
  if (c < ctxs || c >= ctxs + MAXCTX || !c->alive) { err("%s: bad context %p", what, p); return NULL; }
  return c;
}
int cuCtxDestroy_v2(void *p) {
  enter("cuCtxDestroy_v2");
  struct ctx *c = as_ctx(p, "cuCtxDestroy"); if (!c) RET(CU_FAIL);
  for (int i = 0; i < 8; i++) if (sessions[i].alive && sessions[i].ctx == c) err("cuCtxDestroy with an open encode session");
  for (int i = 0; i < 64; i++) if (mems[i].alive) err("cuCtxDestroy with device memory allocated");
  for (int i = 0; i < depth; i++) if (stack[i] == c) { err("cuCtxDestroy of a context still pushed"); stack[i] = NULL; }
  c->alive = 0; live--; RET(OK);
}
int cuCtxPushCurrent_v2(void *p) {
  int f = enter("cuCtxPushCurrent_v2");
  if (f) RET(CU_FAIL);
  struct ctx *c = as_ctx(p, "cuCtxPushCurrent"); if (!c) RET(CU_FAIL);
  if (depth >= 8) { err("context stack overflow (push without pop)"); RET(CU_FAIL); }
  stack[depth++] = c; RET(OK);
}
int cuCtxPopCurrent_v2(void **out) {
  enter("cuCtxPopCurrent_v2");
  if (depth == 0) { err("cuCtxPopCurrent with nothing current"); RET(CU_FAIL); }
  struct ctx *c = stack[--depth]; if (out) *out = c; RET(OK);
}
static int current_is(struct ctx *c, const char *what) {
  if (depth == 0 || stack[depth - 1] != c) { err("%s: the session's context is not current on this thread", what); return 0; }
  return 1;
}
int cuMemAllocPitch_v2(uint64_t *ptr, size_t *pitch, size_t wbytes, size_t h, unsigned elem) {
  int f = enter("cuMemAllocPitch_v2");
  if (depth == 0) err("cuMemAllocPitch without a current context");
  if (elem != 4 && elem != 8 && elem != 16) err("cuMemAllocPitch element size %u", elem);
  if (f || wbytes == 0 || h == 0) RET(CU_FAIL);
  for (int i = 1; i < 64; i++) if (!mems[i].alive) {
    mems[i].alive = 1; mems[i].pitch = (wbytes + 511) & ~(size_t)511; mems[i].height = h;
    mems[i].data = calloc(mems[i].pitch, h); *pitch = mems[i].pitch; *ptr = 0x10000000ull * i; live++; RET(OK);
  }
  RET(CU_FAIL);
}
static struct mem *as_mem(uint64_t p, const char *what) {
  uint64_t i = p / 0x10000000ull;
  if (p % 0x10000000ull || i == 0 || i >= 64 || !mems[i].alive) { err("%s: bad device pointer %llx", what, (unsigned long long)p); return NULL; }
  return &mems[i];
}
int cuMemFree_v2(uint64_t p) {
  enter("cuMemFree_v2");
  struct mem *m = as_mem(p, "cuMemFree"); if (!m) RET(CU_FAIL);
  if (m->registered) err("cuMemFree of memory still registered with the encoder");
  free(m->data); m->data = NULL; m->alive = 0; live--; RET(OK);
}
int cuMemcpy2D_v2(const uint8_t *c) {
  int f = enter("cuMemcpy2D_v2");
  if (depth == 0) err("cuMemcpy2D without a current context");
  if (f) RET(CU_FAIL);
  size_t width = *(const size_t *)(c + O_CP_WidthInBytes), height = *(const size_t *)(c + O_CP_Height);
  size_t spitch = *(const size_t *)(c + O_CP_srcPitch), dpitch = *(const size_t *)(c + O_CP_dstPitch);
  if (rd32(c, O_CP_srcMemoryType) != 1 || rd32(c, O_CP_dstMemoryType) != 2) err("cuMemcpy2D memory types");
  const uint8_t *src = rdptr(c, O_CP_srcHost);
  uint64_t dst; memcpy(&dst, c + O_CP_dstDevice, 8);
  struct mem *m = as_mem(dst, "cuMemcpy2D"); if (!m) RET(CU_FAIL);
  if (width > spitch || width > dpitch || dpitch != m->pitch || height > m->height) { err("cuMemcpy2D %zux%zu pitches %zu/%zu into %zux%zu", width, height, spitch, dpitch, m->pitch, m->height); RET(CU_FAIL); }
  /* Read every source byte so a short source shows up under a memory checker. */
  for (size_t y = 0; y < height; y++) memcpy(m->data + y * dpitch, src + y * spitch, width);
  RET(OK);
}

/* ---- encode API ---- */
static struct session *session_of(void *p, const char *what) {
  struct session *s = p;
  if (s < sessions || s >= sessions + 8 || !s->alive) { err("%s: bad encoder %p", what, p); return NULL; }
  return s;
}
/* Work calls need the session's context current; destroy calls do not (the SDK samples make
   them without one). */
static struct session *as_session(void *p, const char *what) {
  struct session *s = session_of(p, what);
  if (s) current_is(s->ctx, what);
  return s;
}
static int guid_eq(GUID a, const uint8_t *b) { return !memcmp(&a, b, 16); }
static const uint8_t H264_GUID[16] = H264_GUID_BYTES, HEVC_GUID[16] = HEVC_GUID_BYTES, P1_GUID[16] = P1_GUID_BYTES;

int NvEncodeAPIGetMaxSupportedVersion(uint32_t *v) { int f = enter("NvEncodeAPIGetMaxSupportedVersion"); if (f) RET(NV_FAIL); *v = cfg_maxver; RET(OK); }

static int nvOpenSession(uint8_t *p, void **enc) {
  int f = enter("nvEncOpenEncodeSessionEx");
  if (rd32(p, 0) != V_OPEN) err("open session version %x", rd32(p, 0));
  if (rd32(p, O_OPEN_deviceType) != 1) err("open session device type");
  if (rd32(p, O_OPEN_apiVersion) != V_API) err("open session api version %x", rd32(p, O_OPEN_apiVersion));
  struct ctx *c = as_ctx(rdptr(p, O_OPEN_device), "open session");
  if (f || !c) RET(NV_FAIL);
  for (int i = 0; i < 8; i++) if (!sessions[i].alive) {
    memset(&sessions[i], 0, sizeof sessions[i]); sessions[i].alive = 1; sessions[i].ctx = c; live++;
    *enc = &sessions[i]; RET(OK);
  }
  RET(NV_FAIL);
}
static int nvGuidCount(void *e, uint32_t *n) {
  int f = enter("nvEncGetEncodeGUIDCount"); if (!as_session(e, "guid count") || f) RET(NV_FAIL);
  *n = cfg_h264 + cfg_hevc; RET(OK);
}
static int nvGuids(void *e, uint8_t *list, uint32_t size, uint32_t *n) {
  int f = enter("nvEncGetEncodeGUIDs"); if (!as_session(e, "guids") || f) RET(NV_FAIL);
  uint32_t k = 0;
  if (cfg_h264 && k < size) memcpy(list + 16 * k++, H264_GUID, 16);
  if (cfg_hevc && k < size) memcpy(list + 16 * k++, HEVC_GUID, 16);
  *n = k; RET(OK);
}
static int nvCaps(void *e, GUID codec, uint8_t *param, int *value) {
  int f = enter("nvEncGetEncodeCaps"); (void)codec; if (!as_session(e, "caps") || f) RET(NV_FAIL);
  if (rd32(param, 0) != V_CAPS) err("caps version %x", rd32(param, 0));
  int which = (int)rd32(param, 4);
  *value = which == 16 ? cfg_maxw : which == 17 ? cfg_maxh : 0; RET(OK);
}
static int nvPreset(void *e, GUID codec, GUID preset, int tuning, uint8_t *cfg) {
  int f = enter("nvEncGetEncodePresetConfigEx"); struct session *s = as_session(e, "preset");
  if (!s || f) RET(NV_FAIL);
  if (rd32(cfg, 0) != V_PRESET || rd32(cfg, O_PRESET_presetCfg) != V_CONFIG) { err("preset versions"); RET(NV_INVALID_VERSION); }
  if (!guid_eq(preset, P1_GUID)) err("preset is not P1");
  if (!guid_eq(codec, H264_GUID) && !guid_eq(codec, HEVC_GUID)) RET(NV_INVALID_PARAM);
  if (tuning == 3 && cfg_no_ull) RET(NV_INVALID_PARAM);
  uint8_t *c = cfg + O_PRESET_presetCfg;
  wr32(c, O_CFG_gopLength, 250); wr32(c, O_CFG_frameIntervalP, 3); wr32(c, O_CFG_mvPrecision, 3);
  RET(OK);
}
static int nvInit(void *e, uint8_t *p) {
  int f = enter("nvEncInitializeEncoder"); struct session *s = as_session(e, "initialize");
  if (!s) RET(NV_FAIL);
  if (rd32(p, 0) != V_INIT) { err("initialize version %x", rd32(p, 0)); RET(NV_INVALID_VERSION); }
  uint8_t *c = rdptr(p, O_INIT_encodeConfig);
  if (!c || rd32(c, 0) != V_CONFIG) { err("initialize config"); RET(NV_INVALID_VERSION); }
  if (s->initialized) err("initialized twice");
  if (f || (cfg_init_fails_on_device0 && s->ctx->device == 0)) RET(NV_FAIL);
  memcpy(last_init, p, SZ_INIT); memcpy(last_config, c, SZ_CONFIG);
  s->initialized = 1; s->w = rd32(p, O_INIT_encodeWidth); s->h = rd32(p, O_INIT_encodeHeight);
  s->fmt = rd32(p, O_INIT_bufferFormat); s->codec_hevc = guid_eq(*(GUID *)(p + O_INIT_encodeGUID), HEVC_GUID);
  s->repeat_ps = rd32(c, O_CFG_codec + (s->codec_hevc ? O_HEVC_bitfields0 : O_H264_bitfields0)) & (s->codec_hevc ? M_HEVC_REPEAT : M_H264_REPEAT);
  RET(OK);
}
static int nvRegister(void *e, uint8_t *p) {
  int f = enter("nvEncRegisterResource"); struct session *s = as_session(e, "register");
  if (!s || f) RET(NV_FAIL);
  if (rd32(p, 0) != V_REGISTER) err("register version");
  if (!s->initialized) err("register before initialize");
  if (rd32(p, O_REG_resourceType) != 1) err("register resource type");
  uint64_t ptr = (uint64_t)(uintptr_t)rdptr(p, O_REG_resourceToRegister);
  struct mem *m = as_mem(ptr, "register"); if (!m) RET(NV_INVALID_PARAM);
  if (rd32(p, O_REG_pitch) != m->pitch || rd32(p, O_REG_width) != s->w || rd32(p, O_REG_height) != s->h) err("register size");
  if (rd32(p, O_REG_bufferFormat) != s->fmt) err("register format %x", rd32(p, O_REG_bufferFormat));
  if (rd32(p, O_REG_bufferUsage) != 0) err("register usage");
  m->registered = 1; s->reg_mem = (int)(m - mems); s->reg_pitch = m->pitch; s->registered_alive = 1; live++;
  wrptr(p, O_REG_registeredResource, &reg_tag); RET(OK);
}
static int nvUnregister(void *e, void *r) {
  enter("nvEncUnregisterResource"); struct session *s = session_of(e, "unregister");
  if (!s || r != &reg_tag || !s->registered_alive) { err("unregister bad resource"); RET(NV_FAIL); }
  if (s->mapped) err("unregister while mapped");
  mems[s->reg_mem].registered = 0; s->registered_alive = 0; live--; RET(OK);
}
static int nvCreateBitstream(void *e, uint8_t *p) {
  int f = enter("nvEncCreateBitstreamBuffer"); struct session *s = as_session(e, "create bitstream");
  if (!s || f) RET(NV_FAIL);
  if (rd32(p, 0) != V_CREATE_BS) err("create bitstream version");
  s->bitstream_alive = 1; live++; wrptr(p, O_BS_bitstreamBuffer, &bs_tag); RET(OK);
}
static int nvDestroyBitstream(void *e, void *b) {
  enter("nvEncDestroyBitstreamBuffer"); struct session *s = session_of(e, "destroy bitstream");
  if (!s || b != &bs_tag || !s->bitstream_alive) { err("destroy bad bitstream"); RET(NV_FAIL); }
  if (s->locked) err("destroy locked bitstream");
  s->bitstream_alive = 0; live--; RET(OK);
}
static int nvMap(void *e, uint8_t *p) {
  int f = enter("nvEncMapInputResource"); struct session *s = as_session(e, "map");
  if (!s || f) RET(NV_FAIL);
  if (rd32(p, 0) != V_MAP) err("map version");
  if (rdptr(p, O_MAP_registeredResource) != &reg_tag || !s->registered_alive) { err("map bad resource"); RET(NV_INVALID_PARAM); }
  if (s->mapped) err("mapped twice");
  s->mapped = 1; live++; wrptr(p, O_MAP_mappedResource, &map_tag); wr32(p, O_MAP_mappedBufferFmt, s->fmt); RET(OK);
}
static int nvUnmap(void *e, void *m) {
  int f = enter("nvEncUnmapInputResource"); struct session *s = as_session(e, "unmap");
  if (!s || m != &map_tag || !s->mapped) { err("unmap bad resource"); RET(NV_FAIL); }
  s->mapped = 0; live--; RET(f ? NV_FAIL : OK);
}
static void emit(struct session *s, const uint8_t *p, size_t n) { if (s->outlen + n < sizeof s->out) { memcpy(s->out + s->outlen, p, n); s->outlen += n; } }
static int nvEncode(void *e, uint8_t *p) {
  int f = enter("nvEncEncodePicture"); struct session *s = as_session(e, "encode");
  if (!s) RET(NV_FAIL);
  if (rd32(p, 0) != V_PIC) { err("pic params version %x", rd32(p, 0)); RET(NV_INVALID_VERSION); }
  if (rdptr(p, O_PIC_inputBuffer) != &map_tag || !s->mapped) err("encode input not mapped");
  if (rdptr(p, O_PIC_outputBitstream) != &bs_tag || !s->bitstream_alive) err("encode output buffer");
  if (s->locked) err("encode while the bitstream is locked");
  if (rd32(p, O_PIC_inputWidth) != s->w || rd32(p, O_PIC_inputHeight) != s->h || rd32(p, O_PIC_inputPitch) != s->reg_pitch) err("encode input size");
  if (rd32(p, O_PIC_bufferFmt) != s->fmt || rd32(p, O_PIC_pictureStruct) != 1) err("encode format or structure");
  if (f) RET(NV_FAIL);
  uint32_t flags = rd32(p, O_PIC_encodePicFlags);
  int idr = frames == 0 || (flags & 2);
  if ((flags & 2) && !(flags & 4)) err("forced IDR without OUTPUT_SPSPPS");
  if (frames == 0 && !(flags & 2)) err("first picture not forced to IDR");
  frames++; if (idr) idrs++;
  s->outlen = 0;
  if (idr && cfg_emit_ps && (s->repeat_ps || (flags & 4) || idrs == 1)) {
    static const uint8_t avc[] = {0,0,0,1,0x67,0x64,0,0x28,0xac, 0,0,0,1,0x68,0xee,0x3c,0x80};
    static const uint8_t hv[] = {0,0,0,1,0x40,1,0x0c, 0,0,0,1,0x42,1,1, 0,0,0,1,0x44,1,0xc1};
    if (s->codec_hevc) emit(s, hv, sizeof hv); else emit(s, avc, sizeof avc);
  }
  uint8_t h[6] = {0, 0, 0, 1, 0, 0};
  if (s->codec_hevc) { h[4] = (idr ? 19 : 1) << 1; h[5] = 1; emit(s, h, 6); } else { h[4] = idr ? 0x65 : 0x41; emit(s, h, 5); }
  static const uint8_t data[8] = {0x88, 0x84, 0x55, 0x55, 0x55, 0x55, 0x55, 0x80};
  emit(s, data, sizeof data);
  s->pic_type = idr ? 3 : 0;
  RET(OK);
}
static int nvLock(void *e, uint8_t *p) {
  int f = enter("nvEncLockBitstream"); struct session *s = as_session(e, "lock");
  if (!s || f) RET(NV_FAIL);
  if (rd32(p, 0) != V_LOCK) err("lock version");
  if (rdptr(p, O_LOCK_outputBitstream) != &bs_tag) err("lock bad bitstream");
  if (s->locked) err("locked twice");
  s->locked = 1;
  wr32(p, O_LOCK_bitstreamSizeInBytes, s->outlen); wrptr(p, O_LOCK_bitstreamBufferPtr, s->out); wr32(p, O_LOCK_pictureType, s->pic_type);
  RET(OK);
}
static int nvUnlock(void *e, void *b) {
  int f = enter("nvEncUnlockBitstream"); struct session *s = as_session(e, "unlock");
  if (!s || b != &bs_tag || !s->locked) { err("unlock bad bitstream"); RET(NV_FAIL); }
  s->locked = 0; RET(f ? NV_FAIL : OK);
}
static int nvReconfigure(void *e, uint8_t *p) {
  int f = enter("nvEncReconfigureEncoder"); struct session *s = as_session(e, "reconfigure");
  if (!s || f) RET(NV_FAIL);
  if (rd32(p, 0) != V_RECONF) { err("reconfigure version"); RET(NV_INVALID_VERSION); }
  uint8_t *init = p + O_RECONF_reInitEncodeParams;
  if (rd32(init, 0) != V_INIT) err("reconfigure init version");
  uint8_t *c = rdptr(init, O_INIT_encodeConfig);
  if (!c || rd32(c, 0) != V_CONFIG) { err("reconfigure config"); RET(NV_INVALID_VERSION); }
  if (rd32(init, O_INIT_encodeWidth) != s->w || rd32(init, O_INIT_encodeHeight) != s->h) err("reconfigure changes the size");
  if (rd32(p, O_RECONF_bitfields0) & 3) err("reconfigure resets the encoder or forces an IDR");
  memcpy(last_reconf, p, SZ_RECONF); memcpy(last_reconf_config, c, SZ_CONFIG); reconf_count++;
  RET(OK);
}
static int nvDestroy(void *e) {
  enter("nvEncDestroyEncoder"); struct session *s = session_of(e, "destroy");
  if (!s) RET(NV_FAIL);
  if (s->registered_alive || s->bitstream_alive || s->mapped) err("encoder destroyed before its resources");
  s->alive = 0; live--; RET(OK);
}
static const char *nvLastError(void *e) { (void)e; return "fake detail"; }
static int nvUnused(void) { err("an unused entry point was called"); return NV_FAIL; }

int NvEncodeAPICreateInstance(uint8_t *list) {
  int f = enter("NvEncodeAPICreateInstance");
  if (rd32(list, 0) != V_LIST) { err("function list version %x", rd32(list, 0)); RET(NV_INVALID_VERSION); }
  if (f) RET(NV_FAIL);
  for (size_t off = 8; off + sizeof(void *) <= SZ_LIST; off += sizeof(void *)) wrptr(list, off, (void *)nvUnused);
  wrptr(list, O_FL_nvEncOpenEncodeSessionEx, (void *)nvOpenSession);
  wrptr(list, O_FL_nvEncGetEncodeGUIDCount, (void *)nvGuidCount);
  wrptr(list, O_FL_nvEncGetEncodeGUIDs, (void *)nvGuids);
  wrptr(list, O_FL_nvEncGetEncodeCaps, (void *)nvCaps);
  wrptr(list, O_FL_nvEncGetEncodePresetConfigEx, (void *)nvPreset);
  wrptr(list, O_FL_nvEncInitializeEncoder, (void *)nvInit);
  wrptr(list, O_FL_nvEncCreateBitstreamBuffer, (void *)nvCreateBitstream);
  wrptr(list, O_FL_nvEncDestroyBitstreamBuffer, (void *)nvDestroyBitstream);
  wrptr(list, O_FL_nvEncEncodePicture, (void *)nvEncode);
  wrptr(list, O_FL_nvEncLockBitstream, (void *)nvLock);
  wrptr(list, O_FL_nvEncUnlockBitstream, (void *)nvUnlock);
  wrptr(list, O_FL_nvEncMapInputResource, (void *)nvMap);
  wrptr(list, O_FL_nvEncUnmapInputResource, (void *)nvUnmap);
  wrptr(list, O_FL_nvEncDestroyEncoder, (void *)nvDestroy);
  wrptr(list, O_FL_nvEncRegisterResource, (void *)nvRegister);
  wrptr(list, O_FL_nvEncUnregisterResource, (void *)nvUnregister);
  wrptr(list, O_FL_nvEncReconfigureEncoder, (void *)nvReconfigure);
  wrptr(list, O_FL_nvEncGetLastErrorString, (void *)nvLastError);
  RET(OK);
}
"#;

fn guid_bytes(g: GUID) -> String {
    // SAFETY: GUID is 16 bytes of plain integers.
    let bytes: [u8; 16] = unsafe { std::mem::transmute(g) };
    let list: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("{{{}}}", list.join(","))
}

fn mask(bits: gpu::Bits) -> u32 {
    let mut word = 0;
    bits.set(&mut word, 1);
    word
}

/// Sizes, offsets, versions and GUIDs the stand-in uses, from the structs checked against the
/// SDK headers.
fn layout_defines() -> Vec<String> {
    macro_rules! off {
        ($name:literal, $t:ty, $f:ident) => {
            format!("-D{}={}", $name, offset_of!($t, $f))
        };
    }
    let d = |name: &str, value: u64| format!("-D{name}={value}");
    let mut v = vec![
        d("SZ_INIT", size_of::<NV_ENC_INITIALIZE_PARAMS>() as u64),
        d("SZ_CONFIG", size_of::<NV_ENC_CONFIG>() as u64),
        d("SZ_RECONF", size_of::<NV_ENC_RECONFIGURE_PARAMS>() as u64),
        d("SZ_LIST", size_of::<NV_ENCODE_API_FUNCTION_LIST>() as u64),
        d("V_OPEN", NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER.into()),
        d("V_API", NVENCAPI_VERSION.into()),
        d("V_CAPS", NV_ENC_CAPS_PARAM_VER.into()),
        d("V_PRESET", NV_ENC_PRESET_CONFIG_VER.into()),
        d("V_CONFIG", NV_ENC_CONFIG_VER.into()),
        d("V_INIT", NV_ENC_INITIALIZE_PARAMS_VER.into()),
        d("V_REGISTER", NV_ENC_REGISTER_RESOURCE_VER.into()),
        d("V_CREATE_BS", NV_ENC_CREATE_BITSTREAM_BUFFER_VER.into()),
        d("V_MAP", NV_ENC_MAP_INPUT_RESOURCE_VER.into()),
        d("V_PIC", NV_ENC_PIC_PARAMS_VER.into()),
        d("V_LOCK", NV_ENC_LOCK_BITSTREAM_VER.into()),
        d("V_RECONF", NV_ENC_RECONFIGURE_PARAMS_VER.into()),
        d("V_LIST", NV_ENCODE_API_FUNCTION_LIST_VER.into()),
        d(
            "M_H264_REPEAT",
            mask(NV_ENC_CONFIG_H264_bitfields0::repeatSPSPPS).into(),
        ),
        d(
            "M_HEVC_REPEAT",
            mask(NV_ENC_CONFIG_HEVC_bitfields0::repeatSPSPPS).into(),
        ),
        format!("-DH264_GUID_BYTES={}", guid_bytes(NV_ENC_CODEC_H264_GUID)),
        format!("-DHEVC_GUID_BYTES={}", guid_bytes(NV_ENC_CODEC_HEVC_GUID)),
        format!("-DP1_GUID_BYTES={}", guid_bytes(NV_ENC_PRESET_P1_GUID)),
        off!("O_CP_WidthInBytes", CUDA_MEMCPY2D, WidthInBytes),
        off!("O_CP_Height", CUDA_MEMCPY2D, Height),
        off!("O_CP_srcPitch", CUDA_MEMCPY2D, srcPitch),
        off!("O_CP_dstPitch", CUDA_MEMCPY2D, dstPitch),
        off!("O_CP_srcMemoryType", CUDA_MEMCPY2D, srcMemoryType),
        off!("O_CP_dstMemoryType", CUDA_MEMCPY2D, dstMemoryType),
        off!("O_CP_srcHost", CUDA_MEMCPY2D, srcHost),
        off!("O_CP_dstDevice", CUDA_MEMCPY2D, dstDevice),
        off!(
            "O_OPEN_deviceType",
            NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
            deviceType
        ),
        off!(
            "O_OPEN_device",
            NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
            device
        ),
        off!(
            "O_OPEN_apiVersion",
            NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
            apiVersion
        ),
        off!("O_PRESET_presetCfg", NV_ENC_PRESET_CONFIG, presetCfg),
        off!("O_CFG_gopLength", NV_ENC_CONFIG, gopLength),
        off!("O_CFG_frameIntervalP", NV_ENC_CONFIG, frameIntervalP),
        off!("O_CFG_mvPrecision", NV_ENC_CONFIG, mvPrecision),
        off!("O_CFG_codec", NV_ENC_CONFIG, encodeCodecConfig),
        off!("O_H264_bitfields0", NV_ENC_CONFIG_H264, bitfields0),
        off!("O_HEVC_bitfields0", NV_ENC_CONFIG_HEVC, bitfields0),
        off!(
            "O_INIT_encodeConfig",
            NV_ENC_INITIALIZE_PARAMS,
            encodeConfig
        ),
        off!("O_INIT_encodeWidth", NV_ENC_INITIALIZE_PARAMS, encodeWidth),
        off!(
            "O_INIT_encodeHeight",
            NV_ENC_INITIALIZE_PARAMS,
            encodeHeight
        ),
        off!(
            "O_INIT_bufferFormat",
            NV_ENC_INITIALIZE_PARAMS,
            bufferFormat
        ),
        off!("O_INIT_encodeGUID", NV_ENC_INITIALIZE_PARAMS, encodeGUID),
        off!("O_REG_resourceType", NV_ENC_REGISTER_RESOURCE, resourceType),
        off!(
            "O_REG_resourceToRegister",
            NV_ENC_REGISTER_RESOURCE,
            resourceToRegister
        ),
        off!("O_REG_pitch", NV_ENC_REGISTER_RESOURCE, pitch),
        off!("O_REG_width", NV_ENC_REGISTER_RESOURCE, width),
        off!("O_REG_height", NV_ENC_REGISTER_RESOURCE, height),
        off!("O_REG_bufferFormat", NV_ENC_REGISTER_RESOURCE, bufferFormat),
        off!("O_REG_bufferUsage", NV_ENC_REGISTER_RESOURCE, bufferUsage),
        off!(
            "O_REG_registeredResource",
            NV_ENC_REGISTER_RESOURCE,
            registeredResource
        ),
        off!(
            "O_BS_bitstreamBuffer",
            NV_ENC_CREATE_BITSTREAM_BUFFER,
            bitstreamBuffer
        ),
        off!(
            "O_MAP_registeredResource",
            NV_ENC_MAP_INPUT_RESOURCE,
            registeredResource
        ),
        off!(
            "O_MAP_mappedResource",
            NV_ENC_MAP_INPUT_RESOURCE,
            mappedResource
        ),
        off!(
            "O_MAP_mappedBufferFmt",
            NV_ENC_MAP_INPUT_RESOURCE,
            mappedBufferFmt
        ),
        off!("O_PIC_inputBuffer", NV_ENC_PIC_PARAMS, inputBuffer),
        off!("O_PIC_outputBitstream", NV_ENC_PIC_PARAMS, outputBitstream),
        off!("O_PIC_inputWidth", NV_ENC_PIC_PARAMS, inputWidth),
        off!("O_PIC_inputHeight", NV_ENC_PIC_PARAMS, inputHeight),
        off!("O_PIC_inputPitch", NV_ENC_PIC_PARAMS, inputPitch),
        off!("O_PIC_bufferFmt", NV_ENC_PIC_PARAMS, bufferFmt),
        off!("O_PIC_pictureStruct", NV_ENC_PIC_PARAMS, pictureStruct),
        off!("O_PIC_encodePicFlags", NV_ENC_PIC_PARAMS, encodePicFlags),
        off!(
            "O_LOCK_outputBitstream",
            NV_ENC_LOCK_BITSTREAM,
            outputBitstream
        ),
        off!(
            "O_LOCK_bitstreamSizeInBytes",
            NV_ENC_LOCK_BITSTREAM,
            bitstreamSizeInBytes
        ),
        off!(
            "O_LOCK_bitstreamBufferPtr",
            NV_ENC_LOCK_BITSTREAM,
            bitstreamBufferPtr
        ),
        off!("O_LOCK_pictureType", NV_ENC_LOCK_BITSTREAM, pictureType),
        off!(
            "O_RECONF_reInitEncodeParams",
            NV_ENC_RECONFIGURE_PARAMS,
            reInitEncodeParams
        ),
        off!("O_RECONF_bitfields0", NV_ENC_RECONFIGURE_PARAMS, bitfields0),
    ];
    for (name, off) in [
        (
            "nvEncOpenEncodeSessionEx",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSessionEx),
        ),
        (
            "nvEncGetEncodeGUIDCount",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeGUIDCount),
        ),
        (
            "nvEncGetEncodeGUIDs",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeGUIDs),
        ),
        (
            "nvEncGetEncodeCaps",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeCaps),
        ),
        (
            "nvEncGetEncodePresetConfigEx",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfigEx),
        ),
        (
            "nvEncInitializeEncoder",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInitializeEncoder),
        ),
        (
            "nvEncCreateBitstreamBuffer",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncCreateBitstreamBuffer),
        ),
        (
            "nvEncDestroyBitstreamBuffer",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyBitstreamBuffer),
        ),
        (
            "nvEncEncodePicture",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncEncodePicture),
        ),
        (
            "nvEncLockBitstream",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncLockBitstream),
        ),
        (
            "nvEncUnlockBitstream",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnlockBitstream),
        ),
        (
            "nvEncMapInputResource",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncMapInputResource),
        ),
        (
            "nvEncUnmapInputResource",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnmapInputResource),
        ),
        (
            "nvEncDestroyEncoder",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyEncoder),
        ),
        (
            "nvEncRegisterResource",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterResource),
        ),
        (
            "nvEncUnregisterResource",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterResource),
        ),
        (
            "nvEncReconfigureEncoder",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncReconfigureEncoder),
        ),
        (
            "nvEncGetLastErrorString",
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetLastErrorString),
        ),
    ] {
        v.push(format!("-DO_FL_{name}={off}"));
    }
    v
}

struct FakeNv {
    lib: Library,
    path: PathBuf,
}

type FnSpec = unsafe extern "C" fn(*const std::ffi::c_char);
type FnFail = unsafe extern "C" fn(*const std::ffi::c_char, std::ffi::c_int);
type FnText = unsafe extern "C" fn() -> *const std::ffi::c_char;
type FnCount = unsafe extern "C" fn() -> std::ffi::c_int;
type FnBytes = unsafe extern "C" fn() -> *const u8;
type FnVoid = unsafe extern "C" fn();

fn cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap()
}

impl FakeNv {
    fn get() -> (MutexGuard<'static, ()>, FakeNv) {
        static SERIAL: Mutex<()> = Mutex::new(());
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let path = PATH
            .get_or_init(|| build_fake("nv-fake", FAKE_NV_C, &layout_defines()))
            .clone();
        let lib = Library::open(path.to_str().unwrap()).unwrap();
        (guard, FakeNv { lib, path })
    }

    fn names(&self) -> NvLibNames {
        NvLibNames {
            cuda: self.path.to_str().unwrap().into(),
            encode: self.path.to_str().unwrap().into(),
        }
    }

    fn reset(&self, spec: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_nv_reset").unwrap()(cstr(spec).as_ptr()) }
    }

    fn fail(&self, f: &str, nth: i32) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnFail>("fake_nv_fail").unwrap()(cstr(f).as_ptr(), nth) }
    }

    fn hang(&self, f: &str) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnSpec>("fake_nv_hang").unwrap()(cstr(f).as_ptr()) }
    }

    fn release_hang(&self) {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnVoid>("fake_nv_release_hang").unwrap()() }
    }

    fn text(&self, f: &str) -> String {
        // SAFETY: the stand-in's text functions return static NUL-terminated buffers.
        unsafe {
            let f: FnText = self.lib.function(f).unwrap();
            std::ffi::CStr::from_ptr(f()).to_string_lossy().into_owned()
        }
    }

    fn count(&self, f: &str) -> i32 {
        // SAFETY: control function of the stand-in.
        unsafe { self.lib.function::<FnCount>(f).unwrap()() }
    }

    fn live(&self) -> i32 {
        self.count("fake_nv_live")
    }

    fn log(&self) -> String {
        self.text("fake_nv_log")
    }

    fn errors(&self) -> String {
        self.text("fake_nv_errors")
    }

    /// A copy of a C struct the stand-in kept.
    fn kept<T: Copy>(&self, f: &str) -> T {
        // SAFETY: the stand-in keeps exactly size_of::<T>() bytes of this struct, copied from
        // what this code passed in (the sizes come from the same Rust definitions).
        unsafe {
            let f: FnBytes = self.lib.function(f).unwrap();
            std::ptr::read_unaligned(f() as *const T)
        }
    }
}

fn params(codec: Codec, profile: ProfileLevel, width: u32, height: u32) -> OpenParams {
    OpenParams {
        width,
        height,
        codec,
        fps: 30,
        bitrate_bps: 6_000_000,
        profile,
        full_range: false,
        max_qp: None,
    }
}

fn run(
    enc: &mut NvEncoder,
    count: usize,
    idr: &[usize],
    width: usize,
    height: usize,
) -> Result<Vec<EncodedUnit>, BackendError> {
    let f = frame(width, height);
    let mut units = Vec::new();
    for i in 0..count {
        if i == count / 2 {
            enc.set_bitrate(3_000_000)?;
            enc.set_fps(60)?;
        }
        let mut unit = EncodedUnit::default();
        assert!(enc.encode(&f, idr.contains(&i), &mut unit)?);
        units.push(unit);
    }
    Ok(units)
}

#[test]
fn probe_reports_codecs_and_sizes() {
    let (_g, fake) = FakeNv::get();
    fake.reset("maxw=8192;maxh=8192;devices=2");
    let caps = probe_with(&fake.names()).unwrap();
    assert!(caps.h264 && caps.hevc);
    assert_eq!((caps.max_width, caps.max_height), (8192, 8192));
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0, "{}", fake.log());
    fake.reset("hevc=0");
    let caps = probe_with(&fake.names()).unwrap();
    assert!(caps.h264 && !caps.hevc);
    // Old driver: refused with a reason, nothing opened.
    fake.reset("maxver=177");
    let e = probe_with(&fake.names()).unwrap_err();
    assert!(e.contains("driver 520"), "{e}");
    assert!(!fake.log().contains("cuCtxCreate"));
    // No GPU, or no driver at all.
    fake.reset("devices=0");
    assert!(probe_with(&fake.names())
        .unwrap_err()
        .contains("no NVIDIA GPU"));
    let missing = NvLibNames {
        cuda: "/nonexistent/libcuda.so.1".into(),
        encode: "/nonexistent/libnvidia-encode.so.1".into(),
    };
    assert!(probe_with(&missing).is_err());
    assert_eq!(fake.live(), 0);
}

#[test]
fn probe_of_a_hung_driver_times_out() {
    let (_g, fake) = FakeNv::get();
    fake.reset("");
    fake.hang("cuInit");
    let names = fake.names();
    let start = std::time::Instant::now();
    let r = gpu::probe_with_timeout("NVENC", std::time::Duration::from_millis(300), move || {
        probe_with(&names)
    });
    assert!(r.unwrap_err().contains("did not answer"));
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    fake.release_hang();
    for _ in 0..200 {
        if fake.log().contains("cuCtxDestroy_v2") && fake.live() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fake.live(), 0);
}

fn check_session(
    fake: &FakeNv,
    spec: &str,
    codec: Codec,
    profile: ProfileLevel,
) -> (Vec<EncodedUnit>, NV_ENC_INITIALIZE_PARAMS, NV_ENC_CONFIG) {
    fake.reset(spec);
    let (w, h) = (1920, 1080);
    let mut enc = NvEncoder::open(&fake.names(), &params(codec, profile, w, h)).unwrap();
    assert!(enc.name().starts_with("NVENC (Fake RTX"), "{}", enc.name());
    // Encode on another thread than the one that opened: the context must follow.
    let units = std::thread::scope(|s| {
        s.spawn(|| run(&mut enc, 8, &[5], w as usize, h as usize))
            .join()
            .unwrap()
    })
    .unwrap();
    drop(enc);
    assert_eq!(fake.errors(), "", "{spec}");
    assert_eq!(fake.live(), 0, "{spec}: leaked\n{}", fake.log());
    let keys: Vec<bool> = units.iter().map(|u| u.key_frame).collect();
    assert_eq!(keys, [true, false, false, false, false, true, false, false]);
    let sets: &[u8] = if codec == Codec::H264 {
        &[7, 8]
    } else {
        &[32, 33, 34]
    };
    for u in &units {
        let types: Vec<u8> = gpu::nal_units(codec, &u.data).iter().map(|n| n.0).collect();
        assert_eq!(
            u.key_frame,
            sets.iter().all(|t| types.contains(t)),
            "{types:?}"
        );
    }
    (
        units,
        fake.kept("fake_nv_last_init"),
        fake.kept("fake_nv_last_config"),
    )
}

#[test]
fn h264_session_settings() {
    let (_g, fake) = FakeNv::get();
    let (_, init, config) = check_session(
        &fake,
        "",
        Codec::H264,
        ProfileLevel::H264(H264Profile::High, H264Level::L4_0),
    );
    assert_eq!(init.tuningInfo, NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY);
    assert_eq!(init.presetGUID, NV_ENC_PRESET_P1_GUID);
    assert_eq!(init.bufferFormat, NV_ENC_BUFFER_FORMAT_ARGB as i32);
    assert_eq!(
        (
            init.encodeWidth,
            init.encodeHeight,
            init.frameRateNum,
            init.frameRateDen
        ),
        (1920, 1080, 30, 1)
    );
    assert_eq!(init.enableEncodeAsync, 0);
    assert_eq!(init.enablePTD, 1);
    assert_eq!(config.profileGUID, NV_ENC_H264_PROFILE_HIGH_GUID);
    assert_eq!(config.gopLength, NVENC_INFINITE_GOPLENGTH);
    assert_eq!(config.frameIntervalP, 1);
    assert_eq!(
        config.mvPrecision, 3,
        "the preset's other settings are kept"
    );
    let rc = config.rcParams;
    assert_eq!(rc.rateControlMode, NV_ENC_PARAMS_RC_CBR);
    assert_eq!((rc.averageBitRate, rc.maxBitRate), (6_000_000, 6_000_000));
    assert_eq!(rc.vbvBufferSize, gpu::vbv_bits(6_000_000, 30));
    assert_eq!(
        NV_ENC_RC_PARAMS_bitfields0::zeroReorderDelay.get(rc.bitfields0),
        1
    );
    // SAFETY: H.264 session, so the H.264 member was written.
    let h = unsafe { config.encodeCodecConfig.h264Config };
    assert_eq!(h.level, 40);
    assert_eq!(h.idrPeriod, NVENC_INFINITE_GOPLENGTH);
    assert_eq!(h.maxNumRefFrames, 1);
    assert_eq!(h.entropyCodingMode, NV_ENC_H264_ENTROPY_CODING_MODE_CABAC);
    assert_eq!(
        NV_ENC_CONFIG_H264_bitfields0::repeatSPSPPS.get(h.bitfields0),
        1
    );
    let vui = h.h264VUIParameters;
    assert_eq!(
        (
            vui.videoFullRangeFlag,
            vui.colourPrimaries,
            vui.transferCharacteristics,
            vui.colourMatrix
        ),
        (0, 1, 1, 1)
    );
    // Reconfigured in place to the new rate.
    assert_eq!(fake.count("fake_nv_reconf_count"), 2);
    let re: NV_ENC_RECONFIGURE_PARAMS = fake.kept("fake_nv_last_reconf");
    let rc: NV_ENC_CONFIG = fake.kept("fake_nv_last_reconf_config");
    assert_eq!(
        (
            re.reInitEncodeParams.frameRateNum,
            rc.rcParams.averageBitRate
        ),
        (60, 3_000_000)
    );
    assert_eq!(rc.rcParams.vbvBufferSize, gpu::vbv_bits(3_000_000, 60));
}

#[test]
fn qp_cap_is_set_at_open_and_in_place() {
    let (_g, fake) = FakeNv::get();
    fake.reset("");
    let mut p = params(
        Codec::H264,
        ProfileLevel::H264(H264Profile::High, H264Level::L4_0),
        1280,
        720,
    );
    p.max_qp = Some(44);
    let mut enc = NvEncoder::open(&fake.names(), &p).unwrap();
    use NV_ENC_RC_PARAMS_bitfields0 as b;
    let config: NV_ENC_CONFIG = fake.kept("fake_nv_last_config");
    let rc = config.rcParams;
    assert_eq!(b::enableMaxQP.get(rc.bitfields0), 1);
    assert_eq!(
        (rc.maxQP.qpInterP, rc.maxQP.qpInterB, rc.maxQP.qpIntra),
        (44, 44, 44)
    );
    let f = frame(1280, 720);
    let mut unit = EncodedUnit::default();
    assert!(enc.encode(&f, true, &mut unit).unwrap());
    // Lifted in place, without a reset or an IDR (the stand-in checks both).
    enc.set_max_qp(None).unwrap();
    let rc = fake
        .kept::<NV_ENC_CONFIG>("fake_nv_last_reconf_config")
        .rcParams;
    assert_eq!(b::enableMaxQP.get(rc.bitfields0), 0);
    enc.set_max_qp(Some(30)).unwrap();
    let rc = fake
        .kept::<NV_ENC_CONFIG>("fake_nv_last_reconf_config")
        .rcParams;
    assert_eq!(b::enableMaxQP.get(rc.bitfields0), 1);
    assert_eq!(rc.maxQP.qpIntra, 30);
    // The same cap again changes nothing.
    enc.set_max_qp(Some(30)).unwrap();
    assert_eq!(fake.count("fake_nv_reconf_count"), 2);
    unit.data.clear();
    assert!(enc.encode(&f, false, &mut unit).unwrap());
    assert!(!unit.key_frame);
    // NVENC converts the ARGB input itself and keeps video range.
    assert!(!enc.full_range());
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0);
}

#[test]
fn baseline_hevc_and_low_latency_fallback() {
    let (_g, fake) = FakeNv::get();
    let (_, _, config) = check_session(
        &fake,
        "no_ull=1",
        Codec::H264,
        ProfileLevel::H264(H264Profile::Baseline, H264Level::L3_1),
    );
    let init: NV_ENC_INITIALIZE_PARAMS = fake.kept("fake_nv_last_init");
    assert_eq!(init.tuningInfo, NV_ENC_TUNING_INFO_LOW_LATENCY);
    assert_eq!(config.profileGUID, NV_ENC_H264_PROFILE_BASELINE_GUID);
    // SAFETY: H.264 session.
    let h = unsafe { config.encodeCodecConfig.h264Config };
    assert_eq!(h.entropyCodingMode, NV_ENC_H264_ENTROPY_CODING_MODE_CAVLC);
    // 1080p30 needs level 4.0 even though 3.1 was negotiated.
    assert_eq!(h.level, 40);

    let (units, _, config) = check_session(&fake, "", Codec::Hevc, ProfileLevel::HevcMainAuto);
    assert_eq!(config.profileGUID, NV_ENC_HEVC_PROFILE_MAIN_GUID);
    // SAFETY: HEVC session.
    let h = unsafe { config.encodeCodecConfig.hevcConfig };
    // 1080p30 fits Main tier level 4.0 (66.8 M luma samples per second).
    assert_eq!(h.level, 120);
    assert_eq!(
        NV_ENC_CONFIG_HEVC_bitfields0::repeatSPSPPS.get(h.bitfields0),
        1
    );
    assert_eq!(h.hevcVUIParameters.colourMatrix, 1);
    assert!(units[0].key_frame);
}

#[test]
fn parameter_sets_are_restored_when_the_driver_drops_them() {
    let (_g, fake) = FakeNv::get();
    // emit_ps=0: the stand-in never writes SPS/PPS, so the contract cannot hold.
    fake.reset("emit_ps=0");
    let mut enc = NvEncoder::open(
        &fake.names(),
        &params(
            Codec::H264,
            ProfileLevel::H264(H264Profile::Main, H264Level::Auto),
            640,
            480,
        ),
    )
    .unwrap();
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
fn several_gpus_sizes_and_scaling() {
    let (_g, fake) = FakeNv::get();
    // The first GPU fails to initialize; the second is used, and the first is freed.
    fake.reset("devices=2;bad_device0=1");
    let enc = NvEncoder::open(
        &fake.names(),
        &params(Codec::H264, ProfileLevel::HevcMainAuto, 640, 480),
    )
    .unwrap();
    assert_eq!(enc.name(), "NVENC (Fake RTX 1)");
    assert_eq!(
        fake.live(),
        5,
        "context, session, device memory, its registration, output buffer: {}",
        fake.log()
    );
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0, "{}", fake.log());
    // One GPU that fails: an error the caller falls back on.
    fake.reset("bad_device0=1");
    assert!(NvEncoder::open(
        &fake.names(),
        &params(Codec::H264, ProfileLevel::HevcMainAuto, 640, 480)
    )
    .is_err());
    assert_eq!(fake.live(), 0);
    // Too large for the GPU.
    fake.reset("maxw=1920;maxh=1080");
    assert!(NvEncoder::open(
        &fake.names(),
        &params(Codec::H264, ProfileLevel::HevcMainAuto, 3840, 2160)
    )
    .is_err());
    assert_eq!(fake.live(), 0);
    // Frames of another size are scaled to the session size.
    fake.reset("");
    let mut enc = NvEncoder::open(
        &fake.names(),
        &params(Codec::Hevc, ProfileLevel::HevcMainAuto, 641, 481),
    )
    .unwrap();
    let mut unit = EncodedUnit::default();
    assert!(enc.encode(&frame(800, 600), false, &mut unit).unwrap());
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap());
    assert!(enc.encode(&frame(17, 9), true, &mut unit).unwrap());
    drop(enc);
    assert_eq!(fake.errors(), "");
    assert_eq!(fake.live(), 0);
}

/// Fails every call of a full session in turn: an error comes back, nothing crashes, nothing
/// is left allocated and no call order rule is broken.
#[test]
fn every_failing_call_is_survived_without_leaks() {
    let (_g, fake) = FakeNv::get();
    for (spec, codec) in [("", Codec::H264), ("devices=2", Codec::Hevc)] {
        fake.reset(spec);
        let session = |fake: &FakeNv| -> Result<(), BackendError> {
            let mut enc = NvEncoder::open(
                &fake.names(),
                &params(codec, ProfileLevel::HevcMainAuto, 320, 240),
            )?;
            let r = run(&mut enc, 4, &[2], 320, 240);
            drop(enc);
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
        assert!(calls.len() > 40, "{} calls", calls.len());
        let mut failed = 0;
        for (f, n) in calls {
            fake.reset(spec);
            fake.fail(&f, n);
            let r = session(&fake);
            failed += usize::from(r.is_err());
            assert_eq!(
                fake.live(),
                0,
                "{spec}: failing {f}#{n} leaked\n{}",
                fake.log()
            );
            assert_eq!(fake.errors(), "", "{spec}: failing {f}#{n}: {r:?}");
        }
        assert!(failed > 20, "{failed}");
    }
}
