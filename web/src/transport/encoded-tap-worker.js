// Worker behind RTCRtpScriptTransform (see encoded-tap.js). Every encoded video frame of the
// receiver is passed on unchanged, so the browser's own decoder keeps working; while tapping
// is on, a copy with its header (video-frame-header.js) also goes to the page, which hands it
// to the Android app. Not imported by the page: it is loaded with `new Worker(..., { type: 'module' })`.
import { packEncodedFrame } from './video-frame-header.js';

let tapping = false;

self.onmessage = ({ data }) => {
  if (typeof data?.tap === 'boolean') tapping = data.tap;
};

self.onrtctransform = ({ transformer }) => {
  const { id, timeOrigin } = transformer.options || {};
  // The page's clock: this worker's times moved to the page's time origin.
  const shift = Number.isFinite(timeOrigin) ? performance.timeOrigin - timeOrigin : 0;
  const toPage = (ms) => ms + shift;
  let seq = 0;
  transformer.readable
    .pipeThrough(
      new TransformStream({
        transform(frame, controller) {
          if (tapping) {
            try {
              const packed = packEncodedFrame(frame, seq++, { now: () => performance.now(), toPage });
              self.postMessage({ id, frame: packed }, [packed]);
            } catch {
              // A frame that cannot be copied is left out; the app sees the gap.
            }
          }
          controller.enqueue(frame);
        },
      }),
    )
    .pipeTo(transformer.writable)
    .catch(() => {});
};
