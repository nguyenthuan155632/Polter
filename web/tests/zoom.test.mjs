import test from 'node:test';
import assert from 'node:assert/strict';
import { createTouchViewport, keptZoom } from '../src/display/touch-viewport.js';

function createHarness({ stageRect = { left: 0, top: 0, width: 412, height: 915 }, videoWidth = 1920, videoHeight = 1080, dpr = 2.625 } = {}) {
  const windowListeners = new Map();
  const videoListeners = new Map();
  let resizeCallback = null;

  const add = (map, type, fn) => {
    if (!map.has(type)) map.set(type, new Set());
    map.get(type).add(fn);
  };
  const emit = (map, type) => {
    for (const fn of map.get(type) ?? []) fn();
  };

  let currentRect = { ...stageRect };
  const stage = {
    getBoundingClientRect: () => ({ ...currentRect }),
  };
  const classes = new Set();
  const video = {
    videoWidth,
    videoHeight,
    style: {},
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      contains: (c) => classes.has(c),
    },
    addEventListener: (type, fn) => add(videoListeners, type, fn),
  };

  globalThis.window = {
    devicePixelRatio: dpr,
    addEventListener: (type, fn) => add(windowListeners, type, fn),
  };
  globalThis.ResizeObserver = class {
    constructor(cb) {
      resizeCallback = cb;
    }
    observe() {}
  };
  globalThis.matchMedia = () => ({
    addEventListener() {},
  });

  const view = createTouchViewport(stage, video);

  function focalPoint() {
    const { viewport, frame } = view;
    assert.ok(frame, 'expected non-null frame');
    const cx = viewport.left + viewport.width / 2;
    const cy = viewport.top + viewport.height / 2;
    return {
      u: (cx - frame.left) / frame.width,
      v: (cy - frame.top) / frame.height,
    };
  }

  return {
    view,
    stage,
    video,
    focalPoint,
    setStageRect(next) {
      currentRect = { ...next };
      resizeCallback?.();
    },
    setVideoSize(w, h, event = 'resize') {
      video.videoWidth = w;
      video.videoHeight = h;
      emit(videoListeners, event);
    },
    triggerWindowResize() {
      emit(windowListeners, 'resize');
    },
  };
}

test('preserves scale and off-center focal point across transient 0x0 and emptied events', () => {
  const h = createHarness();
  assert.equal(h.view.scale, 1);

  // Zoom to 2.5x anchored at an off-center point.
  const anchor = { x: 310, y: 490 };
  h.view.zoomAt(2.5, anchor, anchor);
  assert.ok(Math.abs(h.view.scale - 2.5) < 1e-9);
  const before = h.focalPoint();
  assert.notEqual(before.u, 0.5);

  // Simulate Android Chrome tab-switcher: stage shrinks to 0x0 and video empties.
  h.setStageRect({ left: 0, top: 0, width: 0, height: 0 });
  assert.equal(h.view.frame, null);
  assert.equal(h.view.scale, 1);

  h.setVideoSize(0, 0, 'emptied');
  assert.equal(h.view.frame, null);
  assert.equal(h.view.scale, 1);

  // Restore viewport and video stream with the same display resolution.
  h.setStageRect({ left: 0, top: 0, width: 412, height: 915 });
  assert.equal(h.view.frame, null); // still waiting on video frames

  h.setVideoSize(1920, 1080, 'resize');
  assert.ok(h.view.frame, 'expected frame to be restored');
  assert.ok(Math.abs(h.view.scale - 2.5) < 1e-9, `expected scale ~2.5, got ${h.view.scale}`);

  const after = h.focalPoint();
  assert.ok(Math.abs(after.u - before.u) < 1e-9, `expected u=${before.u}, got ${after.u}`);
  assert.ok(Math.abs(after.v - before.v) < 1e-9, `expected v=${before.v}, got ${after.v}`);
});

test('preserves pan position across transient emptied event', () => {
  const h = createHarness();
  h.view.zoomAt(2.5, { x: 206, y: 457.5 });
  h.view.panBy(-60, -25);
  const before = h.focalPoint();

  h.setVideoSize(0, 0, 'emptied');
  assert.equal(h.view.frame, null);

  h.setVideoSize(1920, 1080, 'resize');
  assert.ok(Math.abs(h.view.scale - 2.5) < 1e-9);
  const after = h.focalPoint();
  assert.ok(Math.abs(after.u - before.u) < 1e-9);
  assert.ok(Math.abs(after.v - before.v) < 1e-9);
});

