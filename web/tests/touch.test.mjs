import test from 'node:test';
import assert from 'node:assert/strict';
import { attachTouchGestures, flickStep, FLICK_MAX_MS } from '../src/input/touch-gestures.js';
import { SyntheticPointer, trackpadAcceleration } from '../src/input/touch-pointer.js';
import { createTouchViewport } from '../src/display/touch-viewport.js';
import { createDesktopViewport } from '../src/display/desktop-viewport.js';

function createFakeClock() {
  let now = 0;
  let nextId = 1;
  const timers = new Map();
  const origSetTimeout = globalThis.setTimeout;
  const origClearTimeout = globalThis.clearTimeout;

  globalThis.setTimeout = (fn, delay = 0) => {
    const id = nextId++;
    timers.set(id, { fn, runAt: now + Math.max(0, Number(delay) || 0) });
    return id;
  };
  globalThis.clearTimeout = (id) => {
    timers.delete(id);
  };

  function advance(ms) {
    const target = now + ms;
    while (true) {
      let earliestId = null;
      let earliestAt = Infinity;
      for (const [id, entry] of timers.entries()) {
        if (entry.runAt <= target && entry.runAt < earliestAt) {
          earliestAt = entry.runAt;
          earliestId = id;
        }
      }
      if (earliestId === null) break;
      const entry = timers.get(earliestId);
      timers.delete(earliestId);
      now = entry.runAt;
      entry.fn();
    }
    now = target;
  }

  function restore() {
    timers.clear();
    globalThis.setTimeout = origSetTimeout;
    globalThis.clearTimeout = origClearTimeout;
  }

  return { advance, restore, now: () => now };
}

function makeClassList() {
  const set = new Set();
  return {
    add: (...cs) => cs.forEach((c) => set.add(c)),
    remove: (...cs) => cs.forEach((c) => set.delete(c)),
    contains: (c) => set.has(c),
    toggle(c, force) {
      if (force === undefined) {
        if (set.has(c)) { set.delete(c); return false; }
        set.add(c);
        return true;
      }
      if (force) set.add(c);
      else set.delete(c);
      return Boolean(force);
    },
  };
}

