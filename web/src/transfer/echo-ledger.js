// Remembers the clipboard values this page sent to the host, so that the host's change
// notice for one of them is recognised as an echo and not written back locally.

/** How long after a post its echo may still arrive. */
const ECHO_LIFETIME_MS = 500;
const CAPACITY = 16;

export class EchoLedger {
  #entries = [];

  #dropExpired(now) {
    this.#entries = this.#entries.filter((entry) => entry.until > now);
  }

  /** Expects the host to report `signature` back soon. */
  expect(signature) {
    if (!signature) return;
    const now = performance.now();
    this.#dropExpired(now);
    this.#entries.push({ signature, until: now + ECHO_LIFETIME_MS });
    if (this.#entries.length > CAPACITY) this.#entries.shift();
  }

  /** True, once, when `signature` is an expected echo. */
  claim(signature) {
    this.#dropExpired(performance.now());
    const at = this.#entries.findIndex((entry) => entry.signature === signature);
    if (at < 0) return false;
    this.#entries.splice(at, 1);
    return true;
  }

  clear() {
    this.#entries = [];
  }
}
