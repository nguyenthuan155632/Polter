import assert from 'node:assert/strict';
import test from 'node:test';
import { createQuietWatch, watchUserActivity } from '../src/ui/quiet-watch.js';

const busy = { frames: 12, bytes: 20000 };
const still = { frames: 2, bytes: 600 };

function feed(watch, seconds, reading) {
  let triggers = 0;
  for (let i = 0; i < seconds; i += 1) if (watch.sample(reading).trigger) triggers += 1;
  return triggers;
}

test('a long job that goes still is told once', () => {
  const watch = createQuietWatch();
  assert.equal(feed(watch, 20, busy), 0);
  assert.equal(feed(watch, 4, still), 0);
  assert.equal(feed(watch, 1, still), 1);
  assert.equal(feed(watch, 30, still), 0);
});

test('a short burst, a blinking caret and a still screen are not jobs', () => {
  const watch = createQuietWatch();
  assert.equal(feed(watch, 5, busy) + feed(watch, 10, still), 0);
  assert.equal(feed(watch, 120, { frames: 3, bytes: 900 }), 0);
  assert.equal(feed(watch, 60, { frames: 0, bytes: 0 }), 0);
});

test('short pauses inside a job do not end it, and few large frames count as work', () => {
  const watch = createQuietWatch();
  let told = 0;
  for (let round = 0; round < 6; round += 1) told += feed(watch, 3, { frames: 1, bytes: 40000 }) + feed(watch, 3, still);
  assert.equal(told, 0);
  assert.equal(feed(watch, 5, still), 1);
});

test('what the user causes is not a job, and a user who watched the end is not told', () => {
  const watch = createQuietWatch();
  assert.equal(feed(watch, 60, { ...busy, userActive: true }) + feed(watch, 10, still), 0);
  assert.equal(feed(watch, 20, busy) + feed(watch, 2, still), 0);
  assert.equal(feed(watch, 1, { ...still, userActive: true }) + feed(watch, 10, still), 0);
});

test('the user counts as active for a moment after each event', () => {
  const listeners = [];
  let clock = 0;
  const active = watchUserActivity({ addEventListener: (type, fn) => listeners.push(fn) }, () => clock);
  assert.equal(active(), false);
  listeners[0]();
  clock = 2000;
  assert.equal(active(), true);
  clock = 3000;
  assert.equal(active(), false);
});

test('work shows after two busy seconds and stops after two still ones', async () => {
  const { createWorkWatch } = await import('../src/ui/quiet-watch.js');
  const watch = createWorkWatch();
  const run = (readings) => readings.map((reading) => watch.sample(reading));
  assert.deepEqual(run([busy, busy, busy, still, busy, still, still, still]), [false, true, true, true, true, true, false, false]);
  // The user's own scrolling neither starts nor ends it.
  assert.deepEqual(run([{ ...busy, userActive: true }, { ...busy, userActive: true }, busy]), [false, false, false]);
  assert.equal(watch.sample(busy), true);
  assert.equal(watch.sample({ ...still, userActive: true }), true);
  watch.reset();
  assert.equal(watch.sample(still), false);
});
