import assert from 'node:assert/strict';
import test from 'node:test';
import { createWakeLock } from '../src/app/wake-lock.js';

function fakes() {
  const page = { visibilityState: 'visible', listeners: [], addEventListener: (_type, fn) => page.listeners.push(fn) };
  const locks = [];
  const wakeLock = {
    request: async () => {
      const lock = { released: false, release: async () => void (lock.released = true), addEventListener() {} };
      locks.push(lock);
      return lock;
    },
  };
  return { page, locks, wakeLock };
}

test('the lock is held for a visible session and given up when it ends or the page hides', async (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const { page, locks, wakeLock } = fakes();
  let session = false;
  const holder = createWakeLock({ hasSession: () => session, wakeLock, page });
  await holder.sync();
  assert.equal(locks.length, 0);

  session = true;
  await holder.sync();
  await holder.sync();
  assert.equal(locks.length, 1);
  assert.equal(holder.isHeld(), true);

  page.visibilityState = 'hidden';
  await page.listeners[0]();
  assert.equal(locks[0].released, true);
  assert.equal(holder.isHeld(), false);

  page.visibilityState = 'visible';
  await page.listeners[0]();
  assert.equal(locks.length, 2);

  session = false;
  await holder.sync();
  assert.equal(locks[1].released, true);
});

test('a browser without wake locks, or one that refuses, changes nothing', async () => {
  const { page } = fakes();
  await createWakeLock({ hasSession: () => true, wakeLock: undefined, page }).sync();
  const refusing = { request: async () => Promise.reject(new Error('NotAllowedError')) };
  const holder = createWakeLock({ hasSession: () => true, wakeLock: refusing, page });
  await holder.sync();
  assert.equal(holder.isHeld(), false);
});