function createTouchHarness({
  stageRect = { left: 0, top: 0, width: 400, height: 800 },
  videoWidth = 1600,
  videoHeight = 900,
  dpr = 2,
  initialMode = 'trackpad',
  touchViewer = true,
  initialPos = { x: 0.5, y: 0.5 },
  flicksOn = false,
  now = () => 0,
} = {}) {
  const stageListeners = new Map();
  const windowListeners = new Map();
  const videoListeners = new Map();
  const softKbListeners = new Map();
  let resizeCallback = null;

  const add = (map, type, fn) => {
    if (!map.has(type)) map.set(type, new Set());
    map.get(type).add(fn);
  };
  const emit = (map, type, ev) => {
    for (const fn of map.get(type) ?? []) fn(ev);
  };

  let currentRect = { ...stageRect, right: stageRect.left + stageRect.width, bottom: stageRect.top + stageRect.height };

  globalThis.window = {
    devicePixelRatio: dpr,
    visualViewport: { addEventListener() {} },
    addEventListener: (type, fn) => add(windowListeners, type, fn),
    removeEventListener() {},
  };
  globalThis.document = {
    activeElement: null,
    getElementById: () => null,
    addEventListener() {},
    removeEventListener() {},
  };
  globalThis.ResizeObserver = class {
    constructor(cb) { resizeCallback = cb; }
    observe() {}
  };
  globalThis.MutationObserver = class {
    observe() {}
  };
  globalThis.matchMedia = () => ({ addEventListener() {} });

  const stage = {
    style: {},
    classList: makeClassList(),
    getBoundingClientRect: () => ({ ...currentRect }),
    addEventListener: (type, fn) => add(stageListeners, type, fn),
    focus() { globalThis.document.activeElement = stage; },
  };
  const video = {
    videoWidth,
    videoHeight,
    style: {},
    classList: makeClassList(),
    addEventListener: (type, fn) => add(videoListeners, type, fn),
  };
  const touchCursor = {
    hidden: true,
    style: {},
    classList: makeClassList(),
  };
  const softKeyboard = {
    value: '',
    addEventListener: (type, fn) => add(softKbListeners, type, fn),
    focus() { globalThis.document.activeElement = softKeyboard; },
    setSelectionRange() {},
  };

  const zoom = createTouchViewport(stage, video);
  const state = {
    pos: { ...initialPos },
    buttons: 0,
    sticky: new Set(),
  };
  let curMode = initialMode;
  const pointerEvents = [];
  const sent = [];
  const flicks = [];
  let flicking = flicksOn;

  function pointAt(clientX, clientY, clampOut = false) {
    const f = zoom.frame;
    if (!f) return null;
    const rawX = (clientX - f.left) / f.width;
    const rawY = (clientY - f.top) / f.height;
    if (!clampOut && (rawX < 0 || rawX > 1 || rawY < 0 || rawY > 1)) return null;
    return {
      x: Math.max(0, Math.min(1, rawX)),
      y: Math.max(0, Math.min(1, rawY)),
    };
  }

  function pointer(action, button, mods) {
    if (action === 'down') state.buttons |= 1 << button;
    else if (action === 'up') state.buttons &= ~(1 << button);
    pointerEvents.push({ action, button, mods, pos: { ...state.pos } });
  }

  state.locate = pointAt;
  state.emit = pointer;
  const touchMode = () => curMode;
  const cursor = new SyntheticPointer({
    viewport: zoom,
    touchUi: touchViewer,
    pointerEl: touchCursor,
    touchMode,
    pointer: state,
  });
  const touch = attachTouchGestures({
    stage,
    viewport: zoom,
    touchUi: touchViewer,
    textSink: softKeyboard,
    touchMode,
    pointer: state,
    cursor,
    keys: { flagsWith: () => 0 },
    queue: { post: (msg) => sent.push(msg) },
    flicks: () => flicking,
    onFlick: (step) => flicks.push(step),
    now,
  });

  function dispatchTouch(type, coords) {
    const targetTouches = coords.map(([clientX, clientY], idx) => ({ identifier: idx + 1, clientX, clientY }));
    let prevented = false;
    emit(stageListeners, type, {
      type,
      targetTouches,
      preventDefault() { prevented = true; },
    });
    return { prevented };
  }

  function setStageRect(next) {
    currentRect = { ...next, right: next.left + next.width, bottom: next.top + next.height };
    resizeCallback?.();
    emit(windowListeners, 'resize');
  }

  return {
    zoom,
    state,
    touch,
    touchCursor,
    pointerEvents,
    sent,
    flicks,
    setFlicks(on) { flicking = on; },
    wheels: () => sent.filter((m) => m.type === 'wheel'),
    dispatchTouch,
    setStageRect,
    setMode(next) { curMode = next; },
  };
}

test('two-finger deadzone ignores motion below 12px', () => {
  const h = createTouchHarness();
  h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
  // Spread +4px, travel +4px (< 12px threshold)
  h.dispatchTouch('touchmove', [[148, 404], [252, 404]]);
  assert.equal(h.zoom.scale, 1);
  assert.equal(h.sent.filter((m) => m.type === 'wheel').length, 0);
});

