import assert from 'node:assert/strict';
import test from 'node:test';
import { JOB_RULE, alertFor, createQuietWatch, createWorkWatch, secondKind, watchUserActivity } from '../src/ui/quiet-watch.js';
import { StreamMeter } from '../src/ui/stream-meter.js';

// One second of the received stream, as the stats badge reads it.
const busy = { frames: 12, bytes: 20000 };
const still = { frames: 0, bytes: 0 };
const caret = { frames: 1, bytes: 400 };
const clock = { frames: 1, bytes: 900 };
/** A key frame or the host's full-size still picture: one large frame. */
const keyFrame = { frames: 1, bytes: 90000 };
/** The answer to a key frame this browser asked for (a picture loss report). */
const askedKeyFrame = { frames: 2, bytes: 120000, keyAsks: 1 };
const spinner = { frames: 8, bytes: 2500 };

/**
 * Feeds a trace to a watch, one sample a second (`at` in ms, from `start`). A trace is a list of
 * [count, reading] runs. Answers the samples' verdicts, with the second each came at.
 */
function play(watch, trace, { start = 0, visible = true } = {}) {
  const verdicts = [];
  let at = start;
  for (const [count, reading] of trace) {
    for (let i = 0; i < count; i += 1) {
      at += 1000;
      verdicts.push({ second: at / 1000, ...watch.sample({ visible, at, ...reading }) });
    }
  }
  return verdicts;
}
const triggers = (verdicts) => verdicts.filter((verdict) => verdict.trigger);

test('a second is busy with many frames or a few heavy ones; a lone large frame is not work', () => {
  assert.equal(secondKind(busy), 'busy');
  assert.equal(secondKind(spinner), 'busy');
  assert.equal(secondKind({ frames: 3, bytes: 7000 }), 'busy');
  assert.equal(secondKind(keyFrame), 'still');
  assert.equal(secondKind({ frames: 2, bytes: 60000 }), 'still');
  assert.equal(secondKind(caret), 'still');
  assert.equal(secondKind(still), 'still');
  assert.equal(secondKind(askedKeyFrame), 'unknown');
  assert.equal(secondKind({ ...busy, keyAsks: 1 }), 'unknown');
  assert.equal(secondKind({ frames: NaN, bytes: undefined }), 'still');
});

test('a long job that goes still is told once, after the still seconds', () => {
  const watch = createQuietWatch();
  const verdicts = play(watch, [[30, busy], [JOB_RULE.STILL_SECONDS + 30, still]]);
  const told = triggers(verdicts);
  assert.equal(told.length, 1);
  assert.equal(told[0].second, 30 + JOB_RULE.STILL_SECONDS);
  assert.equal(told[0].busy, 30);
  assert.equal(told[0].ranSeconds, 30);
  assert.equal(told[0].quietSeconds, JOB_RULE.STILL_SECONDS);
  assert.equal(verdicts[JOB_RULE.START_RUN - 1].event, 'start');
});

test('a build that prints in bursts with pauses of several seconds is one job', () => {
  const watch = createQuietWatch();
  const bursts = [];
  for (let round = 0; round < 8; round += 1) bursts.push([4, busy], [JOB_RULE.STILL_SECONDS - 2, still]);
  const verdicts = play(watch, [...bursts, [JOB_RULE.STILL_SECONDS, still]]);
  const told = triggers(verdicts);
  assert.equal(told.length, 1);
  assert.equal(told[0].busy, 32);
  // Told once the last burst has been followed by the full still time.
  const lastBusy = 8 * (4 + JOB_RULE.STILL_SECONDS - 2) - (JOB_RULE.STILL_SECONDS - 2);
  assert.equal(told[0].second, lastBusy + JOB_RULE.STILL_SECONDS);
});

test('a short job, a blinking caret, a clock, a still screen and its repeats are not jobs', () => {
  const watch = createQuietWatch();
  const verdicts = play(watch, [
    [JOB_RULE.LONG_JOB_SECONDS - 1, busy],
    [JOB_RULE.STILL_SECONDS, still],
    [300, caret],
    [300, clock],
    [60, still],
  ]);
  assert.equal(triggers(verdicts).length, 0);
  assert.ok(verdicts.some((verdict) => verdict.event === 'short'));
  // The host's still picture at full size and the key frames it repeats: every few seconds.
  const repeats = [];
  for (let i = 0; i < 60; i += 1) repeats.push([1, keyFrame], [2, caret]);
  assert.equal(triggers(play(watch, repeats, { start: 1e6 })).length, 0);
});