test('explicit zoom-out to 1.0 clears savedZoom', () => {
  const h = createHarness();
  h.view.zoomAt(2.5, { x: 310, y: 490 });
  assert.ok(h.view.isZoomed);

  // Explicitly zoom back out to 1.0.
  h.view.zoomAt(1, { x: 206, y: 457.5 });
  assert.equal(h.view.scale, 1);
  assert.equal(h.view.isZoomed, false);

  // Transient 0x0 / emptied -> restore should stay at 1.0 centered.
  h.setStageRect({ left: 0, top: 0, width: 0, height: 0 });
  h.setVideoSize(0, 0, 'emptied');
  h.setStageRect({ left: 0, top: 0, width: 412, height: 915 });
  h.setVideoSize(1920, 1080, 'resize');

  assert.equal(h.view.scale, 1);
  const after = h.focalPoint();
  assert.ok(Math.abs(after.u - 0.5) < 1e-9);
  assert.ok(Math.abs(after.v - 0.5) < 1e-9);
});

test('switching to a different display resolution clears savedZoom', () => {
  const h = createHarness({ videoWidth: 1920, videoHeight: 1080 });
  h.view.zoomAt(2.5, { x: 310, y: 490 });
  assert.ok(h.view.isZoomed);

  h.setVideoSize(0, 0, 'emptied');
  assert.equal(h.view.frame, null);

  // New display with a different resolution arrives.
  h.setVideoSize(2560, 1440, 'resize');
  assert.equal(h.view.scale, 1);
  const after = h.focalPoint();
  assert.ok(Math.abs(after.u - 0.5) < 1e-9);
  assert.ok(Math.abs(after.v - 0.5) < 1e-9);
});

test('keyboardInset adds upward pan slack at scale 1 and restores on dismiss', () => {
  const h = createHarness({ stageRect: { left: 0, top: 0, width: 390, height: 844 }, videoWidth: 1920, videoHeight: 1080 });
  const centeredTop = h.view.frame.top;

  // Without keyboardInset, panBy at scale 1 is a no-op.
  h.view.panBy(0, -100);
  assert.equal(h.view.frame.top, centeredTop);

  // With keyboardInset = 320, user can pan upward by up to 320px at scale 1.
  h.view.setKeyboardInset(320);
  assert.equal(h.view.keyboardInset, 320);
  assert.equal(h.view.frame.top, centeredTop);

  h.view.panBy(0, -180);
  assert.ok(Math.abs(h.view.frame.top - (centeredTop - 180)) < 1e-9);
  assert.equal(h.video.classList.contains('keys-pan'), false);

  // Panning further clamps at centeredTop - 320.
  h.view.panBy(0, -500);
  assert.ok(Math.abs(h.view.frame.top - (centeredTop - 320)) < 1e-9);

  // Panning downward cannot go past centeredTop.
  h.view.panBy(0, 500);
  assert.ok(Math.abs(h.view.frame.top - centeredTop) < 1e-9);

  // Pan up again, then dismiss keyboard -> smoothly restores to centeredTop.
  h.view.panBy(0, -200);
  assert.ok(Math.abs(h.view.frame.top - (centeredTop - 200)) < 1e-9);
  h.view.setKeyboardInset(0);
  assert.equal(h.view.keyboardInset, 0);
  assert.ok(Math.abs(h.view.frame.top - centeredTop) < 1e-9);
  assert.equal(h.video.classList.contains('keys-pan'), true);
});

test('keyboardInset auto-reveals covered anchor Y and restores cleanly on dismiss', () => {
  const h = createHarness({ stageRect: { left: 0, top: 0, width: 390, height: 844 }, videoWidth: 1080, videoHeight: 1920 });
  const initialTop = h.view.frame.top;

  // Stage bottom = 844, inset = 340, safeBottom = 844 - 340 - 36 = 468.
  // Anchor at y = 620 is covered by 152px -> frame should shift up by 152px.
  h.view.setKeyboardInset(340, 620);
  assert.ok(Math.abs(h.view.frame.top - (initialTop - 152)) < 1e-9);
  assert.equal(h.video.classList.contains('keys-pan'), true);

  // Dismissing keyboard restores frame back to initialTop.
  h.view.setKeyboardInset(0);
  assert.ok(Math.abs(h.view.frame.top - initialTop) < 1e-9);
  assert.equal(h.video.classList.contains('keys-pan'), true);
});

