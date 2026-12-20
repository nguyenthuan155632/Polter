// Decides when a long job on the host has finished: the picture kept changing by itself for
// a while (a build printing, an assistant writing) and then went still.
//
// The rule, one sample a second of the received video:
//   - a busy second shows work: many new frames, or a few frames carrying many bytes. A lone
//     large frame is not work: it is a key frame or the host's full-size still picture.
//   - a job starts with START_RUN busy seconds in a row while the user is not touching the
//     viewer, and counts busy seconds from then on; pauses shorter than STILL_SECONDS do not
//     end it (a build prints in bursts).
//   - it is done after STILL_SECONDS still seconds in a row, and worth telling about only when
//     it had at least LONG_JOB_SECONDS busy seconds.
//   - seconds that cannot be read say nothing either way: those in which the user touched the
//     viewer (the changes are theirs), those in which a key frame was asked for, and the first
//     GRACE_SAMPLES after the page was hidden or shown again. A gap of more than MAX_GAP_MS
//     between samples (a frozen page) forgets the job: its end was not seen.
//   - a user who touches the viewer while it is still has seen the end: the job is forgotten.

/** A second with at least this many new frames shows work going on, not a blinking caret. */
const BUSY_FRAMES = 6;
/** So does one with at least this many bytes of picture, spread over a few frames. */
const BUSY_BYTES = 6000;
const BUSY_BYTES_FRAMES = 3;
/** Busy seconds in a row that start a job. */
const START_RUN = 3;
/** A job is worth telling about once it has been busy for this many seconds. */
const LONG_JOB_SECONDS = 20;
/** The job is over once the picture has been still for this many seconds in a row. */
const STILL_SECONDS = 10;
/** Samples ignored after the page was hidden or shown: keyboard, size and key frame changes. */
const GRACE_SAMPLES = 3;
/** Samples further apart than this mean the page was not running: the job is forgotten. */
const MAX_GAP_MS = 5000;

export const JOB_RULE = Object.freeze({ BUSY_FRAMES, BUSY_BYTES, START_RUN, LONG_JOB_SECONDS, STILL_SECONDS, GRACE_SAMPLES, MAX_GAP_MS });

const finiteOr = (value, fallback) => (Number.isFinite(value) ? value : fallback);

/** 'busy', 'still' or 'unknown' (a key frame was asked for) for one second of the stream. */
export function secondKind({ frames, bytes, keyAsks = 0 } = {}) {
  if (finiteOr(keyAsks, 0) > 0) return 'unknown';
  const count = finiteOr(frames, 0);
  if (count >= BUSY_FRAMES) return 'busy';
  if (count >= BUSY_BYTES_FRAMES && finiteOr(bytes, 0) >= BUSY_BYTES) return 'busy';
  return 'still';
}

class QuietWatch {
  /** 'idle' or 'working'. */
  #phase = 'idle';
  /** Busy seconds in a row while idle. */
  #run = 0;
  #busy = 0;
  #still = 0;
  /** Samples since the job started, and that count at its last busy second. */
  #ran = 0;
  #ranToLastBusy = 0;
  /** Whether the page was on screen at the job's last busy second. */
  #lastBusyVisible = true;
  #grace = 0;
  #lastAt = null;

  /** Forgets the job being watched. */
  reset() {
    this.#phase = 'idle';
    this.#run = this.#busy = this.#still = this.#ran = this.#ranToLastBusy = 0;
    this.#lastBusyVisible = true;
  }

  /** The page was hidden or shown: the next few samples are not read. A job goes on. */
  noteVisibility() {
    this.#grace = GRACE_SAMPLES;
  }