test('busy seconds scattered among still ones never start a job', () => {
  const watch = createQuietWatch();
  const trace = [];
  for (let i = 0; i < 100; i += 1) trace.push([JOB_RULE.START_RUN - 1, busy], [1, still]);
  trace.push([30, still]);
  const verdicts = play(watch, trace);
  assert.equal(triggers(verdicts).length, 0);
  assert.equal(verdicts.filter((verdict) => verdict.event === 'start').length, 0);
});

test('typing and the screen changes it causes are not a job', () => {
  const watch = createQuietWatch();
  // The user types for a minute; each key echoes and the screen scrolls.
  const verdicts = play(watch, [[60, { ...busy, userActive: true }], [2, busy], [30, still]]);
  assert.equal(triggers(verdicts).length, 0);
  assert.equal(verdicts.filter((verdict) => verdict.event === 'start').length, 0);
});

test('a user who touches the still screen saw the end and is not told', () => {
  const watch = createQuietWatch();
  const verdicts = play(watch, [[40, busy], [3, still], [1, { ...still, userActive: true }], [30, still]]);
  assert.equal(triggers(verdicts).length, 0);
  assert.ok(verdicts.some((verdict) => verdict.event === 'user'));
});

test('touches while the job runs do not count, nor end it', () => {
  const watch = createQuietWatch();
  const verdicts = play(watch, [[10, busy], [5, { ...busy, userActive: true }], [15, busy], [JOB_RULE.STILL_SECONDS, still]]);
  const told = triggers(verdicts);
  assert.equal(told.length, 1);
  assert.equal(told[0].busy, 25);
});

test('key frames asked for neither start a job nor keep one going', () => {
  const watch = createQuietWatch();
  // A starved hidden receiver asks for a key frame every three seconds.
  const loop = [];
  for (let i = 0; i < 40; i += 1) loop.push([1, askedKeyFrame], [2, still]);
  assert.equal(triggers(play(watch, loop)).length, 0);
  // Asked key frames inside a still stretch do not reset its count.
  const job = play(createQuietWatch(), [[25, busy], [4, still], [1, askedKeyFrame], [6, still]]);
  assert.equal(triggers(job).length, 1);
});

test('going to the background neither ends a running job nor fakes its end', () => {
  const watch = createQuietWatch();
  // On screen for 25 busy seconds, then hidden: the keyboard closes and the picture changes size.
  play(watch, [[25, busy]]);
  watch.noteVisibility();
  const hidden = play(watch, [[2, keyFrame], [1, still], [20, busy], [JOB_RULE.STILL_SECONDS, still]], {
    start: 25000,
    visible: false,
  });
  const told = triggers(hidden);
  assert.equal(told.length, 1);
  assert.equal(told[0].seen, false);
  assert.equal(told[0].busy, 45);
  assert.equal(alertFor(told[0], { inShell: true, visible: false }), 'notify');
});

test('a job that ended on screen just before the app was hidden is not a notification', () => {
  const watch = createQuietWatch();
  // The user watched a long job end, then left the app three seconds later.
  play(watch, [[40, busy], [3, still]]);
  watch.noteVisibility();
  const hidden = play(watch, [[30, still]], { start: 43000, visible: false });
  const told = triggers(hidden);
  assert.equal(told.length, 1);
  assert.equal(told[0].seen, true);
  assert.equal(alertFor(told[0], { inShell: true, visible: false }), 'none');
});

test('the changes of the moment the page is hidden or shown are not read', () => {
  const watch = createQuietWatch();
  watch.noteVisibility();
  // Without the grace these three busy seconds would start a job that the stillness then ends.
  const verdicts = play(watch, [[JOB_RULE.GRACE_SAMPLES, busy], [60, still]], { visible: false });
  assert.equal(verdicts.filter((verdict) => verdict.event === 'start').length, 0);
});

