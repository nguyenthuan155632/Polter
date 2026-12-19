// Decides when a long job on the host has finished: the picture kept changing by itself for
// a while (a build printing, an assistant writing) and then went still.

/** A second with at least this many new frames shows work going on, not a blinking caret. */
const BUSY_FRAMES = 6;
/** So does one with at least this many bytes of picture, however few its frames. */
const BUSY_BYTES = 6000;
/** A job is worth telling about once the picture has been busy for this many seconds. */
const LONG_JOB_SECONDS = 15;
/** The job is over once the picture has been still for this many seconds. */
const STILL_SECONDS = 5;

const finiteOr = (value, fallback) => (Number.isFinite(value) ? value : fallback);

class QuietWatch {
  #busy = 0;
  #still = 0;

  /** Forgets the job being watched. */
  reset() {
    this.#busy = this.#still = 0;
  }

  /**
   * Takes one second of the stream: its new `frames` and `bytes`, and whether the user
   * touched the viewer (`userActive`). Answers { trigger, busy }: `trigger` is true once,
   * when a long job goes still. Changes the user causes are not a job, and a user who
   * touches the viewer while it goes still has seen the end already.
   */
  sample({ frames, bytes, userActive = false } = {}) {
    if (userActive) {
      if (this.#still > 0) this.reset();
      return { trigger: false, busy: this.#busy };
    }
    if (finiteOr(frames, 0) >= BUSY_FRAMES || finiteOr(bytes, 0) >= BUSY_BYTES) {
      this.#busy += 1;
      this.#still = 0;
      return { trigger: false, busy: this.#busy };
    }
    if (this.#busy === 0) return { trigger: false, busy: 0 };
    this.#still += 1;
    if (this.#still < STILL_SECONDS) return { trigger: false, busy: this.#busy };
    const trigger = this.#busy >= LONG_JOB_SECONDS;
    this.reset();
    return { trigger, busy: 0 };
  }
}

/** Seconds in a row of work, or of stillness, before the answer of a work watch changes. */
const WORK_SETTLE_SECONDS = 2;

/**
 * Tells whether something is running on the host right now. sample() takes one second of the
 * stream as a quiet watch does and answers true while the picture keeps changing by itself:
 * after two such seconds in a row, until two seconds in a row without. Seconds in which the
 * user touched the viewer change nothing, as the changes are then the user's own.
 */
export function createWorkWatch() {
  let working = false;
  let run = 0;
  return {
    sample({ frames, bytes, userActive = false } = {}) {
      if (userActive) return working;
      const busy = finiteOr(frames, 0) >= BUSY_FRAMES || finiteOr(bytes, 0) >= BUSY_BYTES;
      run = busy === working ? 0 : run + 1;
      if (run >= WORK_SETTLE_SECONDS) {
        working = busy;
        run = 0;
      }
      return working;
    },
    reset() {
      working = false;
      run = 0;
    },
  };
}

/** A watch whose sample() is fed once per second. */
export const createQuietWatch = () => new QuietWatch();

/** How long after a touch, key or wheel turn the user still counts as using the viewer. */
const USER_ACTIVE_MS = 2500;
const USER_EVENTS = ['pointerdown', 'pointermove', 'touchstart', 'touchmove', 'keydown', 'input', 'wheel'];

/**
 * Notes when the user last used the viewer. Answers a function telling whether that was
 * within USER_ACTIVE_MS.
 */
export function watchUserActivity(target = globalThis.document, now = () => performance.now()) {
  let last = -Infinity;
  const note = () => {
    last = now();
  };
  for (const type of USER_EVENTS) target?.addEventListener?.(type, note, { capture: true, passive: true });
  return () => now() - last < USER_ACTIVE_MS;
}
