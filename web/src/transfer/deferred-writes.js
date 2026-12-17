// A one-slot queue of writes that run strictly one after another.
//
// Only the newest pending write is kept. A write may be held back for a moment so that a
// burst of changes costs one write, and callers can wait until everything has been written.

export class DeferredWrites {
  #perform;
  #pending = null;
  #holdTimer = null;
  #pass = null;

  /** perform(job) carries out one write; it must not reject. */
  constructor(perform) {
    this.#perform = perform;
  }

  /** The promise of the writes under way, or null when idle. */
  get running() {
    return this.#pass;
  }

  #release() {
    clearTimeout(this.#holdTimer);
    this.#holdTimer = null;
  }

  /** Forgets the pending write; a write that already started still finishes. */
  discard() {
    this.#release();
    this.#pending = null;
  }

  /** Replaces the pending write with `job` and runs it as soon as possible. */
  submit(job) {
    this.discard();
    this.#pending = job;
    void this.#drain();
  }

  /**
   * Replaces the pending write with `job`, held back for delayMs. When the delay is over
   * the job runs if stillWanted() agrees and is dropped otherwise.
   */
  hold(job, delayMs, stillWanted) {
    this.discard();
    this.#pending = job;
    this.#holdTimer = setTimeout(() => {
      this.#holdTimer = null;
      if (stillWanted()) void this.#drain();
      else this.#pending = null;
    }, delayMs);
  }

  /**
   * Stops holding back, drops the pending write unless keep(job) agrees, and resolves once
   * nothing is left to write.
   */
  async settle(keep) {
    this.#release();
    if (this.#pending && !keep(this.#pending)) this.#pending = null;
    if (this.#pass || this.#pending) await this.#drain();
  }

  #drain() {
    if (this.#pass) return this.#pass;
    const pass = this.#writePending();
    this.#pass = pass;
    pass.finally(() => {
      if (this.#pass !== pass) return;
      this.#pass = null;
      // A write submitted while this pass was ending starts the next one.
      if (this.#pending && !this.#holdTimer) void this.#drain();
    });
    return pass;
  }

  async #writePending() {
    while (this.#pending && !this.#holdTimer) {
      const job = this.#pending;
      this.#pending = null;
      await this.#perform(job);
    }
  }
}