test('two-finger pinch locks on spread and maintains focal stability', () => {
  const h = createTouchHarness({ initialMode: 'trackpad', initialPos: { x: 0.98, y: 0.5 } });
  const p0 = [150, 400];
  const p1 = [250, 400];
  const midStart = { x: 200, y: 400 };
  const f0 = h.zoom.frame;
  const focalU = (midStart.x - f0.left) / f0.width;
  const focalV = (midStart.y - f0.top) / f0.height;

  h.dispatchTouch('touchstart', [p0, p1]);
  // Spread by 100px (span 100 -> 200) with zero midpoint travel
  h.dispatchTouch('touchmove', [[100, 400], [300, 400]]);
  assert.ok(h.zoom.scale > 1.9, `expected scale ~2, got ${h.zoom.scale}`);
  assert.equal(h.sent.filter((m) => m.type === 'wheel').length, 0);

  // Focal point under midpoint remains stable
  const f1 = h.zoom.frame;
  assert.ok(Math.abs((midStart.x - f1.left) / f1.width - focalU) < 1e-6);
  assert.ok(Math.abs((midStart.y - f1.top) / f1.height - focalV) < 1e-6);

  // Cursor at x=0.98 is clamped inside the zoomed viewport
  const leftBound = Math.max(0, (h.zoom.viewport.left - f1.left) / f1.width);
  const rightBound = Math.min(1, (h.zoom.viewport.right - f1.left) / f1.width);
  assert.ok(h.state.pos.x >= leftBound - 1e-9 && h.state.pos.x <= rightBound + 1e-9);

  // Subsequent parallel translation stays locked in pinch mode (no wheel emitted)
  h.dispatchTouch('touchmove', [[120, 420], [320, 420]]);
  assert.equal(h.sent.filter((m) => m.type === 'wheel').length, 0);

  // Ending pinch emits pointer move and no click
  const beforeEnd = h.pointerEvents.length;
  h.dispatchTouch('touchend', []);
  const endEvents = h.pointerEvents.slice(beforeEnd);
  assert.deepEqual(endEvents.map((e) => e.action), ['move']);
});

test('two-finger scroll locks on parallel travel with inverted wheel deltas', () => {
  const h = createTouchHarness({ initialMode: 'trackpad' });
  h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
  // Parallel move right +10, down +20 (totalSpread = 0, totalTravel > 12)
  h.dispatchTouch('touchmove', [[160, 420], [260, 420]]);
  assert.equal(h.zoom.scale, 1);
  const wheels = h.sent.filter((m) => m.type === 'wheel');
  assert.equal(wheels.length, 1);
  assert.equal(wheels[0].dx, -10);
  assert.equal(wheels[0].dy, -20);

  // Subsequent spread stays locked in scroll mode (does not switch to pinch)
  h.dispatchTouch('touchmove', [[120, 435], [300, 435]]);
  assert.equal(h.zoom.scale, 1);
  const wheels2 = h.sent.filter((m) => m.type === 'wheel');
  assert.equal(wheels2.length, 2);
  assert.equal(wheels2[1].dx === 0, true);
  assert.equal(wheels2[1].dy, -15);
});

test('three-finger pan moves zoomed frame and clamps cursor on touchend', () => {
  const h = createTouchHarness({ initialMode: 'trackpad', initialPos: { x: 0.5, y: 0.5 } });
  h.zoom.zoomAt(2.5, { x: 200, y: 400 });
  const beforeLeft = h.zoom.frame.left;

  h.dispatchTouch('touchstart', [[100, 350], [200, 350], [300, 350]]);
  h.dispatchTouch('touchmove', [[140, 370], [240, 370], [340, 370]]);
  assert.ok(h.zoom.frame.left > beforeLeft, 'expected 3-finger pan to shift frame right');

  const beforeEnd = h.pointerEvents.length;
  h.dispatchTouch('touchend', []);
  assert.deepEqual(h.pointerEvents.slice(beforeEnd).map((e) => e.action), ['move']);
});

