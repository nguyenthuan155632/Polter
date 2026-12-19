// Native video in the Android app: the encoded frames of the session's video (tapped before
// the browser decodes them, see transport/encoded-tap.js) go to the app, which decodes them
// with the phone's hardware decoder and shows them on a surface under the WebView. The page
// stays the viewer for everything else, and the <video> element keeps decoding as the
// fallback: once the app says its picture is up, `native-video` on <body> makes the page
// see-through where the picture is; when the app gives up, the class goes and the page's own
// picture shows again. In a browser, or with the app's "Native video" off, nothing here runs.
//
// To the app (JSON, besides the frames as ArrayBuffers, or base64 in videoFrame {data} where
// the WebView cannot pass binary data):
//   video {action: 'start', codec, width, height} | {action: 'stop'}
//   videoPlace {x, y, width, height, dpr, show}   the picture's rectangle in CSS pixels
//   clock {id, sent}, clockSync {offsetMs, errorMs}
// From the app:
//   video {state: 'showing' | 'waiting' | 'failed', reason} | {need: 'keyframe'}
//   videoStats {decoded, rendered, released, dropped, decodeMs, worstDecodeMs, toScreenMs,
//               toReleaseMs, tapToScreenMs, bridgeMs, syncErrorMs}
//   (rendered and toScreenMs come from the screen's own confirmation; where a phone gives none,
//   released and toReleaseMs, the hand-over to the screen, stand in)
//   clock {id, sent, at}
import { createTapWorker, peerConfigFor, tapMethod, tapReceiver } from '../transport/encoded-tap.js';
import { CODEC, HEADER_SIZE } from '../transport/video-frame-header.js';
import { nativeShell } from './native-shell.js';

/** Clock pings sent at the start, and the gap between them. */
const CLOCK_PINGS = 8;
const CLOCK_GAP_MS = 40;
/** The app's key frame requests are passed on at most this often. */
const KEYFRAME_GAP_MS = 1000;
/** After this many failures in one page the app's decoder is not tried again. */
const MAX_FAILURES = 2;
/** Failures that another try would not cure. */
const FINAL_REASONS = new Set(['no-decoder', 'unsupported-codec', 'tap-failed', 'slow-transport']);
/** Native figures older than this are not shown. */
const STATS_MAX_AGE_MS = 2500;
/** Base64 encoding slower than this per frame on average gives up native video. */
const SLOW_ENCODE_MS = 4;
const ENCODE_SAMPLE = 30;
/** Frames in a row whose codec cannot be told (or decoded by the app) before giving up. */
const UNKNOWN_CODEC_FRAMES = 60;

const CODEC_NAMES = { [CODEC.h264]: 'h264', [CODEC.h265]: 'h265' };

/**
 * The best of the clock round trips: the one with the shortest round trip, which bounds the
 * error. Each sample is { sent, received } on the page's clock and `at`, the app's clock when
 * it answered. Answers { offsetMs, errorMs } (app time = page time + offsetMs), or null.
 */
export function bestClockSync(samples) {
  let best = null;
  for (const { sent, received, at } of samples || []) {
    if (![sent, received, at].every(Number.isFinite) || received < sent) continue;
    const rtt = received - sent;
    if (best && rtt >= best.rtt) continue;
    best = { rtt, offsetMs: at - (sent + received) / 2 };
  }
  return best && { offsetMs: best.offsetMs, errorMs: best.rtt / 2 };
}

/** The badge's second line for the app's figures: 'native · 58 shown · decode 9/14 ms · 17 ms to screen'. */
export function nativeLine({ rendered, released, dropped, decodeMs, worstDecodeMs, toScreenMs, toReleaseMs } = {}) {
  const ms = (value) => (Number.isFinite(value) ? Math.round(value) : null);
  const decode = ms(decodeMs);
  const confirmed = Number(rendered) > 0;
  const toScreen = ms(confirmed ? toScreenMs : toReleaseMs);
  return [
    'native',
    `${(confirmed ? Number(rendered) : Number(released)) || 0} shown`,
    decode !== null && `decode ${decode}/${ms(worstDecodeMs) ?? decode} ms`,
    toScreen !== null && `${toScreen} ms to screen`,
    dropped > 0 && `${dropped} dropped`,
  ].filter(Boolean).join(' · ');
}

/** Whether two placements differ enough to send again. */
export function placementChanged(a, b) {
  if (!a || !b) return a !== b;
  if (a.show !== b.show || a.dpr !== b.dpr) return true;
  return ['x', 'y', 'width', 'height'].some((key) => Math.abs(a[key] - b[key]) >= 0.01);
}

/** The placement message for a picture rectangle (CSS pixels, client coordinates), or a hidden one. */
export function placementFor(frame, dpr, visible) {
  const show = Boolean(visible && frame && frame.width > 0 && frame.height > 0);
  const round = (value) => Math.round(value * 100) / 100;
  return show
    ? { x: round(frame.left), y: round(frame.top), width: round(frame.width), height: round(frame.height), dpr, show }
    : { x: 0, y: 0, width: 0, height: 0, dpr, show };
}

