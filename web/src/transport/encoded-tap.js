// Taps the encoded video frames of a receiver before the browser decodes them, for the
// Android app's own decoder (app/native-video.js). Each frame is also written on unchanged,
// so the browser's pipeline (its key frame and loss requests, statistics, the <video>
// element) runs as without the tap.
//
// Two ways, by what the browser offers:
//   'script' - RTCRtpScriptTransform with encoded-tap-worker.js; the worker copies frames and
//              posts them here.
//   'legacy' - receiver.createEncodedStreams() on this thread. The peer connection must then
//              be made with `encodedInsertableStreams: true`, and every receiver, audio too,
//              must have its streams piped, or its media stops.
import { codecFromMime, CODEC, packEncodedFrame, setFrameCodec } from './video-frame-header.js';

const WORKER_URL = new URL('./encoded-tap-worker.js', import.meta.url);

/** 'script', 'legacy' or 'none' for the browser described by `env` (the global object). */
export function tapMethod(env = globalThis) {
  if (typeof env.RTCRtpScriptTransform === 'function' && typeof env.Worker === 'function') return 'script';
  const proto = env.RTCRtpReceiver?.prototype;
  if (proto && typeof proto.createEncodedStreams === 'function') return 'legacy';
  return 'none';
}

/** What a peer connection needs in its configuration for `method`. */
export function peerConfigFor(method) {
  return method === 'legacy' ? { encodedInsertableStreams: true } : {};
}

/** payloadType -> codec number, from what the receiver negotiated. */
function codecsOf(receiver) {
  const map = new Map();
  try {
    for (const codec of receiver.getParameters?.().codecs || []) map.set(codec.payloadType, codecFromMime(codec.mimeType));
  } catch {
    // No parameters yet: the frames' own metadata names the codec.
  }
  return map;
}

/**
 * Taps one receiver. `onFrame(buffer)` gets each packed frame while tapping is on; `onError`
 * hears of a tap that broke. Answers { setTapping(on), stop() }. A receiver that is not video
 * (the legacy way only) is piped through untouched.
 */
export function tapReceiver(receiver, kind, { method, onFrame, onError = () => {}, env = globalThis, worker = null }) {
  let tapping = false;
  let codecs = null;
  // Frames whose metadata names no codec get it from the negotiated payload types.
  const deliver = (buffer) => {
    if (buffer.byteLength > 1 && new DataView(buffer).getUint8(1) === CODEC.unknown) {
      const payloadType = new DataView(buffer).getUint8(3);
      if (!codecs?.has(payloadType)) codecs = codecsOf(receiver);
      const codec = codecs.get(payloadType);
      if (codec) setFrameCodec(buffer, codec);
    }
    onFrame(buffer);
  };

  if (method === 'script') {
    if (kind !== 'video') return { setTapping() {}, stop() {} };
    const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    const listener = ({ data }) => {
      if (data?.id === id && tapping && data.frame instanceof ArrayBuffer) deliver(data.frame);
    };
    worker.addEventListener('message', listener);
    receiver.transform = new env.RTCRtpScriptTransform(worker, {
      side: 'receiver',
      id,
      timeOrigin: env.performance?.timeOrigin,
    });
    return {
      setTapping(on) {
        tapping = Boolean(on);
      },
      stop() {
        tapping = false;
        worker.removeEventListener('message', listener);
      },
    };
  }

  if (method !== 'legacy') return { setTapping() {}, stop() {} };
  let stopped = false;
  let seq = 0;
  const now = () => env.performance.now();
  const { readable, writable } = receiver.createEncodedStreams();
  const pass = kind === 'video'
    ? new env.TransformStream({
      transform(frame, controller) {
        if (tapping && !stopped) {
          try {
            deliver(packEncodedFrame(frame, seq++, { now }));
          } catch {
            // A frame that cannot be copied is left out; the app sees the gap.
          }
        }
        controller.enqueue(frame);
      },
    })
    : null;
  (pass ? readable.pipeThrough(pass) : readable).pipeTo(writable).catch((error) => {
    if (!stopped) onError(error);
  });
  return {
    setTapping(on) {
      tapping = Boolean(on);
    },
    stop() {
      stopped = true;
      tapping = false;
    },
  };
}

/** The worker the 'script' way shares between its transforms, made when first needed. */
export function createTapWorker(env = globalThis) {
  const worker = new env.Worker(WORKER_URL, { type: 'module', name: 'encoded-tap' });
  return {
    worker,
    setTapping(on) {
      worker.postMessage({ tap: Boolean(on) });
    },
  };
}