test('zoomed trackpad edge movement auto-pans viewport', () => {
  const h = createTouchHarness({ initialMode: 'trackpad', initialPos: { x: 0.5, y: 0.5 } });
  h.zoom.zoomAt(3, { x: 200, y: 400 });
  const initialLeft = h.zoom.frame.left;

  h.dispatchTouch('touchstart', [[200, 400]]);
  // Push cursor toward the right edge of the viewport
  h.dispatchTouch('touchmove', [[380, 400]]);
  assert.ok(h.zoom.frame.left < initialLeft, 'expected zoomed edge auto-pan to shift frame left');
  h.dispatchTouch('touchend', []);
});

test('trackpad tap, move, and 480ms long-press drag', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ initialMode: 'trackpad', initialPos: { x: 0.5, y: 0.5 } });

    // Short tap -> move on start, down+up button 0 on end
    h.dispatchTouch('touchstart', [[200, 400]]);
    clock.advance(100);
    h.dispatchTouch('touchend', []);
    assert.deepEqual(
      h.pointerEvents.map((e) => [e.action, e.button]),
      [['move', 0], ['down', 0], ['up', 0]],
    );
    assert.equal(h.touchCursor.classList.contains('pressed'), true);
    clock.advance(100);
    assert.equal(h.touchCursor.classList.contains('pressed'), false);

    // Move >= 3px before 480ms cancels hold timer and does not click
    h.pointerEvents.length = 0;
    const posBefore = { ...h.state.pos };
    h.dispatchTouch('touchstart', [[200, 400]]);
    clock.advance(200);
    h.dispatchTouch('touchmove', [[220, 400]]);
    clock.advance(400);
    h.dispatchTouch('touchend', []);
    assert.ok(h.state.pos.x > posBefore.x);
    assert.equal(h.pointerEvents.some((e) => e.action === 'down'), false);
    assert.equal(h.state.buttons, 0);

    // Hold >= 480ms enters drag mode, moves while held, releases on touchend
    h.pointerEvents.length = 0;
    h.dispatchTouch('touchstart', [[200, 400]]);
    clock.advance(479);
    assert.equal(h.pointerEvents.some((e) => e.action === 'down'), false);
    clock.advance(1);
    assert.equal(h.state.buttons, 1);
    h.dispatchTouch('touchmove', [[240, 410]]);
    h.dispatchTouch('touchend', []);
    assert.equal(h.state.buttons, 0);
    assert.deepEqual(
      h.pointerEvents.map((e) => [e.action, e.button]),
      [['move', 0], ['down', 0], ['move', 0], ['up', 0]],
    );
  } finally {
    clock.restore();
  }
});

test('direct mode tap and drag emit expected pointer transitions', () => {
  const h = createTouchHarness({ initialMode: 'direct' });
  const f = h.zoom.frame;
  const cx = f.left + f.width * 0.25;
  const cy = f.top + f.height * 0.5;

  // Direct tap
  h.dispatchTouch('touchstart', [[cx, cy]]);
  assert.equal(h.pointerEvents.length, 0);
  h.dispatchTouch('touchend', []);
  assert.deepEqual(h.pointerEvents.map((e) => [e.action, e.button]), [['down', 0], ['up', 0]]);
  assert.ok(Math.abs(h.state.pos.x - 0.25) < 1e-6);

  // Direct drag
  h.pointerEvents.length = 0;
  h.dispatchTouch('touchstart', [[cx, cy]]);
  h.dispatchTouch('touchmove', [[cx + 20, cy + 10]]);
  assert.equal(h.state.buttons, 1);
  h.dispatchTouch('touchend', []);
  assert.equal(h.state.buttons, 0);
  assert.deepEqual(
    h.pointerEvents.map((e) => [e.action, e.button]),
    [['down', 0], ['move', 0], ['up', 0]],
  );
});

test('two-finger tap emits right click (button = 2)', () => {
  const h = createTouchHarness({ initialMode: 'trackpad' });
  h.dispatchTouch('touchstart', [[160, 400], [240, 400]]);
  h.dispatchTouch('touchend', []);
  assert.deepEqual(
    h.pointerEvents.map((e) => [e.action, e.button]),
    [['down', 2], ['up', 2]],
  );
  assert.equal(h.state.buttons, 0);
});

