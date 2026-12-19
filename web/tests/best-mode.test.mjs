// Best mode on touch devices: picture size and frame rate caps, stepping down when the
// decoder falls behind, and recovery when it gets stuck.
import assert from 'node:assert/strict';
import test from 'node:test';

const { touchLimit, offerBody, TOUCH_ZOOM_ROOM } = await import('../src/transport/local-offer.js');
const { streamProfile, lowerFrameRate, TOUCH_BEST_FPS, touchFrameRateLimit } = await import('../src/display/refresh-rate.js');
const watch = await import('../src/transport/decode-watch.js');
const { StartupLedger } = await import('../src/transport/startup-watch.js');

/** Runs `run` with a screen of `width` x `height` CSS pixels at `dpr`. */
function onScreen({ width, height, dpr }, run) {
  const saved = { window: globalThis.window, screen: globalThis.screen };
  globalThis.window = { devicePixelRatio: dpr };
  globalThis.screen = { width, height };
  try {
    return run();
  } finally {
    globalThis.window = saved.window;
    globalThis.screen = saved.screen;
  }
}

/** What the host makes of a picture under maxWidth/maxHeight (per axis, aspect kept). */
function fitted([width, height], { maxWidth, maxHeight }) {
  const scale = Math.min(1, maxWidth / width, maxHeight / height);
  return [Math.floor(width * scale), Math.floor(height * scale)];
}

const MAC = { id: '1', width: 1800, height: 1169, pixelWidth: 3600, pixelHeight: 2338, refreshRate: 120 };
const PIXEL = { width: 412, height: 915, dpr: 2.625 };
const IPHONE = { width: 390, height: 844, dpr: 3 };

test('a touch screen in Best gets its own pixels with room for a 1.5x pinch, not 4K', () => {
  assert.equal(TOUCH_ZOOM_ROOM, 1.5);
  for (const screen of [PIXEL, { ...PIXEL, width: 915, height: 412 }]) {
    const limit = onScreen(screen, () => touchLimit(MAC));
    assert.deepEqual(limit, { maxWidth: 2432, maxHeight: 2402 }, 'the same in portrait and landscape');
    const [width, height] = fitted([3600, 2338], limit);
    assert.ok(width * height <= 412 * 915 * (2.625 * 1.5) ** 2, `${width} x ${height}: at most the screen's pixels x 1.5 squared`);
    // The display shown whole in landscape is 1665 screen pixels wide; a 1.5x pinch stays sharp.
    assert.ok(width >= ((412 * 2.625 * 3600) / 2338) * 1.45, 'still sharp at a 1.5x pinch');
  }
  const portraitDisplay = { ...MAC, width: 1169, height: 1800, pixelWidth: 2338, pixelHeight: 3600 };
  assert.deepEqual(onScreen(PIXEL, () => touchLimit(portraitDisplay)), { maxWidth: 2402, maxHeight: 2432 });
  assert.deepEqual(onScreen(IPHONE, () => touchLimit(MAC)), { maxWidth: 2632, maxHeight: 2532 });
});

test('a shared window fitted to the phone is never scaled, in Sharp or Large text, in either orientation', () => {
  for (const [screen, windows] of [
    // Large text (host points x 2), then Sharp (one picture pixel per screen pixel, the height
    // at most the Mac's 2338), portrait and landscape.
    [PIXEL, [[840, 1758], [1830, 780], [824, 1830], [1080, 2338], [2402, 1000]]],
    [IPHONE, [[780, 1688], [1688, 780], [1170, 2338], [2532, 1000]]],
  ]) {
    const limit = onScreen(screen, () => touchLimit(MAC));
    for (const size of windows) assert.deepEqual(fitted(size, limit), size, `${size} on ${screen.width}`);
  }
});

test('Data Saver, unknown screens and desktop viewers keep their limits', () => {
  assert.deepEqual(onScreen(PIXEL, () => touchLimit(MAC, true)), { maxWidth: 3840, maxHeight: 2160 });
  assert.deepEqual(onScreen({ width: 0, height: 0, dpr: 2 }, () => touchLimit(MAC)), { maxWidth: 3840, maxHeight: 2160 });
  const body = (touchUi, dataSaver) =>
    onScreen({ ...PIXEL, dpr: 2 }, () =>
      offerBody({ sdp: 'v=0', display: MAC, prefs: { fps: 60, codec: 'auto', dataSaver }, codec: {}, touchUi }));
  assert.deepEqual([body(true, false).maxWidth, body(true, false).maxHeight], [1854, 1830]);
  assert.deepEqual([body(true, true).maxWidth, body(true, true).maxHeight], [3840, 2160]);
  assert.deepEqual([body(false, false).maxWidth, body(false, false).maxHeight], [824, 1830], 'desktop: the screen in pixels, as before');
});

