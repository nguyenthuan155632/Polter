import assert from 'node:assert/strict';
import test from 'node:test';
import {
  CODEC,
  HEADER_SIZE,
  codecFromMime,
  packEncodedFrame,
  packFrame,
  readFrame,
} from '../src/transport/video-frame-header.js';
import { peerConfigFor, tapMethod, tapReceiver } from '../src/transport/encoded-tap.js';
import {
  bestClockSync,
  createNativeVideo,
  nativeLine,
  placementChanged,
  placementFor,
  tapModeForNewLink,
  toBase64,
} from '../src/app/native-video.js';

const bytes = (...values) => new Uint8Array(values).buffer;

test('a packed frame keeps its header fields and the frame bytes, little-endian', () => {
  const packed = packFrame({
    data: bytes(0, 0, 0, 1, 0x40),
    codec: CODEC.h265,
    key: true,
    payloadType: 96,
    rtpTimestamp: 0x01020304,
    width: 968,
    height: 2030,
    seq: 7,
    receivedMs: 1234.5,
    tappedMs: 1236.25,
    receiveTimeKnown: true,
  });
  assert.equal(packed.byteLength, HEADER_SIZE + 5);
  const raw = new Uint8Array(packed);
  assert.deepEqual([...raw.subarray(0, 8)], [1, 2, 3, 96, 0x04, 0x03, 0x02, 0x01]);
  assert.deepEqual(readFrame(packed), {
    codec: CODEC.h265,
    key: true,
    receiveTimeKnown: true,
    payloadType: 96,
    rtpTimestamp: 0x01020304,
    width: 968,
    height: 2030,
    seq: 7,
    receivedMs: 1234.5,
    tappedMs: 1236.25,
    data: bytes(0, 0, 0, 1, 0x40),
  });
  assert.equal(readFrame(new ArrayBuffer(4)), null);
});

test('codecs are told from MIME types', () => {
  assert.equal(codecFromMime('video/H264'), CODEC.h264);
  assert.equal(codecFromMime('video/H265'), CODEC.h265);
  assert.equal(codecFromMime('video/hevc'), CODEC.h265);
  assert.equal(codecFromMime('video/VP8'), CODEC.unknown);
  assert.equal(codecFromMime(undefined), CODEC.unknown);
});

test('an encoded frame takes its arrival time only when it is plausible', () => {
  const frame = (meta) => ({ data: bytes(9), type: 'delta', timestamp: 90000, getMetadata: () => meta });
  const early = readFrame(packEncodedFrame(frame({ mimeType: 'video/H264', receiveTime: 95, payloadType: 102 }), 3, { now: () => 100, toPage: (ms) => ms + 1000 }));
  assert.equal(early.receivedMs, 1095);
  assert.equal(early.tappedMs, 1100);
  assert.equal(early.receiveTimeKnown, true);
  assert.equal(early.codec, CODEC.h264);
  assert.equal(early.rtpTimestamp, 90000);
  assert.equal(early.key, false);
  const future = readFrame(packEncodedFrame(frame({ receiveTime: 150 }), 4, { now: () => 100 }));
  assert.equal(future.receivedMs, 100);
  assert.equal(future.receiveTimeKnown, false);
  const stale = readFrame(packEncodedFrame(frame({ receiveTime: 1 }), 5, { now: () => 5000 }));
  assert.equal(stale.receiveTimeKnown, false);
});

test('the tap way follows what the browser offers', () => {
  class Receiver {}
  Receiver.prototype.createEncodedStreams = () => {};
  assert.equal(tapMethod({ RTCRtpScriptTransform: function () {}, Worker: function () {} }), 'script');
  assert.equal(tapMethod({ RTCRtpReceiver: Receiver }), 'legacy');
  assert.equal(tapMethod({}), 'none');
  assert.deepEqual(peerConfigFor('legacy'), { encodedInsertableStreams: true });
  assert.deepEqual(peerConfigFor('script'), {});
  assert.deepEqual(peerConfigFor('none'), {});
});