test('touchcancel mid-drag releases button with zero stuck buttons', () => {
  const clock = createFakeClock();
  try {
    // Direct drag interrupted by touchcancel
    const h = createTouchHarness({ initialMode: 'direct' });
    const f = h.zoom.frame;
    h.dispatchTouch('touchstart', [[f.left + 40, f.top + 40]]);
    h.dispatchTouch('touchmove', [[f.left + 70, f.top + 40]]);
    assert.equal(h.state.buttons, 1);
    assert.equal(h.touch.isActive(), true);

    h.dispatchTouch('touchcancel', []);
    assert.equal(h.state.buttons, 0);
    assert.equal(h.touch.isActive(), false);
    assert.equal(h.pointerEvents.at(-1).action, 'up');

    // Trackpad long-press drag interrupted by touchcancel
    h.setMode('trackpad');
    h.pointerEvents.length = 0;
    h.dispatchTouch('touchstart', [[200, 400]]);
    clock.advance(480);
    assert.equal(h.state.buttons, 1);
    h.dispatchTouch('touchcancel', []);
    assert.equal(h.state.buttons, 0);
    assert.equal(h.pointerEvents.at(-1).action, 'up');
  } finally {
    clock.restore();
  }
});

test('2->1 finger lift mid-pinch and mid-scroll causes no accidental click or drag', () => {
  // Mid-pinch
  const h = createTouchHarness({ initialMode: 'trackpad' });
  h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
  h.dispatchTouch('touchmove', [[110, 400], [290, 400]]);
  assert.ok(h.zoom.scale > 1.5);
  // Lift one finger -> still 1 touch remaining
  h.dispatchTouch('touchend', [[110, 400]]);
  assert.equal(h.touch.isActive(), true);
  // Remaining finger moves -> ignored (touches.length !== g.count)
  const scaleBefore = h.zoom.scale;
  h.dispatchTouch('touchmove', [[180, 450]]);
  assert.equal(h.zoom.scale, scaleBefore);
  // Lift last finger -> ends pinch cleanly without clicking
  h.dispatchTouch('touchend', []);
  assert.equal(h.touch.isActive(), false);
  assert.equal(h.pointerEvents.some((e) => e.action === 'down'), false);
  assert.equal(h.state.buttons, 0);

  // Mid-scroll
  h.pointerEvents.length = 0;
  h.sent.length = 0;
  h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
  h.dispatchTouch('touchmove', [[150, 430], [250, 430]]);
  assert.equal(h.sent.filter((m) => m.type === 'wheel').length, 1);
  h.dispatchTouch('touchend', [[150, 430]]);
  h.dispatchTouch('touchmove', [[150, 480]]);
  assert.equal(h.sent.filter((m) => m.type === 'wheel').length, 1);
  h.dispatchTouch('touchend', []);
  assert.equal(h.pointerEvents.some((e) => e.action === 'down'), false);
});

test('viewport resize mid-gesture keeps pinch and cursor clamping safe', () => {
  const h = createTouchHarness({ initialMode: 'trackpad', initialPos: { x: 0.9, y: 0.5 } });
  h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
  h.dispatchTouch('touchmove', [[100, 400], [300, 400]]);
  // Rotate viewport mid-pinch (400x800 -> 800x400)
  h.setStageRect({ left: 0, top: 0, width: 800, height: 400 });
  h.dispatchTouch('touchmove', [[80, 200], [320, 200]]);
  h.dispatchTouch('touchend', []);

  const { frame, viewport } = h.zoom;
  assert.ok(frame && viewport);
  assert.ok(h.state.pos.x >= 0 && h.state.pos.x <= 1);
  assert.ok(h.state.pos.y >= 0 && h.state.pos.y <= 1);
  assert.equal(h.state.buttons, 0);
});

