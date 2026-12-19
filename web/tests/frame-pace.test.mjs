import assert from 'node:assert/strict';
import test from 'node:test';
import { createPaceTally, paceLine, watchFramePace } from '../src/ui/frame-pace.js';

test('frames shown, the gaps between them and the wait to the screen are averaged per reading', () => {
  const tally = createPaceTally();
  tally.note({ expectedDisplayTime: 1000, receiveTime: 980 });
  tally.note({ expectedDisplayTime: 1016, receiveTime: 1000 });
  tally.note({ expectedDisplayTime: 1066, receiveTime: 1042 });
  assert.deepEqual(tally.read(), { shown: 3, gapMs: 33, worstGapMs: 50, toScreenMs: 20 });
  // The next reading starts over but still measures its first gap from the last frame.
  tally.note({ expectedDisplayTime: 1082 });
  assert.deepEqual(tally.read(), { shown: 1, gapMs: 16, worstGapMs: 16, toScreenMs: null });
  assert.deepEqual(tally.read(), { shown: 0, gapMs: null, worstGapMs: null, toScreenMs: null });
});

test('a pause is forgotten, and frames without a time are not counted', () => {
  const tally = createPaceTally();
  tally.note({ expectedDisplayTime: 1000 });
  tally.forget();
  tally.note({});
  tally.note({ presentationTime: 9000 });
  assert.deepEqual(tally.read(), { shown: 1, gapMs: null, worstGapMs: null, toScreenMs: null });
});

test('the badge line leaves out what was not measured', () => {
  assert.equal(paceLine({ shown: 58, gapMs: 17, worstGapMs: 42, toScreenMs: 23 }), '58 shown · gap 17/42 ms · 23 ms to screen');
  assert.equal(
    paceLine({ shown: 30, gapMs: 33, worstGapMs: 50, toScreenMs: 80 }, { bufferMs: 12, decodeMs: 61 }),
    '30 shown · gap 33/50 ms · 80 ms to screen (buffer 12, decode 61)',
  );
  assert.equal(paceLine({ shown: 1, gapMs: null, worstGapMs: null, toScreenMs: null }), '1 shown');
});

test('the watch counts only while started and reads null without frame callbacks', () => {
  assert.equal(watchFramePace({}).read(), null);
  let callback = null;
  let cancelled = 0;
  const video = {
    requestVideoFrameCallback: (fn) => ((callback = fn), 7),
    cancelVideoFrameCallback: () => void cancelled++,
  };
  const watch = watchFramePace(video);
  assert.equal(watch.read(), null);
  watch.start();
  callback(0, { expectedDisplayTime: 10 });
  callback(0, { expectedDisplayTime: 30 });
  assert.equal(watch.read().shown, 2);
  watch.stop();
  assert.equal(cancelled, 1);
  assert.equal(watch.read(), null);
});
