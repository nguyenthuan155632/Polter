import assert from 'node:assert/strict';
import test from 'node:test';
import { createNativeShell, inNativeShell, readShellClipboard, watchedInBackground } from '../src/app/native-shell.js';

// The app's PolterShell object: keeps what the page posts and lets the test answer.
function fakePort() {
  const target = new EventTarget();
  const posted = [];
  return Object.assign(target, {
    posted,
    postMessage: (text) => posted.push(JSON.parse(text)),
    answer: (message) => target.dispatchEvent(Object.assign(new Event('message'), { data: JSON.stringify(message) })),
  });
}

function fakeTimers() {
  const intervals = [];
  return {
    intervals,
    setInterval: (run) => intervals.push(run),
    setTimeout: (run, ms) => setTimeout(run, ms),
    clearTimeout: (id) => clearTimeout(id),
  };
}

test('in a browser there is no app and nothing happens', async () => {
  assert.equal(inNativeShell(), false);
  assert.equal(watchedInBackground(), false);
  assert.equal(await readShellClipboard(), null);
  const shell = createNativeShell(undefined);
  shell.start({ hasSession: () => true });
  shell.notifyJobDone('done');
  shell.setKeyboardMode('normal');
  assert.equal(shell.present, false);
  assert.equal(shell.keyboardMode(), 'terminal');
});

test('the app hears hello, then each change of the session, once', () => {
  const port = fakePort();
  const timers = fakeTimers();
  const shell = createNativeShell(port, { timers });
  let live = false;
  shell.start({ hasSession: () => live });
  shell.start({ hasSession: () => live });
  assert.deepEqual(port.posted, [{ type: 'hello', keyboardCover: true }, { type: 'session', live: false }]);
  assert.equal(timers.intervals.length, 1);
  const tick = timers.intervals[0];
  tick();
  live = true;
  tick();
  tick();
  live = false;
  tick();
  assert.deepEqual(port.posted.slice(2), [
    { type: 'session', live: true },
    { type: 'session', live: false },
  ]);
});

test('the state the app sends sets the keyboard mode and the background watch', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  assert.equal(shell.watchedInBackground(), false);
  port.answer({ type: 'state', keyboard: 'normal', watched: true });
  assert.equal(shell.keyboardMode(), 'normal');
  assert.equal(shell.watchedInBackground(), true);
  port.answer({ type: 'state', keyboard: 'bogus', watched: 'yes' });
  assert.equal(shell.keyboardMode(), 'normal');
  assert.equal(shell.watchedInBackground(), false);
  port.dispatchEvent(Object.assign(new Event('message'), { data: 'not json' }));
});

test('a keyboard mode is passed on only when it is one of the two', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  shell.setKeyboardMode('normal');
  shell.setKeyboardMode('loud');
  assert.deepEqual(port.posted, [{ type: 'keyboard', mode: 'normal' }]);
  assert.equal(shell.keyboardMode(), 'normal');
});

test('a finished job is told to the app with the page’s own words', () => {
  const port = fakePort();
  createNativeShell(port, { timers: fakeTimers() }).notifyJobDone('The job may be done.');
  assert.deepEqual(port.posted, [{ type: 'jobDone', text: 'The job may be done.' }]);
});

test('clipboard reads are matched to their answers, and an unanswered one gives up', async () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  const first = shell.readClipboard();
  const second = shell.readClipboard();
  const [askFirst, askSecond] = port.posted;
  port.answer({ type: 'clipboard', id: askSecond.id, text: 'two' });
  port.answer({ type: 'clipboard', id: askFirst.id, text: null });
  assert.equal(await second, 'two');
  assert.equal(await first, null);

  const quiet = createNativeShell(fakePort(), {
    timers: { ...fakeTimers(), setTimeout: (run) => setTimeout(run, 1) },
  });
  assert.equal(await quiet.readClipboard(), null);
});

test('a port that has gone away does not break the page', () => {
  const port = fakePort();
  port.postMessage = () => {
    throw new Error('gone');
  };
  const shell = createNativeShell(port, { timers: fakeTimers() });
  assert.doesNotThrow(() => shell.notifyJobDone('x'));
});

