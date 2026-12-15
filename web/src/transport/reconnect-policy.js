// Timing of automatic reconnection after a lost or failed session.

/** Delays of the first attempts, in milliseconds. */
export const RECONNECT_BACKOFF_MS = [250, 500, 1000, 2000, 3500, 5000];

/** Delay of every attempt after the backoff list is used up. */
export const RECONNECT_STEADY_MS = 5000;

/** Attempts stop once the next one would start this long after the first. */
export const RECONNECT_BUDGET_MS = 120000;

/** Delay before attempt number `attempts` (0-based). */
export function reconnectDelay(attempts) {
  return attempts < RECONNECT_BACKOFF_MS.length ? RECONNECT_BACKOFF_MS[attempts] : RECONNECT_STEADY_MS;
}

/** True when a retry (not the first attempt) would start past the reconnect budget. */
export function reconnectBudgetSpent(attempts, startedAt, now, delay) {
  return attempts > 0 && (now - startedAt) + delay > RECONNECT_BUDGET_MS;
}
