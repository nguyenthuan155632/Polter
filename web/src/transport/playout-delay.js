// Adapts the video receiver's playout delay to the measured round-trip time.

/** Waits before the first three measurements after connecting; later ones use the steady gap. */
const PROBE_GAPS_MS = [200, 400, 900];
const STEADY_GAP_MS = 5000;

// Jitter buffer target in milliseconds for a round-trip time: null is the browser default,
// undefined keeps whatever is set (the 15..20 ms band avoids flapping between two targets).
function targetFor(roundTripMs) {
  if (roundTripMs >= 80) return 50;
  if (roundTripMs >= 20) return 30;
  if (roundTripMs < 3) return 0;
  return roundTripMs < 15 ? null : undefined;
}

// Round-trip time of the candidate pair in use, in milliseconds, or null when unknown.
function activeRoundTripMs(report) {
  for (const entry of report.values()) {
    if (entry.type !== 'candidate-pair') continue;
    if (entry.selected || (entry.nominated && entry.state === 'succeeded')) {
      const seconds = entry.currentRoundTripTime;
      return Number.isFinite(seconds) ? seconds * 1000 : null;
    }
  }
  return null;
}

/**
 * Measures the active candidate pair 200 ms, 600 ms and 1.5 s after start() and then every
 * 5 s while the connection is up and `isCurrent()` holds, and moves the receiver's jitter
 * buffer target accordingly.
 */
export class PlayoutDelay {
  #pc;
  #isCurrent;
  #receiver = null;
  #target = null;
  #timer = null;

  constructor(pc, isCurrent) {
    this.#pc = pc;
    this.#isCurrent = isCurrent;
  }

  attach(receiver) {
    this.#receiver = receiver || null;
  }

  start() {
    this.#queue(0);
  }

  stop() {
    clearTimeout(this.#timer);
    this.#timer = null;
  }

  #connected() {
    return this.#isCurrent() && this.#pc.connectionState === 'connected';
  }

  #queue(round) {
    this.stop();
    if (!this.#connected()) return;
    this.#timer = setTimeout(async () => {
      this.#timer = null;
      await this.#measure();
      this.#queue(round + 1);
    }, PROBE_GAPS_MS[round] ?? STEADY_GAP_MS);
  }

  async #measure() {
    if (!this.#receiver || !this.#connected()) return;
    try {
      const report = await this.#pc.getStats();
      if (!this.#isCurrent()) return;
      const roundTripMs = activeRoundTripMs(report);
      if (roundTripMs !== null) this.#retarget(targetFor(roundTripMs));
    } catch {
      // A failed measurement leaves the target as it is.
    }
  }

  #retarget(ms) {
    const receiver = this.#receiver;
    if (ms === undefined || !receiver || ms === this.#target) return;
    this.#target = ms;
    if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = ms === null ? null : ms / 1000;
    if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = ms;
  }
}
