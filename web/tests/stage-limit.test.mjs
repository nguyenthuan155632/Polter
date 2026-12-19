import test from 'node:test';
import assert from 'node:assert/strict';
import {
  LIMIT_DELAY_MS,
  LIMIT_GAP_MS,
  createLimitKeeper,
  fittedSize,
  stageLimit,
  wantedLimit,
  worthSending,
} from '../src/display/stage-limit.js';
import { desktopLimit } from '../src/transport/local-offer.js';

const FULL = { maxWidth: 3024, maxHeight: 1964 };
const RETINA = { pixelWidth: 3024, pixelHeight: 1964 };

test('the stage limit is the stage in even device pixels, within 320 and the full limit', () => {
  assert.deepEqual(stageLimit({ width: 1000, height: 700, density: 2, full: FULL }), { maxWidth: 2000, maxHeight: 1400 });
  // Odd device pixels round down to even.
  assert.deepEqual(stageLimit({ width: 1001, height: 700.4, density: 1.5, full: FULL }), { maxWidth: 1502, maxHeight: 1050 });
  // Never larger than the offer's limit, never below 320.
  assert.deepEqual(stageLimit({ width: 2000, height: 100, density: 2, full: FULL }), { maxWidth: 3024, maxHeight: 320 });
  assert.equal(stageLimit({ width: 0, height: 700, density: 2, full: FULL }), null);
  assert.equal(stageLimit({ width: 1000, height: 700, density: 2, full: null }), null);
});

test('only a fitted whole display on a desktop asks for the stage size', () => {
  const common = { stage: { width: 800, height: 600 }, density: 2, full: FULL };
  assert.deepEqual(wantedLimit({ ...common, mode: 'fit' }), { maxWidth: 1600, maxHeight: 1200 });
  // Actual size (scrolled) keeps the full picture.
  assert.deepEqual(wantedLimit({ ...common, mode: 'actual' }), FULL);
  // A shared window keeps its own fit, under the full limit.
  assert.deepEqual(wantedLimit({ ...common, mode: 'fit', windowShared: true }), FULL);
  // Touch screens keep the offer's limit.
  assert.equal(wantedLimit({ ...common, mode: 'fit', touchUi: true }), null);
});

test('the fitted size scales the source down only', () => {
  assert.deepEqual(fittedSize({ maxWidth: 1600, maxHeight: 1200 }, RETINA), { width: 1600, height: 1964 * (1600 / 3024) });
  assert.deepEqual(fittedSize({ maxWidth: 4000, maxHeight: 4000 }, RETINA), { width: 3024, height: 1964 });
  assert.deepEqual(fittedSize({ maxWidth: 1600, maxHeight: 1200 }, null), { width: 1600, height: 1200 });
});

test('small changes are not asked for; a return to the full limit always is', () => {
  const sent = { maxWidth: 2000, maxHeight: 1400 };
  assert.equal(worthSending(null, sent, RETINA, FULL), true);
  assert.equal(worthSending(sent, null, RETINA, FULL), false);
  assert.equal(worthSending(sent, { ...sent }, RETINA, FULL), false);
  // 5% wider: under the slack.
  assert.equal(worthSending(sent, { maxWidth: 2100, maxHeight: 1470 }, RETINA, FULL), false);
  // 10% narrower: asked for.
  assert.equal(worthSending(sent, { maxWidth: 1800, maxHeight: 1260 }, RETINA, FULL), true);
  // Taller only, while the width decides the fit: the picture stays, nothing to ask.
  assert.equal(worthSending(sent, { maxWidth: 2000, maxHeight: 1800 }, RETINA, FULL), false);
  // 4% short of the full size, then the full size: asked for.
  assert.equal(worthSending({ maxWidth: 2904, maxHeight: 1886 }, FULL, RETINA, FULL), true);
  // Already showing the whole source: a larger box changes nothing.
  assert.equal(worthSending({ maxWidth: 3024, maxHeight: 1964 }, { maxWidth: 3840, maxHeight: 2160 }, RETINA, null), false);
});