test('trackpadAcceleration scales monotonically with frame width and step size', () => {
  assert.equal(trackpadAcceleration(NaN, 10), 1);
  assert.equal(trackpadAcceleration(1000, 2), 1);
  assert.ok(trackpadAcceleration(1200, 12) > trackpadAcceleration(500, 12));
  assert.ok(trackpadAcceleration(1200, 12) > trackpadAcceleration(1200, 5));
});

test('createDesktopViewport handles fit vs actual pixel scaling and scroll offsets', () => {
  let resizeCb = null;
  globalThis.devicePixelRatio = 2;
  globalThis.window = {
    devicePixelRatio: 2,
    addEventListener() {},
  };
  globalThis.ResizeObserver = class {
    constructor(cb) { resizeCb = cb; }
    observe() {}
  };
  globalThis.matchMedia = () => ({ addEventListener() {} });

  const stageClasses = makeClassList();
  let scrolledTo = null;
  const stage = {
    clientWidth: 1000,
    clientHeight: 600,
    scrollLeft: 0,
    scrollTop: 0,
    classList: stageClasses,
    getBoundingClientRect: () => ({ left: 10, top: 20, width: 1000, height: 600 }),
    scrollTo(x, y) {
      scrolledTo = [x, y];
      this.scrollLeft = x;
      this.scrollTop = y;
    },
  };
  const video = {
    videoWidth: 3840,
    videoHeight: 2160,
    style: {},
    addEventListener() {},
  };
  const extent = { hidden: true, style: {} };
  let hostScale = 2;

  const view = createDesktopViewport(stage, video, extent, () => (hostScale ? 1 / hostScale : 0));
  assert.equal(stageClasses.contains('desk-mode'), true);
  assert.equal(extent.hidden, false);
  assert.equal(view.viewMode, 'fit');

  // Fit mode: min(1000/3840, 600/2160) = 1000/3840 -> 1000 x 562.5
  assert.ok(Math.abs(view.frame.width - 1000) < 1e-6);
  assert.ok(Math.abs(view.frame.height - 562.5) < 1e-6);
  assert.ok(Math.abs(view.frame.left - 10) < 1e-6);
  assert.ok(Math.abs(view.frame.top - (20 + (600 - 562.5) / 2)) < 1e-6);

  // Switch to actual mode with hostScale=2 -> 1920 x 1080
  view.setViewMode('actual');
  assert.equal(view.viewMode, 'actual');
  assert.equal(stageClasses.contains('native-scale'), true);
  assert.deepEqual(scrolledTo, [0, 0]);
  assert.equal(view.frame.width, 1920);
  assert.equal(view.frame.height, 1080);
  assert.equal(extent.style.width, '1920px');
  assert.equal(extent.style.height, '1080px');

  // Scroll offsets shift frame.left and frame.top
  stage.scrollLeft = 120;
  stage.scrollTop = 80;
  assert.equal(view.frame.left, 10 - 120);
  assert.equal(view.frame.top, 20 - 80);

  // Fallback to devicePixelRatio when hostScale is 0
  hostScale = 0;
  globalThis.devicePixelRatio = 1.5;
  resizeCb?.();
  assert.equal(view.frame.width, 3840 / 1.5);
  assert.equal(view.frame.height, 2160 / 1.5);

  // Zero video dimensions produce null frame
  video.videoWidth = 0;
  video.videoHeight = 0;
  resizeCb?.();
  assert.equal(view.frame, null);

  // Switch back to fit mode clears actual-size
  video.videoWidth = 1920;
  video.videoHeight = 1080;
  view.setViewMode('fit');
  assert.equal(stageClasses.contains('native-scale'), false);
  assert.ok(Math.abs(view.frame.width - 1000) < 1e-6);
});

// ----- two-finger flicks between tabs

