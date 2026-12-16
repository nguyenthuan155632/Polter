// Orders outgoing input. Most commands run at once; when one has to wait (a paste waits for
// the clipboard to reach the host), everything after it lines up behind it.

const isPointerMove = (message) => message.type === 'pointer' && message.action === 'move';

// Asks the clipboard sync whether a paste may go ahead; a failing sync means no.
async function syncVerdict(sync, payloadReady) {
  try {
    return await sync(payloadReady);
  } catch {
    return false;
  }
}

export class InputQueue {
  #transmit;
  /** Promise of the last waiting command, or null when nothing waits. */
  #tail = null;
  /** Bumped by clear(); commands lined up under an older epoch are skipped. */
  #epoch = 0;
  /** The lined-up pointer move that later moves may still replace. */
  #moveSlot = null;

  /** `transmit(message)` writes a protocol message to the session. */
  constructor(transmit) {
    this.#transmit = transmit;
  }

  /**
   * Runs `command` now if nothing waits, answering its result when that is not a promise;
   * otherwise runs it after the waiting commands.
   */
  run(command) {
    let tail;
    if (this.#tail) {
      const epoch = this.#epoch;
      tail = this.#tail.then(() => (epoch === this.#epoch ? command() : undefined));
    } else {
      const result = command();
      if (!result?.then) return result;
      tail = result;
    }
    this.#tail = tail;
    tail.finally(() => {
      if (this.#tail === tail) this.#tail = null;
    });
    return undefined;
  }

  /**
   * Transmits a message in order. Pointer moves that pile up behind a waiting command are
   * merged: a newer move with the same buttons and modifiers takes the place of the older.
   */
  post(message) {
    if (!this.#tail || !isPointerMove(message)) {
      this.#moveSlot = null;
      this.run(() => this.#transmit(message));
      return;
    }
    const latest = this.#moveSlot?.message;
    if (latest && latest.buttons === message.buttons && latest.modifiers === message.modifiers) {
      this.#moveSlot.message = message;
      return;
    }
    const slot = { message };
    this.#moveSlot = slot;
    this.run(() => {
      if (this.#moveSlot === slot) this.#moveSlot = null;
      this.#transmit(slot.message);
    });
  }

  /** Later moves start a new slot instead of replacing one that is already lined up. */
  sealMoves() {
    this.#moveSlot = null;
  }

  /**
   * Lines up `action` behind a clipboard sync. `sync(payloadReady)` is called right away with
   * a promise of the paste payload (resolved once earlier commands and `payloadSource` are
   * done) and answers whether the paste may proceed; on false `declined` runs instead.
   */
  runAfterSync(sync, action, payloadSource, declined) {
    const epoch = this.#epoch;
    const earlier = this.#tail;
    const payloadReady = (async () => {
      if (earlier) await earlier;
      const payload = payloadSource ? await payloadSource : undefined;
      return epoch === this.#epoch ? payload : { cancelled: true };
    })();
    const verdict = syncVerdict(sync, payloadReady);
    this.run(async () => {
      await payloadReady;
      const allowed = (await verdict) !== false;
      if (epoch !== this.#epoch) return;
      if (allowed) action();
      else declined?.();
    });
  }

  /** Abandons everything lined up. */
  clear() {
    this.#epoch += 1;
    this.#tail = null;
    this.#moveSlot = null;
  }
}

/** Waits a short while for the browser's paste event that follows a paste shortcut. */
export class PasteWait {
  #timeoutMs;
  #settle = null;
  #timer = 0;

  constructor(timeoutMs) {
    this.#timeoutMs = timeoutMs;
  }

  get pending() {
    return this.#settle !== null;
  }

  /** Promise of the paste payload; undefined when the event does not arrive in time. */
  begin() {
    this.settle(undefined);
    return new Promise((resolve) => {
      this.#settle = resolve;
      this.#timer = setTimeout(() => this.settle(undefined), this.#timeoutMs);
    });
  }

  settle(payload) {
    const settle = this.#settle;
    if (!settle) return;
    this.#settle = null;
    clearTimeout(this.#timer);
    settle(payload);
  }
}