test('a page that stopped sampling forgets the job instead of guessing its end', () => {
  const watch = createQuietWatch();
  play(watch, [[30, busy]]);
  // The hidden page's timers stopped for three minutes; when they run again the screen is still.
  const after = play(watch, [[30, still]], { start: 30000 + 180000, visible: false });
  assert.equal(triggers(after).length, 0);
  assert.equal(after[0].event, 'gap');
});

test('the app ticks keep a hidden page sampling: a background job is told once', () => {
  const watch = createQuietWatch();
  // Hidden from the start, sampled by the app's ticks every second.
  watch.noteVisibility();
  const verdicts = play(watch, [[5, still], [120, busy], [JOB_RULE.STILL_SECONDS, still], [60, still]], { visible: false });
  const told = triggers(verdicts);
  assert.equal(told.length, 1);
  assert.equal(alertFor(told[0], { inShell: true, visible: false }), 'notify');
});

test('a video playing, then paused, counts as a long job (the rule cannot tell)', () => {
  const watch = createQuietWatch();
  const verdicts = play(watch, [[60, { frames: 30, bytes: 400000 }], [JOB_RULE.STILL_SECONDS, still]]);
  assert.equal(triggers(verdicts).length, 1);
});

test('how a finished job is told', () => {
  const done = { trigger: true, seen: false };
  assert.equal(alertFor(done, { inShell: true, visible: false }), 'notify');
  assert.equal(alertFor(done, { inShell: true, visible: true }), 'toast');
  assert.equal(alertFor({ ...done, seen: true }, { inShell: true, visible: false }), 'none');
  assert.equal(alertFor(done, { inShell: false, visible: true }), 'toast');
  assert.equal(alertFor(done, { inShell: false, visible: false }), 'none');
  assert.equal(alertFor({ trigger: false, seen: false }, { inShell: true, visible: false }), 'none');
});

test('the user counts as active for a moment after each event', () => {
  const listeners = [];
  let now = 0;
  const active = watchUserActivity({ addEventListener: (type, fn) => listeners.push(fn) }, () => now);
  assert.equal(active(), false);
  listeners[0]();
  now = 2000;
  assert.equal(active(), true);
  now = 3000;
  assert.equal(active(), false);
});

test('work shows after two busy seconds and stops after two still ones', () => {
  const watch = createWorkWatch();
  const run = (readings) => readings.map((reading) => watch.sample(reading));
  assert.deepEqual(run([busy, busy, busy, still, busy, still, still, still]), [false, true, true, true, true, true, false, false]);
  // The user's own scrolling neither starts nor ends it, nor do asked key frames.
  assert.deepEqual(run([{ ...busy, userActive: true }, { ...busy, userActive: true }, busy]), [false, false, false]);
  assert.deepEqual(run([askedKeyFrame, askedKeyFrame, askedKeyFrame]), [false, false, false]);
  assert.equal(watch.sample(busy), true);
  assert.equal(watch.sample({ ...still, userActive: true }), true);
  watch.reset();
  assert.equal(watch.sample(still), false);
});

test('the stream meter counts the key frames this browser asked for', () => {
  const meter = new StreamMeter();
  const session = {};
  const report = (at, { frames, bytes, pli = 0, fir = 0 }) =>
    new Map([
      [
        'in',
        { type: 'inbound-rtp', kind: 'video', timestamp: at, framesReceived: frames, bytesReceived: bytes, pliCount: pli, firCount: fir },
      ],
    ]);
  assert.equal(meter.read(report(1000, { frames: 10, bytes: 1000 }), session).compared, false);
  const second = meter.read(report(2000, { frames: 11, bytes: 91000, pli: 1 }), session);
  assert.equal(second.keyAsks, 1);
  assert.equal(second.frames, 1);
  assert.equal(second.bytes, 90000);
  assert.equal(meter.read(report(3000, { frames: 12, bytes: 91500, pli: 1, fir: 1 }), session).keyAsks, 1);
  assert.equal(meter.read(report(4000, { frames: 13, bytes: 92000, pli: 1, fir: 1 }), session).keyAsks, 0);
});