// A receiver with the legacy streams: frames written to `push` come out at `written`.
function legacyReceiver() {
  const written = [];
  let push;
  const readable = new ReadableStream({ start: (controller) => (push = (frame) => controller.enqueue(frame)) });
  const writable = new WritableStream({ write: (frame) => written.push(frame) });
  return {
    written,
    push: (frame) => push(frame),
    createEncodedStreams: () => ({ readable, writable }),
    getParameters: () => ({ codecs: [{ payloadType: 98, mimeType: 'video/H265' }] }),
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

test('the legacy tap copies frames while tapping and always writes them on', async () => {
  const receiver = legacyReceiver();
  const tapped = [];
  const env = { TransformStream, performance: { now: () => 10 } };
  const tap = tapReceiver(receiver, 'video', { method: 'legacy', env, onFrame: (buffer) => tapped.push(readFrame(buffer)) });
  const frame = (n, type = 'delta') => ({ data: bytes(n), type, timestamp: n, getMetadata: () => ({ payloadType: 98 }) });
  receiver.push(frame(1));
  await settle();
  tap.setTapping(true);
  receiver.push(frame(2, 'key'));
  receiver.push(frame(3));
  await settle();
  tap.stop();
  receiver.push(frame(4));
  await settle();
  assert.deepEqual(receiver.written.map((f) => f.timestamp), [1, 2, 3, 4]);
  assert.deepEqual(tapped.map((f) => [f.seq, f.key, f.codec, new Uint8Array(f.data)[0]]), [
    [0, true, CODEC.h265, 2],
    [1, false, CODEC.h265, 3],
  ]);
});

test('the legacy tap pipes audio through untouched', async () => {
  const receiver = legacyReceiver();
  const tapped = [];
  const tap = tapReceiver(receiver, 'audio', { method: 'legacy', env: { TransformStream, performance: { now: () => 0 } }, onFrame: (b) => tapped.push(b) });
  tap.setTapping(true);
  receiver.push({ data: bytes(1), timestamp: 1 });
  await settle();
  assert.equal(receiver.written.length, 1);
  assert.equal(tapped.length, 0);
});

test('the script tap sets a transform and takes only its own frames from the worker', () => {
  const worker = new EventTarget();
  const made = [];
  const env = {
    performance: { timeOrigin: 5 },
    RTCRtpScriptTransform: function (w, options) {
      made.push({ w, options });
    },
  };
  const receiver = { getParameters: () => ({ codecs: [] }) };
  const tapped = [];
  const tap = tapReceiver(receiver, 'video', { method: 'script', env, worker, onFrame: (b) => tapped.push(b) });
  assert.equal(made.length, 1);
  assert.equal(made[0].w, worker);
  assert.equal(made[0].options.side, 'receiver');
  assert.equal(made[0].options.timeOrigin, 5);
  assert.ok(receiver.transform);
  const send = (id) => worker.dispatchEvent(Object.assign(new Event('message'), { data: { id, frame: packFrame({ data: bytes(1), codec: CODEC.h264 }) } }));
  send(made[0].options.id);
  tap.setTapping(true);
  send('someone-else');
  send(made[0].options.id);
  tap.stop();
  send(made[0].options.id);
  assert.equal(tapped.length, 1);
  assert.equal(tapReceiver({}, 'audio', { method: 'script', env, worker }).stop(), undefined);
});

test('the clock offset comes from the shortest round trip', () => {
  assert.equal(bestClockSync([]), null);
  assert.deepEqual(
    bestClockSync([
      { sent: 100, received: 110, at: 5000 },
      { sent: 200, received: 202, at: 5101.5 },
      { sent: 300, received: 299, at: 1 },
    ]),
    { offsetMs: 4900.5, errorMs: 1 },
  );
});

test('the badge line shows the app’s figures and leaves out what is missing', () => {
  assert.equal(nativeLine({ rendered: 58, decodeMs: 9.4, worstDecodeMs: 14, toScreenMs: 17.2 }), 'native · 58 shown · decode 9/14 ms · 17 ms to screen');
  assert.equal(nativeLine({ rendered: 3, dropped: 2 }), 'native · 3 shown · 2 dropped');
  // A phone that does not confirm frames on screen: the hand-over to the screen stands in.
  assert.equal(nativeLine({ rendered: 0, released: 59, toScreenMs: 3, toReleaseMs: 12 }), 'native · 59 shown · 12 ms to screen');
});

test('placements are rounded, hidden without a frame, and sent only when they change', () => {
  const frame = { left: 0.004, top: 120.333, width: 412, height: 863.9 };
  const placed = placementFor(frame, 2.625, true);
  assert.deepEqual(placed, { x: 0, y: 120.33, width: 412, height: 863.9, dpr: 2.625, show: true });
  assert.deepEqual(placementFor(null, 2, true), { x: 0, y: 0, width: 0, height: 0, dpr: 2, show: false });
  assert.equal(placementFor(frame, 2, false).show, false);
  assert.equal(placementChanged(placed, { ...placed }), false);
  assert.equal(placementChanged(placed, { ...placed, y: 120.34 }), true);
  assert.equal(placementChanged(null, placed), true);
});

test('base64 of a large buffer matches Node’s', () => {
  const big = new Uint8Array(70000).map((_, i) => (i * 31) & 0xff);
  assert.equal(toBase64(big.buffer, (s) => Buffer.from(s, 'binary').toString('base64')), Buffer.from(big).toString('base64'));
});

test('in a browser no tap is made', () => {
  assert.equal(tapModeForNewLink(), 'none');
});

// ---- the controller with a fake app and a fake tap -----------------------------------------

function fakeShell(state = { nativeVideo: true, arrayBuffers: true, known: true }) {
  const handlers = new Map();
  const sent = [];
  const buffers = [];
  return {
    present: true,
    sent,
    buffers,
    state: () => state,
    on(type, handler) {
      if (!handlers.has(type)) handlers.set(type, new Set());
      handlers.get(type).add(handler);
      return () => handlers.get(type).delete(handler);
    },
    send: (message) => sent.push(message),
    sendBuffer: (buffer) => buffers.push(buffer),
    answer: (message) => [...(handlers.get(message.type) || [])].forEach((handler) => handler(message)),
    setState(next) {
      Object.assign(state, next);
      [...(handlers.get('state') || [])].forEach((handler) => handler({ ...state }));
    },
  };
}

function fakeEnv() {
  let clock = 0;
  const frames = [];
  const timers = [];
  const body = new Set();
  return {
    frames,
    timers,
    body,
    advance: (ms) => (clock += ms),
    performance: { now: () => clock },
    devicePixelRatio: 3,
    btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    requestAnimationFrame: (run) => frames.push(run),
    setTimeout: (run, ms) => timers.push({ run, ms }),
    document: {
      visibilityState: 'visible',
      body: { classList: { toggle: (name, on) => (on ? body.add(name) : body.delete(name)) } },
    },
    runFrame() {
      const due = frames.splice(0);
      due.forEach((run) => run());
    },
  };
}

// A legacy receiver whose frames the test pushes straight into the tap.
function controllerWithLink({ state, method = 'legacy' } = {}) {
  const shell = fakeShell(state);
  const env = { ...fakeEnv(), TransformStream };
  const video = createNativeVideo({ shell, env, method });
  const asked = [];
  const link = { current: true, tapMode: video.tapModeForNewLink() };
  const receiver = legacyReceiver();
  video.attach(link, receiver, 'video', () => asked.push('keyframe'));
  const push = async (type = 'delta', mimeType = 'video/H265') => {
    receiver.push({ data: bytes(0, 0, 0, 1, 2), type, timestamp: 1, getMetadata: () => ({ mimeType, width: 968, height: 2030 }) });
    await settle();
  };
  return { shell, env, video, link, push, asked };
}

test('frames go to the app; the page turns see-through only once the app shows them', async () => {
  const { shell, env, video, push } = controllerWithLink();
  video.start({ getFrame: () => ({ left: 0, top: 10, width: 400, height: 838 }) });
  assert.equal(video.phase, 'off');
  await push('key');
  await push();
  assert.equal(video.phase, 'feeding');
  assert.equal(shell.buffers.length, 2);
  assert.deepEqual(shell.sent[0], { type: 'video', action: 'start', codec: 'h265', width: 968, height: 2030 });
  assert.equal(env.body.has('native-video'), false);
  env.runFrame();
  assert.deepEqual(shell.sent.find((m) => m.type === 'videoPlace'), { type: 'videoPlace', x: 0, y: 10, width: 400, height: 838, dpr: 3, show: true });
  env.runFrame();
  assert.equal(shell.sent.filter((m) => m.type === 'videoPlace').length, 1);
  shell.answer({ type: 'video', state: 'showing' });
  assert.equal(env.body.has('native-video'), true);
  shell.answer({ type: 'videoStats', rendered: 60, decodeMs: 8, worstDecodeMs: 12, toScreenMs: 15 });
  assert.equal(video.line(), 'native · 60 shown · decode 8/12 ms · 15 ms to screen');
  env.advance(3000);
  assert.equal(video.line(), null);
});

test('a failure brings the page’s picture back, and a second one ends native video', async () => {
  const { shell, env, video, link, push } = controllerWithLink();
  await push('key');
  shell.answer({ type: 'video', state: 'showing' });
  shell.answer({ type: 'video', state: 'failed', reason: 'no-output' });
  assert.equal(env.body.has('native-video'), false);
  assert.equal(video.phase, 'off');
  assert.deepEqual(shell.sent.at(-1), { type: 'video', action: 'stop' });
  await push('key');
  assert.equal(video.phase, 'feeding');
  shell.answer({ type: 'video', state: 'failed', reason: 'errors' });
  const before = shell.buffers.length;
  await push('key');
  assert.equal(shell.buffers.length, before);
  assert.equal(video.tapModeForNewLink(), 'none');
  assert.equal(link.tapMode, 'legacy');
});

test('a codec the app cannot decode is never sent', async () => {
  const { shell, video, push } = controllerWithLink();
  for (let i = 0; i < 59; i += 1) await push('key', 'video/VP9');
  assert.equal(video.tapModeForNewLink(), 'legacy');
  await push('key', 'video/VP9');
  assert.equal(shell.buffers.length, 0);
  assert.equal(video.tapModeForNewLink(), 'none');
});

test('the app’s key frame requests are passed on at most once a second', async () => {
  const { shell, env, push, asked } = controllerWithLink();
  await push('key');
  shell.answer({ type: 'video', need: 'keyframe' });
  shell.answer({ type: 'video', need: 'keyframe' });
  env.advance(1000);
  shell.answer({ type: 'video', need: 'keyframe' });
  assert.deepEqual(asked, ['keyframe', 'keyframe']);
});

test('switching native video off in the app stops the frames; the session ends the feed', async () => {
  const { shell, env, video, link, push } = controllerWithLink();
  await push('key');
  shell.answer({ type: 'video', state: 'showing' });
  shell.setState({ nativeVideo: false });
  assert.equal(env.body.has('native-video'), false);
  const count = shell.buffers.length;
  await push('key');
  assert.equal(shell.buffers.length, count);
  shell.setState({ nativeVideo: true });
  await push('key');
  assert.equal(shell.buffers.length, count + 1);
  video.detach(link);
  assert.equal(video.phase, 'off');
  assert.deepEqual(shell.sent.at(-1), { type: 'video', action: 'stop' });
});

test('without binary messages frames go as base64 JSON', async () => {
  const { shell, push } = controllerWithLink({ state: { nativeVideo: true, arrayBuffers: false, known: true } });
  await push('key');
  const frame = shell.sent.find((m) => m.type === 'videoFrame');
  assert.equal(readFrame(new Uint8Array(Buffer.from(frame.data, 'base64')).buffer).key, true);
});

test('the clock is synced by round trips at the start', async () => {
  const { shell, env, push } = controllerWithLink();
  await push('key');
  for (const { run } of env.timers.filter((t) => t.ms < 1000)) run();
  const pings = shell.sent.filter((m) => m.type === 'clock');
  assert.equal(pings.length, 8);
  for (const ping of pings) {
    env.advance(1);
    shell.answer({ type: 'clock', id: ping.id, at: ping.sent + 500 + 0.5 });
  }
  const sync = shell.sent.find((m) => m.type === 'clockSync');
  assert.ok(sync);
  assert.equal(sync.errorMs, 0.5);
  assert.equal(sync.offsetMs, 500);
});