// Moves a pair of fingers 100 px apart from (x, 400) along `path` ([dx, dy, ms] steps), then
// lifts them one after the other.
function pairStroke(h, clock, path, { liftGapMs = 0 } = {}) {
  let x = 200;
  let y = 400;
  const at = () => [[x - 50, y], [x + 50, y]];
  h.dispatchTouch('touchstart', at());
  for (const [dx, dy, ms] of path) {
    clock.advance(ms);
    x += dx;
    y += dy;
    h.dispatchTouch('touchmove', at());
  }
  h.dispatchTouch('touchend', [at()[0]]);
  clock.advance(liftGapMs);
  h.dispatchTouch('touchend', []);
}

test('flickStep: distance, speed, angle and time limits', () => {
  assert.equal(flickStep(-80, 0, 150), 1, 'left flick shows the next tab');
  assert.equal(flickStep(80, 10, 150), -1, 'right flick shows the previous tab');
  assert.equal(flickStep(-30, 0, 60), 0, 'too short');
  assert.equal(flickStep(-80, 0, FLICK_MAX_MS + 1), 0, 'too long');
  assert.equal(flickStep(-60, 0, 250), 0, 'too slow (0.24 px/ms)');
  assert.equal(flickStep(-80, -45, 120), 0, 'too steep');
  assert.equal(flickStep(0, -300, 80), 0, 'a vertical fling is never a flick');
});

test('a quick sideways flick switches exactly one tab and sends no wheel', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    pairStroke(h, clock, [[-20, 2, 30], [-40, 2, 40], [-40, 0, 40]], { liftGapMs: 30 });
    assert.deepEqual(h.flicks, [1]);
    assert.equal(h.wheels().length, 0, 'no scroll leaked into the app');
    assert.equal(h.pointerEvents.some((e) => e.action === 'down'), false, 'no right-click');
    clock.advance(1000);
    assert.equal(h.wheels().length, 0, 'nothing sent later either');

    pairStroke(h, clock, [[25, 0, 20], [60, 5, 50]]);
    assert.deepEqual(h.flicks, [1, -1]);
    assert.equal(h.wheels().length, 0);
  } finally {
    clock.restore();
  }
});

test('a fast vertical scroll scrolls from the first move and never flicks', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
    clock.advance(16);
    // Slightly diagonal but mostly vertical: 10 across, 30 down.
    h.dispatchTouch('touchmove', [[160, 430], [260, 430]]);
    assert.equal(h.wheels().length, 1, 'wheel sent at once, no delay');
    assert.deepEqual([h.wheels()[0].dx, h.wheels()[0].dy], [-10, -30]);
    clock.advance(16);
    h.dispatchTouch('touchmove', [[100, 600], [200, 600]]);
    assert.equal(h.wheels().length, 2);
    h.dispatchTouch('touchend', []);
    assert.deepEqual(h.flicks, []);
  } finally {
    clock.restore();
  }
});

test('a slow sideways drag scrolls after the flick window, with nothing lost', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
    clock.advance(100);
    h.dispatchTouch('touchmove', [[135, 400], [235, 400]]);
    clock.advance(100);
    h.dispatchTouch('touchmove', [[120, 401], [220, 401]]);
    assert.equal(h.wheels().length, 0, 'held while it could still be a flick');
    // The flick window ends while the fingers rest: the held deltas go out.
    clock.advance(FLICK_MAX_MS);
    assert.equal(h.wheels().length, 1);
    assert.deepEqual([h.wheels()[0].dx, h.wheels()[0].dy], [30, -1]);
    h.dispatchTouch('touchmove', [[110, 401], [210, 401]]);
    assert.equal(h.wheels().length, 2);
    assert.equal(h.wheels()[1].dx, 10);
    h.dispatchTouch('touchend', []);
    assert.deepEqual(h.flicks, []);
  } finally {
    clock.restore();
  }
});

