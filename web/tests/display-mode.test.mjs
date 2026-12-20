import test from 'node:test';
import assert from 'node:assert/strict';
import { measureViewerScreen, matchTargetFor } from '../src/display/resolution.js';

function withViewerEnv(env, fn) {
  const prev = {
    window: globalThis.window,
    document: globalThis.document,
    screen: globalThis.screen,
  };
  const stage = env.stage ?? null;
  globalThis.screen = env.screen ?? { width: 1920, height: 1080 };
  globalThis.document = {
    fullscreenElement: env.fullscreenElement ?? null,
    getElementById: (id) => (id === 'remote-stage' ? stage : null),
  };
  globalThis.window = {
    devicePixelRatio: env.dpr ?? 1,
    innerWidth: env.innerWidth ?? 0,
    innerHeight: env.innerHeight ?? 0,
    outerHeight: env.outerHeight ?? 0,
    matchMedia: (query) => ({
      matches: Boolean(env.displayModeFullscreen && query === '(display-mode: fullscreen)'),
    }),
  };
  try {
    return fn();
  } finally {
    globalThis.window = prev.window;
    globalThis.document = prev.document;
    globalThis.screen = prev.screen;
  }
}

test('notched MacBook fullscreen uses usable stage size for macOS and Windows hosts', () => {
  const stage = { getBoundingClientRect: () => ({ width: 1280, height: 800 }) };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: { getBoundingClientRect: () => ({ width: 1280, height: 800 }) },
      stage,
    },
    () => {
      assert.deepEqual(measureViewerScreen(), { width: 1280, height: 800 });
      assert.deepEqual(matchTargetFor('macos'), { width: 1280, height: 800, hiDPI: true });
      assert.deepEqual(matchTargetFor('macos', { hiDPI: false }), { width: 1280, height: 800, hiDPI: false });
      assert.deepEqual(matchTargetFor('windows'), { width: 2560, height: 1600, hiDPI: false });
    },
  );
});

test('external 1920x1080 display fullscreen preserves full dimensions at 1x', () => {
  const stage = { getBoundingClientRect: () => ({ width: 1920, height: 1080 }) };
  withViewerEnv(
    {
      screen: { width: 1920, height: 1080 },
      dpr: 1,
      fullscreenElement: stage,
      stage,
    },
    () => {
      assert.deepEqual(matchTargetFor('macos'), { width: 1920, height: 1080, hiDPI: false });
      assert.deepEqual(matchTargetFor('windows'), { width: 1920, height: 1080, hiDPI: false });
    },
  );
});

test('windowed mode uses screen dimensions instead of arbitrary window size', () => {
  const stage = { getBoundingClientRect: () => ({ width: 1000, height: 700 }) };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: null,
      stage,
    },
    () => {
      assert.deepEqual(matchTargetFor('macos'), { width: 1280, height: 832, hiDPI: true });
      assert.deepEqual(matchTargetFor('windows'), { width: 2560, height: 1664, hiDPI: false });
    },
  );
});

test('fullscreen stage measurement is immune to actualPixels scrollbars', () => {
  const stage = {
    clientWidth: 1268,
    clientHeight: 800,
    getBoundingClientRect: () => ({ width: 1280, height: 800 }),
  };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: stage,
      stage,
    },
    () => {
      assert.deepEqual(measureViewerScreen(), { width: 1280, height: 800 });
    },
  );
});

test('native OS fullscreen uses stage only when browser chrome is absent', () => {
  const stage = { getBoundingClientRect: () => ({ width: 1280, height: 800 }) };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: null,
      displayModeFullscreen: true,
      outerHeight: 800,
      innerHeight: 800,
      stage,
    },
    () => {
      assert.deepEqual(matchTargetFor('macos'), { width: 1280, height: 800, hiDPI: true });
    },
  );

  const tabbedStage = { getBoundingClientRect: () => ({ width: 1280, height: 713 }) };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: null,
      displayModeFullscreen: true,
      outerHeight: 800,
      innerHeight: 713,
      stage: tabbedStage,
    },
    () => {
      assert.deepEqual(matchTargetFor('macos'), { width: 1280, height: 832, hiDPI: true });
    },
  );
});

