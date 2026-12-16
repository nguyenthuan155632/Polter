// Timer bookkeeping for hover echoes: the repeated writes of the latest hover position.
// The sender decides what an echo does; this class decides when the next one is due.

export class EchoSchedule {
  /** The hover move being echoed, or null while no schedule runs. */
  event = null;
  /** An echo came due while a channel was busy and still waits to be written. */
  held = false;
  #fire;
  #delays = null;
  #step = 0;
  #timer = 0;
  #dueAt = 0;
  #sentAt = 0;

  /** `onDue` runs each time the timer fires; it calls firedEarly() and then advance(). */
  constructor(onDue) {
    this.#fire = () => {
      this.#timer = 0;
      onDue();
    };
  }

  /**
   * Starts over for a hover move written at `sentAt`. A timer that is already running is
   * left alone: it compares against the new due time when it fires.
   */
  restart(event, delays, sentAt) {
    this.event = event;
    this.#delays = delays;
    this.#step = 0;
    this.#sentAt = sentAt;
    this.#dueAt = sentAt + delays[0];
    if (!this.#timer) this.#timer = setTimeout(this.#fire, delays[0]);
  }

  /** Whether the timer fired ahead of the due time; if so it has been set again. */
  firedEarly(now) {
    const remaining = this.#dueAt - now;
    if (remaining <= 0.5) return false;
    this.#timer = setTimeout(this.#fire, remaining);
    return true;
  }

  /** Schedules the following echo, or ends the schedule after the last one. */
  advance(now) {
    this.#step += 1;
    if (this.#step === this.#delays.length) {
      this.event = null;
      this.#delays = null;
      this.#step = 0;
      return;
    }
    const delay = Math.max(1, this.#sentAt + this.#delays[this.#step] - now);
    this.#dueAt = performance.now() + delay;
    this.#timer = setTimeout(this.#fire, delay);
  }

  /** Ends the schedule; answers whether one was running. */
  cancel() {
    const wasRunning = this.event !== null;
    if (this.#timer) {
      clearTimeout(this.#timer);
      this.#timer = 0;
    }
    this.event = null;
    this.#delays = null;
    this.#step = 0;
    this.held = false;
    return wasRunning;
  }
}