test('the state carries native video, and other messages reach their handlers', () => {
  const port = fakePort();
  const binary = [];
  const postText = port.postMessage;
  port.postMessage = (data) => (data instanceof ArrayBuffer ? binary.push(data) : postText(data));
  const shell = createNativeShell(port, { timers: fakeTimers() });
  assert.equal(shell.state().known, false);
  const states = [];
  shell.on('state', (state) => states.push(state.nativeVideo));
  port.answer({ type: 'state', keyboard: 'terminal', watched: false, nativeVideo: true, arrayBuffers: true });
  assert.deepEqual(shell.state(), { keyboard: 'terminal', watched: false, nativeVideo: true, arrayBuffers: true, computers: false, inSight: true, known: true });
  assert.deepEqual(states, [true]);
  const heard = [];
  const stop = shell.on('videoStats', (message) => heard.push(message.rendered));
  port.answer({ type: 'videoStats', rendered: 60 });
  stop();
  port.answer({ type: 'videoStats', rendered: 61 });
  assert.deepEqual(heard, [60]);
  shell.send({ type: 'videoPlace', show: false });
  assert.deepEqual(port.posted, [{ type: 'videoPlace', show: false }]);
  assert.equal(shell.sendBuffer(new ArrayBuffer(3)), true);
  assert.equal(binary.length, 1);
  assert.equal(createNativeShell(undefined).sendBuffer(new ArrayBuffer(1)), false);
});

test('the keyboard the app draws over the page is told in CSS pixels', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  const heard = [];
  shell.on('keyboardCover', (px) => heard.push(px));
  assert.equal(shell.keyboardCover(), 0);
  port.answer({ type: 'keyboardCover', px: 312.5 });
  port.answer({ type: 'keyboardCover', px: -4 });
  assert.deepEqual(heard, [312.5, 0]);
  assert.equal(shell.keyboardCover(), 0);
});

test('the list of computers is asked for only where the app keeps one', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  assert.equal(shell.listsComputers(), false);
  shell.showComputers();
  assert.deepEqual(port.posted, [], 'an older app is not asked');
  port.answer({ type: 'state', keyboard: 'terminal', computers: true });
  assert.equal(shell.listsComputers(), true);
  shell.showComputers();
  assert.deepEqual(port.posted, [{ type: 'computers' }]);
  assert.equal(createNativeShell(undefined).listsComputers(), false);
});

test('the app hears how long a finished job ran, and the watch changes for its log', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  shell.notifyJobDone('Done.', { busySeconds: 41.4, ranSeconds: 63, quietSeconds: 10, other: 5 });
  shell.tellJobWatch({ event: 'start', busy: 3, type: 'forged' });
  assert.deepEqual(port.posted, [
    { type: 'jobDone', text: 'Done.', busySeconds: 41, ranSeconds: 63, quietSeconds: 10 },
    { type: 'jobWatch', event: 'start', busy: 3 },
  ]);
});

test('each background tick of the app is answered and handed on', () => {
  const port = fakePort();
  const shell = createNativeShell(port, { timers: fakeTimers() });
  let ticks = 0;
  const stop = shell.on('tick', () => {
    ticks += 1;
  });
  port.answer({ type: 'tick' });
  port.answer({ type: 'tick' });
  stop();
  port.answer({ type: 'tick' });
  assert.equal(ticks, 2);
  assert.deepEqual(port.posted, [{ type: 'tock' }, { type: 'tock' }, { type: 'tock' }]);
});

test('out of sight in the app, the page reads as hidden although the browser is told it is shown', () => {
  const port = fakePort();
  const page = Object.assign(new EventTarget(), { visibilityState: 'visible' });
  let changes = 0;
  page.addEventListener('visibilitychange', () => changes++);
  const shell = createNativeShell(port, { timers: fakeTimers(), page });
  assert.equal(shell.outOfSight(), false);
  port.answer({ type: 'state', keyboard: 'terminal' });
  assert.equal(page.visibilityState, 'visible', 'an older app says nothing: in sight');
  assert.equal(changes, 0);
  port.answer({ type: 'state', keyboard: 'terminal', inSight: false });
  assert.equal(shell.outOfSight(), true);
  assert.equal(page.visibilityState, 'hidden');
  assert.equal(page.hidden, true);
  assert.equal(changes, 1);
  port.answer({ type: 'state', keyboard: 'terminal', inSight: true });
  assert.equal(page.visibilityState, 'visible');
  assert.equal(page.hidden, false);
  assert.equal(changes, 2);
  // Outside the app the page is left alone.
  const plain = { visibilityState: 'visible' };
  createNativeShell(undefined, { page: plain });
  assert.equal(Object.getOwnPropertyDescriptor(plain, 'visibilityState').get, undefined);
});
