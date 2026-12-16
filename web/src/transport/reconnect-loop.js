// Automatic reconnection: backoff timers, the grace period of a wavering connection and
// the retry that is owed while the page is in the background.
import { reconnectBudgetSpent, reconnectDelay } from './reconnect-policy.js';

/** A 'disconnected' state lasting this long starts a reconnect. */
const DISCONNECT_GRACE_MS = 1500;

/**
 * `mayRun()` says whether reconnecting is allowed right now, `attempt()` starts a connection,
 * `announce()` shows that one is coming and `exhausted(reason)` reports a spent budget.
 */
export class ReconnectLoop {
  #hooks;
  #attempts = 0;
  #firstAt = 0;
  #retryTimer = null;
  #graceTimer = null;
  #owed = false;

  constructor(hooks) {
    this.#hooks = hooks;
  }

  /** True when a retry was asked for while the page was hidden. */
  get owedWhenVisible() {
    return this.#owed;
  }

  #clearTimers() {
    clearTimeout(this.#retryTimer);
    clearTimeout(this.#graceTimer);
    this.#retryTimer = null;
    this.#graceTimer = null;
  }

  /** Drops everything pending; `forget` also restarts the backoff and its time budget. */
  cancel(forget = false) {
    this.#clearTimers();
    this.#owed = false;
    if (!forget) return;
    this.#attempts = 0;
    this.#firstAt = 0;
  }

  /** Schedules the next attempt; false when reconnecting is off or the budget is spent. */
  request(reason) {
    const { mayRun, attempt, announce, exhausted } = this.#hooks;
    if (!mayRun()) return false;
    this.#clearTimers();
    if (document.visibilityState !== 'visible') {
      this.#owed = true;
      return true;
    }
    const now = Date.now();
    this.#firstAt ||= now;
    const wait = reconnectDelay(this.#attempts);
    if (reconnectBudgetSpent(this.#attempts, this.#firstAt, now, wait)) {
      this.cancel(true);
      exhausted(reason);
      return false;
    }
    this.#attempts += 1;
    announce();
    this.#retryTimer = setTimeout(() => {
      this.#retryTimer = null;
      if (mayRun()) attempt();
    }, wait);
    return true;
  }

  /** Runs `check` once the disconnect grace period has passed, unless cancelled first. */
  afterGrace(check) {
    clearTimeout(this.#graceTimer);
    this.#graceTimer = setTimeout(check, DISCONNECT_GRACE_MS);
  }
}
