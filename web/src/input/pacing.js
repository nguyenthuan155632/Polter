// Pointer-move pacing: how far apart moves are written, judged from how quickly the data
// channels drain and how densely the browser delivers pointer events.

/** Smallest gap between two moves on either channel. */
const MOVE_FLOOR_MS = 1.95;
const HOVER_CEILING_MS = 8.0;
const DRAG_CEILING_MS = 32.0;
/** Gap that drag moves are stretched towards while pointer events arrive in a burst. */
const BURST_DRAG_GAP_MS = 14.0;
/** A channel emptying at least this quickly needs no extra spacing. */
const QUICK_DRAIN_MS = 0.6;
/** Drag events arriving closer together than this count as a burst. */
const BURST_ARRIVAL_MS = 5.5;
const BURST_RAMP_MS = 1.5;
const CALM_ARRIVAL_MS = 12.0;

const ECHO_DELAYS_MS = Object.freeze([9, 22, 48, 100, 185]);
const ECHO_DELAYS_AFTER_JUMP_MS = Object.freeze([4, 12, 28, 70, 160]);

/**
 * When, counted from a hover move, its position is written again in case the unreliable
 * channel lost it. A pointer that jumped far is repeated sooner.
 */
export const echoDelays = (afterJump) => (afterJump ? ECHO_DELAYS_AFTER_JUMP_MS : ECHO_DELAYS_MS);

// Exponential average that follows a falling sample faster than a rising one.
function blend(average, sample, riseWeight) {
  const weight = sample < average ? 0.5 : riseWeight;
  return average * (1 - weight) + sample * weight;
}

const capped = (elapsedMs, capMs) => Math.min(capMs, Math.max(0, elapsedMs));

/** Averages how long a channel takes to empty its buffer after a write into an empty one. */
export class DrainGauge {
  average = 0;
  #capMs;
  #writtenAt = 0;

  constructor(capMs) {
    this.#capMs = capMs;
  }

  begin() {
    this.#writtenAt = performance.now();
  }

  /** The buffer ran empty: folds the elapsed time into the average. */
  finish() {
    if (this.#writtenAt <= 0) return;
    const elapsed = capped(performance.now() - this.#writtenAt, this.#capMs);
    this.average = blend(this.average, elapsed, 0.2);
    this.#writtenAt = 0;
  }

  abandon() {
    this.#writtenAt = 0;
  }
}

/** Averages the interval between drag events handed to the sender. */
export class ArrivalGauge {
  average = CALM_ARRIVAL_MS;
  #previousAt = -Infinity;

  note(now) {
    if (this.#previousAt > -Infinity) {
      this.average = blend(this.average, capped(now - this.#previousAt, 50), 0.25);
    }
    this.#previousAt = now;
  }

  reset() {
    this.average = CALM_ARRIVAL_MS;
    this.#previousAt = -Infinity;
  }
}

const stretchedGap = (drainMs, factor, ceilingMs) =>
  drainMs <= QUICK_DRAIN_MS ? MOVE_FLOOR_MS : Math.min(ceilingMs, Math.max(MOVE_FLOOR_MS, drainMs * factor));

/** Gap between hover moves on the unreliable channel. */
export const hoverSpacingMs = (drainMs) => stretchedGap(drainMs, 2.2, HOVER_CEILING_MS);

/**
 * Gap between moves on the ordered channel. `drainMs` is the slower channel's drain average;
 * a burst of arrivals widens the gap further so that the backlog cannot build up.
 */
export function dragSpacingMs(drainMs, arrivalMs) {
  const forDrain = stretchedGap(drainMs, 5.0, DRAG_CEILING_MS);
  if (arrivalMs >= BURST_ARRIVAL_MS) return forDrain;
  const burstShare = Math.min(1, (BURST_ARRIVAL_MS - arrivalMs) / BURST_RAMP_MS);
  return Math.max(forDrain, MOVE_FLOOR_MS + burstShare * (BURST_DRAG_GAP_MS - MOVE_FLOOR_MS));
}