test('keyboardInset rechecks covered anchor after viewport shrink and restores exact zoomed position', () => {
  const h = createHarness({ stageRect: { left: 0, top: 0, width: 390, height: 844 }, videoWidth: 1920, videoHeight: 1080 });
  // Zoom in to 5x near center so frame can pan freely in both directions
  h.view.zoomAt(5, { x: 195, y: 422 });
  const beforeKbTop = h.view.frame.top;

  // Open keyboard with inset=44 (resizes-content case: first call before viewport shrinks)
  h.view.setKeyboardInset(44, 499);
  // Now layout viewport shrinks to 390x504 and syncKeyBarPosition calls setKeyboardInset(44, 499) again
  h.setStageRect({ left: 0, top: 0, width: 390, height: 504 });
  h.triggerWindowResize();
  const topAfterResize = h.view.frame.top;
  h.view.setKeyboardInset(44, 499);
  // safeBottom = 504 - 44 - 36 = 424; anchor 499 must shift up by 75px
  assert.ok(Math.abs(h.view.frame.top - (topAfterResize - 75)) < 1e-6);

  // Dismissing keyboard without manual pan restores exact pre-reveal zoomed top
  h.view.setKeyboardInset(0);
  assert.ok(Math.abs(h.view.frame.top - topAfterResize) < 1e-6);

  // Also verify reveal + dismiss at fixed 844 viewport restores exact beforeKbTop
  h.setStageRect({ left: 0, top: 0, width: 390, height: 844 });
  h.triggerWindowResize();
  const zoomedTop = h.view.frame.top;
  h.view.setKeyboardInset(340, 620);
  assert.ok(h.view.frame.top < zoomedTop);
  h.view.setKeyboardInset(0);
  assert.ok(Math.abs(h.view.frame.top - zoomedTop) < 1e-6);
  assert.ok(beforeKbTop !== 0);
});

test('keyboardInset is a no-op when anchor Y is already in upper visible area', () => {
  const h = createHarness({ stageRect: { left: 0, top: 0, width: 390, height: 844 }, videoWidth: 1080, videoHeight: 1920 });
  const initialTop = h.view.frame.top;

  // Stage bottom = 844, inset = 340, safeBottom = 468. Anchor at 240 is already visible.
  h.view.setKeyboardInset(340, 240);
  assert.equal(h.view.frame.top, initialTop);
  assert.equal(h.video.classList.contains('keys-pan'), false);
});

test('keyboardInset adds bottom pan slack when zoomed in and clamps back on dismiss', () => {
  const h = createHarness({ stageRect: { left: 0, top: 0, width: 390, height: 844 }, videoWidth: 1920, videoHeight: 1080 });
  h.view.zoomAt(4, { x: 195, y: 422 });
  const normalMinTop = h.view.viewport.height - h.view.frame.height;
  assert.ok(normalMinTop < 0, 'expected zoomed video taller than viewport');

  // Pan to bottom edge normally.
  h.view.panBy(0, -10000);
  assert.ok(Math.abs(h.view.frame.top - normalMinTop) < 1e-9);

  // With keyboardInset = 300, can pan 300px further up to reveal bottom above keyboard.
  h.view.setKeyboardInset(300);
  h.view.panBy(0, -10000);
  assert.ok(Math.abs(h.view.frame.top - (normalMinTop - 300)) < 1e-9);

  // Dismissing keyboard clamps back to normalMinTop.
  h.view.setKeyboardInset(0);
  assert.ok(Math.abs(h.view.frame.top - normalMinTop) < 1e-9);
});

