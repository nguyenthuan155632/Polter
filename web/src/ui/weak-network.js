// Decides when the stream is congested long enough to suggest Data Saver.

const finiteOr = (value, fallback) => (Number.isFinite(value) ? value : fallback);

// One second of stream readings is congested when, with enough packets to judge, loss is
// >= 5 %, RTT is >= 220 ms or >= 5 frames were dropped.
function looksCongested({ rttMs, lossPct, pktsDelta, framesDroppedDelta }) {
  const packets = finiteOr(pktsDelta, 0);
  if (packets >= 20 && finiteOr(lossPct, 0) >= 5) return true;
  if (packets < 10) return false;
  return finiteOr(rttMs, 0) >= 220 || finiteOr(framesDroppedDelta, 0) >= 5;
}

class CongestionDetector {
  #warmupTicks;
  #requiredStreak;
  #ticks = 0;
  #streak = 0;
  #fired = false;

  constructor(warmupTicks, requiredStreak) {
    this.#warmupTicks = warmupTicks;
    this.#requiredStreak = requiredStreak;
  }

  /** Starts over, warm-up included. */
  reset() {
    this.#ticks = this.#streak = 0;
    this.#fired = false;
  }

  /**
   * Takes one second of readings and answers { trigger, congested, streak }. `trigger` is
   * true once, at the end of a long enough streak, and only when `canTrigger` allows it;
   * a streak that may not trigger yet keeps waiting.
   */
  sample({ canTrigger = true, ...readings } = {}) {
    if (this.#fired) return { trigger: false, congested: false, streak: this.#streak };
    this.#ticks += 1;
    const congested = this.#ticks > this.#warmupTicks && looksCongested(readings);
    this.#streak = congested ? this.#streak + 1 : 0;
    const trigger = congested && this.#streak >= this.#requiredStreak && Boolean(canTrigger);
    this.#fired = trigger;
    return { trigger, congested, streak: this.#streak };
  }
}

/**
 * A detector whose sample() is fed once per second. The first `warmupTicks` samples are
 * ignored; after `requiredStreak` congested samples in a row it triggers once and then
 * stays quiet until reset().
 */
export function createCongestionDetector({ warmupTicks = 5, requiredStreak = 4 } = {}) {
  return new CongestionDetector(warmupTicks, requiredStreak);
}
