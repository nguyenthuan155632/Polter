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