/** Base64 of an ArrayBuffer, in chunks small enough for String.fromCharCode. */
export function toBase64(buffer, btoa = globalThis.btoa) {
  const bytes = new Uint8Array(buffer);
  let text = '';
  for (let at = 0; at < bytes.length; at += 0x8000) {
    text += String.fromCharCode.apply(null, bytes.subarray(at, at + 0x8000));
  }
  return btoa(text);
}

/**
 * The controller. `shell` is the native shell (app/native-shell.js); `env` the global object
 * (browser features, clock, animation frames, document); `method` the tap way to use.
 */
export function createNativeVideo({ shell, env = globalThis, method = tapMethod(env), makeWorker = () => createTapWorker(env) }) {
  const now = () => env.performance.now();
  /** link -> { taps, ask } for each session that has its receivers tapped. */
  const links = new Map();
  /** The session whose frames go to the app now. */
  let current = null;
  /** 'off', 'feeding' (frames go, the app's picture is not up yet) or 'showing'. */
  let phase = 'off';
  let codec = 0;
  let failures = 0;
  let gaveUp = false;
  let tapWorker = null;
  let getFrame = () => null;
  let placed = null;
  let placing = false;
  let stats = null;
  let statsAt = -Infinity;
  let lastKeyframeAsk = -Infinity;
  let clock = null;
  let unknownCodecFrames = 0;
  const encodeTimes = [];

  const shellState = () => shell.state?.() || {};
  // Before the app's first state message the app's default (on) is assumed.
  const wanted = () => {
    if (!shell.present || gaveUp || method === 'none') return false;
    const state = shellState();
    return state.known ? state.nativeVideo === true : true;
  };

  function setPageSeeThrough(on) {
    env.document?.body?.classList?.toggle('native-video', on);
  }

  function setTapping(on) {
    if (tapWorker) tapWorker.setTapping(on);
    for (const [link, entry] of links) {
      for (const tap of entry.taps) tap.setTapping(on && link === current);
    }
  }

  // Ends native video for now: the page's own picture shows again.
  function stopFeeding() {
    if (phase === 'off') return;
    phase = 'off';
    codec = 0;
    placed = null;
    stats = null;
    // The app forgets the clock offset on stop: the next start measures it again.
    clock = null;
    setPageSeeThrough(false);
    shell.send({ type: 'video', action: 'stop' });
  }

  function giveUp(reason) {
    failures += 1;
    if (FINAL_REASONS.has(reason) || failures >= MAX_FAILURES) gaveUp = true;
    stopFeeding();
    if (gaveUp) setTapping(false);
  }

  // ---- frames -------------------------------------------------------------------------------

  function sendFrame(buffer) {
    if (shellState().arrayBuffers) return shell.sendBuffer(buffer);
    const started = now();
    shell.send({ type: 'videoFrame', data: toBase64(buffer, env.btoa) });
    encodeTimes.push(now() - started);
    if (encodeTimes.length >= ENCODE_SAMPLE) {
      const mean = encodeTimes.reduce((sum, ms) => sum + ms, 0) / encodeTimes.length;
      encodeTimes.length = 0;
      if (mean > SLOW_ENCODE_MS) giveUp('slow-transport');
    }
    return true;
  }

  function onFrame(link, buffer) {
    if (link !== current || !wanted() || buffer.byteLength <= HEADER_SIZE) return;
    const view = new DataView(buffer);
    const frameCodec = view.getUint8(1);
    if (phase === 'off' || frameCodec !== codec) {
      if (!CODEC_NAMES[frameCodec]) {
        // Not H.264 or H.265, or not told yet (the negotiated codecs may come a moment later).
        unknownCodecFrames += 1;
        if (unknownCodecFrames >= UNKNOWN_CODEC_FRAMES) {
          unknownCodecFrames = 0;
          giveUp('unsupported-codec');
        }
        return;
      }
      unknownCodecFrames = 0;
      codec = frameCodec;
      const firstStart = phase === 'off';
      phase = phase === 'off' ? 'feeding' : phase;
      shell.send({ type: 'video', action: 'start', codec: CODEC_NAMES[codec], width: view.getUint16(8, true), height: view.getUint16(10, true) });
      if (firstStart) {
        syncClock();
        placeEachFrame();
      }
    }
    sendFrame(buffer);
  }

  // ---- the app's messages ---------------------------------------------------------------------

  shell.on?.('video', (message) => {
    if (message.need === 'keyframe') {
      const entry = links.get(current);
      if (!entry || now() - lastKeyframeAsk < KEYFRAME_GAP_MS) return;
      lastKeyframeAsk = now();
      entry.ask();
      return;
    }
    if (phase === 'off') return;
    if (message.state === 'showing') {
      phase = 'showing';
      setPageSeeThrough(true);
    } else if (message.state === 'waiting') {
      phase = 'feeding';
      setPageSeeThrough(false);
    } else if (message.state === 'failed') {
      giveUp(String(message.reason || 'failed'));
    }
  });

  shell.on?.('videoStats', (message) => {
    stats = message;
    statsAt = now();
  });

  shell.on?.('state', (state) => {
    if (state.nativeVideo && !gaveUp) {
      setTapping(true);
    } else {
      setTapping(false);
      stopFeeding();
    }
  });

  // Round trips through the bridge give the offset between the page's clock and the app's,
  // so the app can tell how long each frame took from its arrival on the page to the screen.
  function syncClock() {
    if (clock) return;
    clock = { samples: [], pending: new Map() };
    const run = clock;
    let stopListening = () => {};
    const finish = () => {
      if (run.done) return;
      run.done = true;
      stopListening();
      const best = bestClockSync(run.samples);
      if (best) shell.send({ type: 'clockSync', ...best });
      else clock = null;
    };
    stopListening = shell.on?.('clock', ({ id, at }) => {
      const sent = run.pending.get(id);
      if (sent === undefined) return;
      run.pending.delete(id);
      run.samples.push({ sent, received: now(), at: Number(at) });
      if (run.samples.length === CLOCK_PINGS) finish();
    }) || stopListening;
    for (let id = 1; id <= CLOCK_PINGS; id += 1) {
      env.setTimeout(() => {
        const sent = now();
        run.pending.set(id, sent);
        shell.send({ type: 'clock', id, sent });
      }, (id - 1) * CLOCK_GAP_MS);
    }
    env.setTimeout(finish, CLOCK_PINGS * CLOCK_GAP_MS + 1000);
  }

  // The picture's rectangle, sent to the app whenever it changed, one message per frame at most.
  function placeEachFrame() {
    if (placing || typeof env.requestAnimationFrame !== 'function') return;
    placing = true;
    const step = () => {
      if (phase === 'off') {
        placing = false;
        return;
      }
      const visible = env.document?.visibilityState !== 'hidden';
      const next = placementFor(getFrame(), env.devicePixelRatio || 1, visible);
      if (placementChanged(placed, next)) {
        placed = next;
        shell.send({ type: 'videoPlace', ...next });
      }
      env.requestAnimationFrame(step);
    };
    env.requestAnimationFrame(step);
  }

  return {
    /** The tap way a new session's peer connection is made for: 'script', 'legacy' or 'none'. */
    tapModeForNewLink: () => (wanted() ? method : 'none'),

    /**
     * Whether the app may decode the picture: the page runs in the app and can tap frames.
     * Whatever the app's switch says now, as it may turn on during a session.
     */
    possible: () => Boolean(shell.present) && method !== 'none',

    /** Extra RTCPeerConnection configuration for a tap way. */
    peerConfig: peerConfigFor,

    /**
     * Taps a receiver of `link` (made for `link.tapMode`). `askKeyframe()` asks the host for a
     * key frame. The newest link tapped is the one whose frames go to the app.
     */
    attach(link, receiver, kind, askKeyframe) {
      const mode = link?.tapMode || 'none';
      if (mode === 'none') return;
      if (mode === 'script' && kind !== 'video') return;
      let entry = links.get(link);
      if (!entry) {
        entry = { taps: [], ask: askKeyframe };
        links.set(link, entry);
      }
      // A session that has already been replaced is piped through but never shown.
      if (current !== link && kind === 'video' && link.current !== false) {
        if (current) stopFeeding();
        current = link;
      }
      try {
        if (mode === 'script' && !tapWorker) {
          tapWorker = makeWorker();
          tapWorker.worker.addEventListener?.('error', () => giveUp('tap-failed'));
        }
        const tap = tapReceiver(receiver, kind, {
          method: mode,
          env,
          worker: tapWorker?.worker,
          onFrame: (buffer) => onFrame(link, buffer),
          onError: () => {
            if (link === current) giveUp('tap-failed');
          },
        });
        entry.taps.push(tap);
        const on = wanted() && link === current;
        tap.setTapping(on);
        if (on) tapWorker?.setTapping(true);
      } catch {
        if (kind === 'video') giveUp('tap-failed');
      }
    },

    /** The session ended: its taps stop and, if it was the one shown, so does native video. */
    detach(link) {
      const entry = links.get(link);
      if (!entry) return;
      links.delete(link);
      for (const tap of entry.taps) tap.stop();
      if (link !== current) return;
      current = null;
      stopFeeding();
    },

    /** `getFrame()` answers the picture's on-screen rectangle (the viewport's frame). */
    start({ getFrame: frame }) {
      getFrame = frame;
    },

    /** The badge line of the app's figures while its picture shows, else null. */
    line() {
      if (phase !== 'showing' || !stats || now() - statsAt > STATS_MAX_AGE_MS) return null;
      return nativeLine(stats);
    },

    /** 'off', 'feeding' or 'showing'; for tests and diagnostics. */
    get phase() {
      return phase;
    },
  };
}

const nativeVideo = createNativeVideo({ shell: nativeShell });

export const tapModeForNewLink = nativeVideo.tapModeForNewLink;
export const nativeVideoPossible = nativeVideo.possible;
export const nativePeerConfig = nativeVideo.peerConfig;
export const attachNativeVideo = nativeVideo.attach;
export const detachNativeVideo = nativeVideo.detach;
export const startNativeVideo = nativeVideo.start;
export const nativeVideoLine = nativeVideo.line;