test('a short sideways nudge that lifts scrolls instead of switching tabs', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    pairStroke(h, clock, [[-14, 0, 20], [-10, 0, 20]]);
    assert.deepEqual(h.flicks, []);
    assert.equal(h.wheels().length, 1);
    assert.equal(h.wheels()[0].dx, 24);
  } finally {
    clock.restore();
  }
});

test('a sideways start that turns steep becomes a scroll at once', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
    clock.advance(20);
    h.dispatchTouch('touchmove', [[135, 402], [235, 402]]);
    assert.equal(h.wheels().length, 0);
    clock.advance(20);
    h.dispatchTouch('touchmove', [[130, 440], [230, 440]]);
    // The held part, then this move: together the whole travel.
    assert.equal(h.wheels().length, 2);
    const total = h.wheels().reduce((sum, m) => [sum[0] + m.dx, sum[1] + m.dy], [0, 0]);
    assert.deepEqual(total, [20, -40]);
    h.dispatchTouch('touchend', []);
    assert.deepEqual(h.flicks, []);
  } finally {
    clock.restore();
  }
});

test('pinch still zooms and flicks stay off while a display is shared', () => {
  const clock = createFakeClock();
  try {
    const h = createTouchHarness({ flicksOn: true, now: clock.now });
    h.dispatchTouch('touchstart', [[150, 400], [250, 400]]);
    clock.advance(30);
    h.dispatchTouch('touchmove', [[100, 400], [300, 400]]);
    h.dispatchTouch('touchend', []);
    assert.ok(h.zoom.scale > 1.9);
    assert.deepEqual(h.flicks, []);

    h.setFlicks(false);
    pairStroke(h, clock, [[-20, 0, 30], [-60, 0, 40]]);
    assert.deepEqual(h.flicks, []);
    assert.equal(h.wheels().length, 2, 'without flicks a sideways move scrolls at once');
  } finally {
    clock.restore();
  }
});

test('a scroll glides on only when its fingers lift while moving fast enough', async () => {
  const { glideSpeed, glideStep } = await import('../src/input/touch-gestures.js');
  const fast = [{ at: 0, x: 0, y: 0 }, { at: 16, x: 0, y: -12 }, { at: 32, x: 0, y: -26 }, { at: 48, x: 0, y: -40 }];
  const speed = glideSpeed(fast, 50);
  assert.ok(Math.abs(speed.vy - -40 / 48) < 1e-9);
  assert.equal(speed.vx, 0);
  // Fingers that rested before lifting, a slow scroll, a single step and no scroll at all.
  assert.equal(glideSpeed(fast, 200), null);
  assert.equal(glideSpeed([{ at: 0, x: 0, y: 0 }, { at: 100, x: 0, y: -10 }], 100), null);
  assert.equal(glideSpeed([{ at: 0, x: 0, y: -30 }], 5), null);
  assert.equal(glideSpeed([], 5), null);
  // Only the last 100 ms count: an early burst does not carry a scroll that slowed down.
  const slowed = [{ at: 0, x: 0, y: 0 }, { at: 20, x: 0, y: -300 }, { at: 200, x: 0, y: -301 }, { at: 280, x: 0, y: -303 }];
  assert.equal(glideSpeed(slowed, 290), null);
});

test('a glide slows down, covers a bounded distance and stops', async () => {
  const { glideStep } = await import('../src/input/touch-gestures.js');
  let speed = { vx: 0, vy: -1 };
  let travelled = 0;
  let steps = 0;
  while (speed) {
    const step = glideStep(speed, 16);
    assert.ok(step.dy < 0 && step.dx === 0);
    if (step.speed) assert.ok(Math.abs(step.speed.vy) < Math.abs(speed.vy));
    travelled += step.dy;
    speed = step.speed;
    steps += 1;
    assert.ok(steps < 200);
  }
  // 1 px/ms decaying with a 325 ms time constant covers at most 325 px.
  assert.ok(travelled < -250 && travelled > -325);
});
