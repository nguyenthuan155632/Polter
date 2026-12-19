// The small binary header that goes in front of each encoded video frame handed to the
// Android app (see app/native-video.js). Little-endian, 32 bytes, then the frame as received:
//
//   0  u8   version (1)
//   1  u8   codec: 0 unknown, 1 H.264, 2 H.265
//   2  u8   flags: bit 0 key frame, bit 1 `receivedMs` is the arrival of the frame's last packet
//   3  u8   RTP payload type
//   4  u32  RTP timestamp
//   8  u16  width  (key frames; 0 when unknown)
//  10  u16  height (key frames; 0 when unknown)
//  12  u32  sequence number of the frame in this tap, so the app sees a gap
//  16  f64  receivedMs: arrival, on the page's performance.now() clock
//  24  f64  tappedMs: when the page took the frame, same clock
//  32  ...  the frame (Annex B for H.264 and H.265)
//
// It is imported both by the page and by the transform worker, so it uses nothing but plain
// JavaScript.

export const HEADER_VERSION = 1;
export const HEADER_SIZE = 32;
export const CODEC = Object.freeze({ unknown: 0, h264: 1, h265: 2 });
export const FLAG_KEY = 1;
export const FLAG_RECEIVE_TIME = 2;

/** The codec number for a MIME type such as 'video/H265'. */
export function codecFromMime(mime) {
  const name = String(mime || '').toLowerCase();
  if (/h265|hevc/.test(name)) return CODEC.h265;
  if (/h264|avc/.test(name)) return CODEC.h264;
  return CODEC.unknown;
}

const u16 = (value) => (Number.isFinite(value) && value > 0 ? Math.min(0xffff, Math.round(value)) : 0);
const u32 = (value) => (Number.isFinite(value) ? Math.trunc(value) >>> 0 : 0);
const f64 = (value) => (Number.isFinite(value) ? value : 0);

/**
 * One frame with its header, in a new buffer. `data` is the frame's ArrayBuffer (copied, not
 * taken), the rest as in the layout above.
 */
export function packFrame({ data, codec = 0, key = false, payloadType = 0, rtpTimestamp = 0, width = 0, height = 0, seq = 0, receivedMs, tappedMs, receiveTimeKnown = false }) {
  const body = new Uint8Array(data);
  const out = new ArrayBuffer(HEADER_SIZE + body.byteLength);
  const view = new DataView(out);
  view.setUint8(0, HEADER_VERSION);
  view.setUint8(1, codec & 0xff);
  view.setUint8(2, (key ? FLAG_KEY : 0) | (receiveTimeKnown ? FLAG_RECEIVE_TIME : 0));
  view.setUint8(3, payloadType & 0xff);
  view.setUint32(4, u32(rtpTimestamp), true);
  view.setUint16(8, u16(width), true);
  view.setUint16(10, u16(height), true);
  view.setUint32(12, u32(seq), true);
  view.setFloat64(16, f64(receivedMs), true);
  view.setFloat64(24, f64(tappedMs), true);
  new Uint8Array(out, HEADER_SIZE).set(body);
  return out;
}

/** Reads a packed frame back (tests, and a check on the page); null when it is not one. */
export function readFrame(buffer) {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < HEADER_SIZE) return null;
  const view = new DataView(buffer);
  if (view.getUint8(0) !== HEADER_VERSION) return null;
  const flags = view.getUint8(2);
  return {
    codec: view.getUint8(1),
    key: (flags & FLAG_KEY) !== 0,
    receiveTimeKnown: (flags & FLAG_RECEIVE_TIME) !== 0,
    payloadType: view.getUint8(3),
    rtpTimestamp: view.getUint32(4, true),
    width: view.getUint16(8, true),
    height: view.getUint16(10, true),
    seq: view.getUint32(12, true),
    receivedMs: view.getFloat64(16, true),
    tappedMs: view.getFloat64(24, true),
    data: buffer.slice(HEADER_SIZE),
  };
}

/** Fills in the codec of a packed frame whose tap could not tell it. */
export function setFrameCodec(buffer, codec) {
  new DataView(buffer).setUint8(1, codec & 0xff);
}

/**
 * Packs an RTCEncodedVideoFrame. `clock` converts the tap's own times to the page's clock
 * (a worker's performance.now() has another origin): it takes a time of this context and
 * answers the page's. `now` is this context's performance.now().
 */
export function packEncodedFrame(frame, seq, { now, toPage = (ms) => ms, maxReceiveAgeMs = 1000 }) {
  const meta = typeof frame.getMetadata === 'function' ? frame.getMetadata() || {} : {};
  const tapped = now();
  const received = Number(meta.receiveTime);
  // The arrival stamp is used only when it is plausible: before the tap, and not long before.
  const receiveTimeKnown = Number.isFinite(received) && received > 0 && received <= tapped && tapped - received < maxReceiveAgeMs;
  return packFrame({
    data: frame.data,
    codec: codecFromMime(meta.mimeType),
    key: frame.type === 'key',
    payloadType: Number(meta.payloadType) || 0,
    rtpTimestamp: Number.isFinite(meta.rtpTimestamp) ? meta.rtpTimestamp : frame.timestamp,
    width: meta.width,
    height: meta.height,
    seq,
    receivedMs: toPage(receiveTimeKnown ? received : tapped),
    tappedMs: toPage(tapped),
    receiveTimeKnown,
  });
}