test('zero-sized stage falls back cleanly to fullscreenElement, inner size, or screen', () => {
  const zeroStage = { getBoundingClientRect: () => ({ width: 0, height: 0 }) };
  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: { getBoundingClientRect: () => ({ width: 1280, height: 800 }) },
      stage: zeroStage,
    },
    () => {
      assert.deepEqual(measureViewerScreen(), { width: 1280, height: 800 });
    },
  );

  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: { getBoundingClientRect: () => ({ width: 0, height: 0 }) },
      innerWidth: 1280,
      innerHeight: 800,
      stage: zeroStage,
    },
    () => {
      assert.deepEqual(measureViewerScreen(), { width: 1280, height: 800 });
    },
  );

  withViewerEnv(
    {
      screen: { width: 1280, height: 832 },
      dpr: 2,
      fullscreenElement: { getBoundingClientRect: () => ({ width: 0, height: 0 }) },
      innerWidth: 0,
      innerHeight: 0,
      stage: zeroStage,
    },
    () => {
      assert.deepEqual(measureViewerScreen(), { width: 1280, height: 832 });
    },
  );
});

const { actualSizeRatio, createDesktopViewport } = await import('../src/display/desktop-viewport.js');

test('actual size is host points per video pixel, whatever size the stream is sent at', () => {
  const display = { width: 1512, height: 982 };
  // The native stream: exactly one host point per CSS pixel.
  assert.equal(actualSizeRatio({ shown: display, pixelsPerPoint: 2, videoWidth: 3024, videoHeight: 1964 }), 0.5);
  // A stream lowered to 2/3 (or by the viewer's limit) is drawn larger, at the same size on screen.
  const lowered = actualSizeRatio({ shown: display, pixelsPerPoint: 2, videoWidth: 2016, videoHeight: 1310 });
  assert.equal(2016 * lowered, 1512);
  // Even rounding of an odd native size still counts as the native stream.
  assert.equal(actualSizeRatio({ shown: { width: 1511, height: 981 }, pixelsPerPoint: 2, videoWidth: 3022, videoHeight: 1962 }), 0.5);
  // A shared window, by its own points.
  assert.equal(actualSizeRatio({ shown: { width: 800, height: 600 }, pixelsPerPoint: 2, videoWidth: 1200, videoHeight: 900 }), 800 / 1200);
  // Points of another shape (a window record not yet updated): the host's backing scale.
  assert.equal(actualSizeRatio({ shown: { width: 800, height: 600 }, pixelsPerPoint: 2, videoWidth: 1000, videoHeight: 900 }), 0.5);
  // Nothing known.
  assert.equal(actualSizeRatio({ shown: null, pixelsPerPoint: 0, videoWidth: 1000, videoHeight: 900 }), 0);
  assert.equal(actualSizeRatio({ shown: display, pixelsPerPoint: 2, videoWidth: 0, videoHeight: 0 }), 0.5);
});

test('a picture at actual size keeps its size on screen when the stream gets smaller', () => {
  let relayout = null;
  const saved = { window: globalThis.window, ratio: globalThis.devicePixelRatio, observer: globalThis.ResizeObserver, media: globalThis.matchMedia };
  globalThis.devicePixelRatio = 2;
  globalThis.window = { devicePixelRatio: 2, addEventListener() {} };
  globalThis.ResizeObserver = class {
    constructor(callback) {
      relayout = callback;
    }
    observe() {}
  };
  globalThis.matchMedia = () => ({ addEventListener() {} });
  try {
    const classes = new Set();
    const stage = {
      clientWidth: 1000,
      clientHeight: 600,
      scrollLeft: 0,
      scrollTop: 0,
      classList: { add: (name) => classes.add(name), toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) },
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 1000, height: 600 }),
      scrollTo() {},
    };
    const video = { videoWidth: 3024, videoHeight: 1964, style: {}, addEventListener() {} };
    const display = { width: 1512, height: 982, pixelWidth: 3024, pixelHeight: 1964 };
    const ratio = (videoWidth, videoHeight) =>
      actualSizeRatio({ shown: display, pixelsPerPoint: display.pixelWidth / display.width, videoWidth, videoHeight });
    const view = createDesktopViewport(stage, video, { style: {} }, ratio);
    view.setViewMode('actual');
    assert.equal(view.frame.width, 1512);

    video.videoWidth = 2016;
    video.videoHeight = 1310;
    relayout();
    assert.equal(view.frame.width, 1512);
    assert.ok(Math.abs(view.frame.height - 982) < 1);
  } finally {
    Object.assign(globalThis, { window: saved.window, devicePixelRatio: saved.ratio, ResizeObserver: saved.observer, matchMedia: saved.media });
  }
});

test('a Linux host is matched in device pixels without HiDPI, like a Windows host', () => {
  withViewerEnv({ screen: { width: 1280, height: 800 }, dpr: 2 }, () => {
    assert.deepEqual(matchTargetFor('linux'), { width: 2560, height: 1600, hiDPI: false });
    assert.deepEqual(matchTargetFor('linux', { hiDPI: true }), { width: 2560, height: 1600, hiDPI: false });
  });
});