test('Best starts at 60 fps at most on touch devices; desktop and Data Saver unchanged', () => {
  const best = { dataSaver: false };
  const choices = [30, 60, 90, 120];
  assert.equal(TOUCH_BEST_FPS, 60);
  assert.deepEqual(streamProfile(best, choices, { touchUi: true }), { fps: 60, maxBitrateMbps: null });
  assert.deepEqual(streamProfile(best, choices), { fps: 120, maxBitrateMbps: null });
  assert.deepEqual(streamProfile({ dataSaver: true }, choices, { touchUi: true }), { fps: 30, maxBitrateMbps: 3 });
  assert.deepEqual(streamProfile(best, [30, 60], { touchUi: true, ceiling: 30 }), { fps: 30, maxBitrateMbps: null });
  assert.deepEqual(streamProfile(best, [], { touchUi: true }), { fps: 60, maxBitrateMbps: null });
});

test('a small shared window may run above 60 fps on touch devices', () => {
  const choices = [30, 60, 90, 120];
  const display = 3024 * 1964;
  assert.equal(touchFrameRateLimit(0, display), 60, 'a whole display keeps the limit');
  assert.equal(touchFrameRateLimit(824 * 1200, display), 125);
  assert.equal(touchFrameRateLimit(824 * 1600, display), 94);
  assert.equal(touchFrameRateLimit(1920 * 1080, display), 60);
  assert.equal(touchFrameRateLimit(3000 * 1900, display), 60, 'never below the usual limit');
  assert.equal(touchFrameRateLimit(824 * 1200, 1280 * 800), 62, 'no more work than the whole display at 60');
  const profile = (limit, ceiling) => streamProfile({}, choices, { touchUi: true, touchLimit: limit, ceiling }).fps;
  assert.equal(profile(125), 120);
  assert.equal(profile(94), 90);
  assert.equal(profile(125, 60), 60, 'a decoder that fell behind stays lower');
  assert.equal(streamProfile({}, [30, 60], { touchUi: true, touchLimit: 125 }).fps, 60, 'a 60 Hz host or screen');
});

test('the frame rate only ever steps down: 120 or 90 to 60, then 30, then nothing', () => {
  assert.equal(lowerFrameRate(120), 60);
  assert.equal(lowerFrameRate(90), 60);
  assert.equal(lowerFrameRate(60), 30);
  assert.equal(lowerFrameRate(30), null);
  // Applied as a ceiling, a step down never comes back up within the page.
  let fps = 60;
  const seen = [fps];
  for (let round = 0; round < 5; round += 1) {
    const next = lowerFrameRate(fps);
    if (!next) break;
    fps = streamProfile({}, [30, 60, 90, 120], { touchUi: true, ceiling: next }).fps;
    seen.push(fps);
  }
  assert.deepEqual(seen, [60, 30]);
});

// ---- The decode watch, driven second by second ---------------------------------------------------

/**
 * A watch over scripted counters. Each `second(changes)` advances the clock by one second,
 * adds `changes` to the counters (per second: packets, received, decoded, dropped, decodeMs,
 * lost) and runs one check.
 */
function decodeWatch({ fps = 60, active = () => true } = {}) {
  let clock = 0;
  const counters = { packetsReceived: 0, packetsLost: 0, framesReceived: 0, framesDecoded: 0, framesDropped: 0, totalDecodeTime: 0, codec: 'video/H265' };
  const events = [];
  const instance = new watch.DecodeWatch({
    now: () => clock,
    read: async () => ({ ...counters }),
    active,
    fps: () => fps,
    askKeyframe: () => events.push('keyframe'),
    onStall: (sample) => events.push(`stall ${sample.codec}`),
    onBehind: () => events.push('behind'),
  });
  instance.settle();
  return {
    events,
    instance,
    async second({ packets = 300, received = 60, decoded = 60, dropped = 0, decodeMs = 4, lost = 0 } = {}, times = 1) {
      for (let i = 0; i < times; i += 1) {
        clock += 1000;
        Object.assign(counters, {
          packetsReceived: counters.packetsReceived + packets,
          packetsLost: counters.packetsLost + lost,
          framesReceived: counters.framesReceived + received,
          framesDecoded: counters.framesDecoded + decoded,
          framesDropped: counters.framesDropped + dropped,
          totalDecodeTime: counters.totalDecodeTime + (decoded * decodeMs) / 1000,
        });
        await instance.check();
      }
    },
  };
}

const OVERLOAD = { received: 60, decoded: 40, dropped: 20 };
const STUCK = { received: 36, decoded: 0, dropped: 36 };

test('judgeInterval tells idle, lossy, stuck, behind and fine apart', () => {
  const at = (fields) => ({ packetsReceived: 0, packetsLost: 0, framesReceived: 0, framesDecoded: 0, framesDropped: 0, totalDecodeTime: 0, ...fields });
  const zero = at({});
  assert.equal(watch.judgeInterval(null, zero, 60), 'unknown');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 2 }), 60), 'idle');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 300, packetsLost: 30, framesReceived: 50, framesDecoded: 30, framesDropped: 20 }), 60), 'lossy');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 300, framesReceived: 36, framesDropped: 36 }), 60), 'stuck');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 300, framesReceived: 60, framesDecoded: 45, framesDropped: 15 }), 60), 'behind');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 300, framesReceived: 60, framesDecoded: 60, totalDecodeTime: 1.2 }), 60), 'behind', '20 ms a frame at 60 fps');
  assert.equal(watch.judgeInterval(zero, at({ packetsReceived: 300, framesReceived: 60, framesDecoded: 60, totalDecodeTime: 0.3 }), 60), 'fine');
});