test('the desktop limit is the screen in even device pixels', () => {
  const saved = { window: globalThis.window, screen: globalThis.screen };
  try {
    globalThis.window = { devicePixelRatio: 2 };
    globalThis.screen = { width: 1512, height: 982 };
    assert.deepEqual(desktopLimit(), { maxWidth: 3024, maxHeight: 1964 });
    globalThis.screen = { width: 100, height: 982 };
    assert.equal(desktopLimit(), null);
  } finally {
    globalThis.window = saved.window;
    globalThis.screen = saved.screen;
  }
});

function fakeClock() {
  let time = 0;
  let nextId = 1;
  const pending = new Map();
  return {
    now: () => time,
    timers: {
      setTimeout(fn, ms) {
        const id = nextId++;
        pending.set(id, { fn, at: time + ms });
        return id;
      },
      clearTimeout(id) {
        pending.delete(id);
      },
    },
    async advance(ms) {
      const end = time + ms;
      for (;;) {
        const due = [...pending].filter(([, { at }]) => at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        pending.delete(due[0]);
        time = due[1].at;
        due[1].fn();
        await new Promise((resolve) => setImmediate(resolve));
      }
      time = end;
    },
  };
}

function keeperRig() {
  const clock = fakeClock();
  const state = { stage: { width: 1512, height: 982 }, mode: 'fit', failing: false };
  const sent = [];
  const keeper = createLimitKeeper({
    read: () => ({
      limit: wantedLimit({ mode: state.mode, stage: state.stage, density: 2, full: FULL }),
      source: RETINA,
      full: FULL,
    }),
    send: async (limit) => {
      if (state.failing) throw new Error('gone');
      sent.push(limit);
    },
    now: clock.now,
    timers: clock.timers,
  });
  return { clock, state, sent, keeper };
}

test('the limit is asked for once the stage has stopped changing', async () => {
  const { clock, state, sent, keeper } = keeperRig();
  keeper.start(FULL);
  await clock.advance(LIMIT_DELAY_MS);
  // The stage fills the screen: the offer's limit holds, nothing to ask.
  assert.deepEqual(sent, []);

  // The window is dragged smaller for two seconds, a change every 50 ms: nothing yet.
  for (let step = 1; step <= 40; step += 1) {
    state.stage = { width: 1512 - step * 15, height: 982 - step * 10 };
    keeper.poke();
    await clock.advance(50);
  }
  assert.deepEqual(sent, []);
  await clock.advance(LIMIT_DELAY_MS);
  assert.deepEqual(sent, [{ maxWidth: 1824, maxHeight: 1164 }]);

  // Nothing changed: nothing more.
  keeper.poke();
  await clock.advance(5000);
  assert.equal(sent.length, 1);

  // Actual size wants the full picture back.
  state.mode = 'actual';
  keeper.poke();
  await clock.advance(LIMIT_DELAY_MS);
  assert.deepEqual(sent.at(-1), FULL);
});

test('requests are at least a second apart, and a refused one is asked again', async () => {
  const { clock, state, sent, keeper } = keeperRig();
  keeper.start(FULL);
  state.stage = { width: 800, height: 600 };
  keeper.poke();
  await clock.advance(LIMIT_DELAY_MS);
  assert.equal(sent.length, 1);

  state.stage = { width: 1200, height: 800 };
  keeper.poke();
  await clock.advance(LIMIT_DELAY_MS);
  assert.equal(sent.length, 1, 'too soon after the previous request');
  await clock.advance(LIMIT_GAP_MS - LIMIT_DELAY_MS);
  assert.equal(sent.length, 2);

  state.failing = true;
  state.stage = { width: 700, height: 500 };
  keeper.poke();
  await clock.advance(LIMIT_GAP_MS);
  assert.equal(sent.length, 2);
  state.failing = false;
  keeper.poke();
  await clock.advance(LIMIT_GAP_MS);
  assert.deepEqual(sent.at(-1), { maxWidth: 1400, maxHeight: 1000 });
});

test('no request before a session starts or after it stops', async () => {
  const { clock, state, sent, keeper } = keeperRig();
  state.stage = { width: 800, height: 600 };
  keeper.poke();
  await clock.advance(5000);
  assert.deepEqual(sent, []);
  keeper.start(FULL);
  keeper.stop();
  await clock.advance(5000);
  assert.deepEqual(sent, []);
});