  /** What the watch holds, for logs. */
  state() {
    return { phase: this.#phase, busy: this.#busy, still: this.#still, ran: this.#ran };
  }

  #answer(event = null, extra = {}) {
    return { trigger: false, seen: false, event, busy: this.#busy, ...extra };
  }

  /**
   * Takes one second of the stream: its new `frames` and `bytes`, the key frames asked for
   * (`keyAsks`), whether the user touched the viewer (`userActive`), whether the page is on
   * screen (`visible`) and when the sample was taken (`at`, ms). Answers { trigger, seen,
   * event, busy }: `trigger` is true once, when a long job goes still; `seen` then tells that
   * the page was on screen at the job's last busy second or is now, so the user saw it end.
   * `event` names a change, for logs: 'start', 'done', 'short' (a job too short to tell),
   * 'user' (the user touched a still screen) or 'gap' (samples stopped for a while).
   */
  sample({ frames, bytes, keyAsks = 0, userActive = false, visible = true, at } = {}) {
    let event = null;
    if (Number.isFinite(at)) {
      const gap = this.#lastAt === null ? 0 : at - this.#lastAt;
      this.#lastAt = at;
      if (gap > MAX_GAP_MS) {
        if (this.#phase === 'working') event = 'gap';
        this.reset();
      }
    }
    if (this.#phase === 'working') this.#ran += 1;
    if (this.#grace > 0) {
      this.#grace -= 1;
      return this.#answer(event);
    }
    const kind = secondKind({ frames, bytes, keyAsks });
    if (userActive) {
      this.#run = 0;
      if (this.#phase === 'working' && this.#still > 0) {
        this.reset();
        return this.#answer('user');
      }
      return this.#answer(event);
    }
    if (kind === 'unknown') return this.#answer(event);
    if (this.#phase === 'idle') {
      if (kind !== 'busy') {
        this.#run = 0;
        return this.#answer(event);
      }
      this.#run += 1;
      if (this.#run < START_RUN) return this.#answer(event);
      this.#phase = 'working';
      this.#busy = this.#run;
      this.#ran = this.#ranToLastBusy = this.#run;
      this.#still = 0;
      this.#run = 0;
      this.#lastBusyVisible = Boolean(visible);
      return this.#answer('start');
    }
    if (kind === 'busy') {
      this.#busy += 1;
      this.#still = 0;
      this.#ranToLastBusy = this.#ran;
      this.#lastBusyVisible = Boolean(visible);
      return this.#answer(event);
    }
    this.#still += 1;
    if (this.#still < STILL_SECONDS) return this.#answer(event);
    const busy = this.#busy;
    const report = {
      busy,
      ranSeconds: this.#ranToLastBusy,
      quietSeconds: this.#still,
      seen: this.#lastBusyVisible || Boolean(visible),
    };
    this.reset();
    if (busy < LONG_JOB_SECONDS) return { trigger: false, event: 'short', ...report };
    return { trigger: true, event: 'done', ...report };
  }
}

/** Seconds in a row of work, or of stillness, before the answer of a work watch changes. */
const WORK_SETTLE_SECONDS = 2;

/**
 * Tells whether something is running on the host right now. sample() takes one second of the
 * stream as a quiet watch does and answers true while the picture keeps changing by itself:
 * after two such seconds in a row, until two seconds in a row without. Seconds in which the
 * user touched the viewer, or a key frame was asked for, change nothing.
 */
export function createWorkWatch() {
  let working = false;
  let run = 0;
  return {
    sample({ frames, bytes, keyAsks = 0, userActive = false } = {}) {
      const kind = secondKind({ frames, bytes, keyAsks });
      if (userActive || kind === 'unknown') return working;
      const busy = kind === 'busy';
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

/**
 * How a finished job is told: 'notify' (the Android app's notification), 'toast' (on the
 * page) or 'none'. A job is told only once it triggered. In the app the notification is for a
 * job that ended while the page was hidden, and is still: one whose end the user saw on screen
 * gets the toast if they are still looking, else nothing. A browser samples only while shown.
 */
export function alertFor({ trigger, seen }, { inShell, visible }) {
  if (!trigger) return 'none';
  if (visible) return 'toast';
  return inShell && !seen ? 'notify' : 'none';
}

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