test('sustained drops step the frame rate down once, after the first seconds', async () => {
  const page = decodeWatch();
  await page.second(OVERLOAD, 4);
  assert.deepEqual(page.events, [], 'the first seconds after the start do not count');
  await page.second(OVERLOAD, 3);
  assert.deepEqual(page.events, [], 'three seconds are not yet sustained');
  await page.second(OVERLOAD);
  assert.deepEqual(page.events, ['behind']);
  // The lowered stream gets its own quiet period before it can be judged again.
  await page.second(OVERLOAD, 4);
  assert.deepEqual(page.events, ['behind']);
});

test('short bursts of drops, slow decoding for a moment, or network loss do not step down', async () => {
  const page = decodeWatch();
  await page.second({}, 6);
  for (let round = 0; round < 5; round += 1) {
    await page.second(OVERLOAD, 3);
    await page.second({});
  }
  await page.second({ ...OVERLOAD, lost: 20 }, 8);
  await page.second({ packets: 0, received: 0, decoded: 0 }, 8);
  assert.deepEqual(page.events, []);
});

test('a hidden page, a resize or a tab switch start the judging over', async () => {
  let visible = true;
  const page = decodeWatch({ active: () => visible });
  await page.second({}, 6);
  await page.second(OVERLOAD, 3);
  visible = false;
  await page.second(OVERLOAD, 5);
  visible = true;
  await page.second(OVERLOAD, 4);
  assert.deepEqual(page.events, [], 'quiet again after coming back');
  page.instance.settle();
  await page.second(OVERLOAD, 4);
  assert.deepEqual(page.events, [], 'a resize or tab switch settles too');
  await page.second(OVERLOAD, 4);
  assert.deepEqual(page.events, ['behind']);
});

test('a stuck decoder gets a key frame, then one report; it is never taken for overload', async () => {
  const page = decodeWatch();
  await page.second({}, 6);
  await page.second(STUCK, 2);
  assert.deepEqual(page.events, []);
  await page.second(STUCK);
  assert.deepEqual(page.events, ['keyframe'], 'about 2.5 s in');
  await page.second(STUCK);
  assert.deepEqual(page.events, ['keyframe']);
  await page.second(STUCK);
  assert.deepEqual(page.events, ['keyframe', 'stall video/H265'], 'still stuck 2 s later');
  await page.second(STUCK, 10);
  assert.deepEqual(page.events, ['keyframe', 'stall video/H265'], 'reported once, no step down');
});

test('a decoder that recovers after the key frame is left alone', async () => {
  const page = decodeWatch();
  await page.second({}, 6);
  await page.second(STUCK, 3);
  assert.deepEqual(page.events, ['keyframe']);
  await page.second({}, 10);
  assert.deepEqual(page.events, ['keyframe']);
});

test('an idle host or a hidden page is not a stall', async () => {
  const idle = decodeWatch();
  await idle.second({ packets: 2, received: 0, decoded: 0 }, 20);
  assert.deepEqual(idle.events, []);
  let visible = true;
  const hidden = decodeWatch({ active: () => visible });
  await hidden.second({}, 6);
  await hidden.second(STUCK, 2);
  visible = false;
  await hidden.second(STUCK, 20);
  assert.deepEqual(hidden.events, []);
});

test('stall recovery: once per page, H.264 for H.265 chosen by hand or automatically', () => {
  for (const choice of ['H265', 'auto']) {
    const ledger = new StartupLedger();
    const done = [];
    const prefs = { codec: choice };
    const recover = watch.createStallRecovery({
      ledger,
      isCurrent: (link) => link.current,
      notify: () => done.push('notice'),
      reconnect: () => done.push('reconnect'),
    });
    assert.equal(recover({ current: false }, { codec: 'video/H265' }), false, 'an old session does nothing');
    assert.equal(recover({ current: true }, { codec: 'video/H265' }), true);
    assert.equal(recover({ current: true }, { codec: 'video/H264' }), false, 'only once');
    assert.deepEqual(done, ['notice', 'reconnect']);
    assert.equal(ledger.codecFor(prefs.codec), choice === 'auto' ? 'auto' : 'H264');
    assert.equal(ledger.avoidHevc, true, 'automatic choice settles on H.264');
    assert.equal(prefs.codec, choice, 'the saved choice stays');
    ledger.clearFailures();
    assert.equal(ledger.codecFor('H265'), 'H264', 'for the rest of the page');
    ledger.allowHevc();
    assert.equal(ledger.codecFor('H265'), 'H265', 'until the user picks a codec again');
  }
  const ledger = new StartupLedger();
  const done = [];
  const recover = watch.createStallRecovery({ ledger, isCurrent: () => true, notify: () => done.push('notice'), reconnect: () => done.push('reconnect') });
  recover({}, { codec: 'video/H264' });
  assert.deepEqual(done, ['reconnect'], 'stuck on H.264: one new session, no codec notice');
  assert.equal(ledger.codecFor('H265'), 'H265');
});
