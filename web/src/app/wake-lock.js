// Keeps the screen awake while a session shows: phones dim and lock in the middle of a long
// read otherwise. The browser drops the lock whenever the page is hidden, so it is asked for
// again each time the page comes back.

/** How often a held lock is checked against the session it was taken for. */
const CHECK_EVERY_MS = 5000;

/**
 * Creates the holder. hasSession() tells whether a session is live. sync() takes or gives
 * up the lock as the session and the page's visibility ask; call it when a session starts.
 */
export function createWakeLock({ hasSession, wakeLock = globalThis.navigator?.wakeLock, page = globalThis.document }) {
  let held = null;
  let asking = false;
  let timer = null;

  const wanted = () => Boolean(hasSession()) && page?.visibilityState === 'visible';

  function release() {
    clearInterval(timer);
    timer = null;
    const lock = held;
    held = null;
    lock?.release?.().catch(() => {});
  }

  async function sync() {
    if (!wakeLock?.request) return;
    if (!wanted()) {
      release();
      return;
    }
    if (held || asking) return;
    asking = true;
    try {
      const lock = await wakeLock.request('screen');
      lock.addEventListener?.('release', () => {
        if (held === lock) held = null;
      });
      held = lock;
      timer ??= setInterval(sync, CHECK_EVERY_MS);
      if (!wanted()) release();
    } catch {
      // Refused (battery saver, no permission): the screen follows the system's own timeout.
    } finally {
      asking = false;
    }
  }

  page?.addEventListener?.('visibilitychange', sync);
  return { sync, isHeld: () => held !== null };
}