test('a pinch rests on 1:1 (one stream pixel per device pixel) and goes on past it', () => {
  const h = createHarness();
  const exact = 1920 / (412 * 2.625);
  const centre = { x: 206, y: 457.5 };
  const seen = [];
  for (let step = 0; step < 80; step += 1) {
    h.view.zoomAt(h.view.scale * 1.01, centre);
    seen.push(h.view.scale);
  }
  const resting = seen.filter((scale) => Math.abs(scale - exact) < 1e-9);
  assert.ok(resting.length >= 2, 'expected the pinch to rest on 1:1 for a few steps');
  assert.ok(seen.at(-1) > exact * 1.2, `expected the pinch to go on past 1:1, got ${seen.at(-1)}`);

  // Back onto the stop: drawn on whole device pixels, without smoothing.
  for (let step = 0; step < 200 && Math.abs(h.view.scale - exact) > 1e-9; step += 1) {
    h.view.zoomAt(h.view.scale / 1.01, centre);
  }
  assert.ok(Math.abs(h.view.scale - exact) < 1e-9);
  assert.ok(h.video.classList.contains('pixel-exact'));
  const { left, top, width } = h.view.frame;
  assert.ok(Math.abs(width * 2.625 - 1920) < 1e-6);
  for (const edge of [left, top]) {
    const devicePixels = edge * 2.625;
    assert.ok(Math.abs(devicePixels - Math.round(devicePixels)) < 1e-6, `edge ${edge} is between device pixels`);
  }

  // Off the stop the picture is smoothed again.
  h.view.zoomAt(2.5, centre);
  assert.ok(!h.video.classList.contains('pixel-exact'));
});

test('an unzoomed picture is left where it was', () => {
  const h = createHarness();
  assert.equal(h.view.scale, 1);
  assert.equal(h.view.frame.left, 0);
  assert.ok(Math.abs(h.view.frame.top - (915 - 1080 * (412 / 1920)) / 2) < 1e-9);
  assert.ok(!h.video.classList.contains('pixel-exact'));
});

test('a zoomed view keeps the same part of the host screen at the same size when the stream size changes', () => {
  const h = createHarness();
  h.view.zoomAt(2.5, { x: 310, y: 490 });
  h.view.panBy(-40, 30);
  const before = { ...h.view.frame };
  const focal = h.focalPoint();

  // The host lowers the capture size to 2/3, then raises it again: no blank spell in between.
  for (const [width, height] of [[1280, 720], [1920, 1080]]) {
    h.setVideoSize(width, height);
    const after = h.view.frame;
    assert.ok(Math.abs(h.view.scale - 2.5) < 1e-9, `expected zoom 2.5 at ${width}, got ${h.view.scale}`);
    assert.ok(Math.abs(after.width - before.width) < 1e-6);
    assert.ok(Math.abs(after.height - before.height) < 1e-6);
    const now = h.focalPoint();
    assert.ok(Math.abs(now.u - focal.u) < 1e-9 && Math.abs(now.v - focal.v) < 1e-9);
  }
});

test('an unzoomed view stays fitted when the stream size changes', () => {
  const h = createHarness();
  h.setVideoSize(1280, 720);
  assert.equal(h.view.scale, 1);
  assert.ok(Math.abs(h.view.frame.width - 412) < 1e-9);
});

test('after the stream size changes a pinch rests on the new 1:1', () => {
  const h = createHarness();
  h.view.zoomAt(1.5, { x: 206, y: 457.5 });
  h.setVideoSize(2560, 1440);
  assert.ok(Math.abs(h.view.scale - 1.5) < 1e-9);
  const exact = 2560 / (412 * 2.625);
  const centre = { x: 206, y: 457.5 };
  const seen = [];
  for (let step = 0; step < 80; step += 1) {
    h.view.zoomAt(h.view.scale * 1.01, centre);
    seen.push(h.view.scale);
  }
  assert.ok(seen.filter((scale) => Math.abs(scale - exact) < 1e-9).length >= 2, 'expected a rest on 1:1');
});

test('keptZoom keeps the size on screen for the same picture and the sharpness for another', () => {
  const kept = { sharpness: 2.625 * (412 * 2.5) / 1920, deviceWidth: 412 * 2.5 * 2.625, sourceWidth: 1920, sourceHeight: 1080 };
  // Same shape, lower resolution: same zoom (the fitted width is the stage's either way).
  assert.ok(Math.abs(keptZoom(kept, 412, 1280, 720, 2.625) - 2.5) < 1e-9);
  // Another shape (a portrait picture fitted 200 CSS px wide): a video pixel as large as before.
  assert.ok(Math.abs(keptZoom(kept, 200, 900, 1600, 2.625) - (kept.sharpness * 900) / (200 * 2.625)) < 1e-9);
  // Unzoomed, or nothing known.
  assert.equal(keptZoom({ ...kept, sharpness: 0 }, 412, 1280, 720, 2.625), 1);
  assert.equal(keptZoom(kept, 0, 1280, 720, 2.625), 1);
});
