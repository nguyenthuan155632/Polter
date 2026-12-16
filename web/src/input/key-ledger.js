// Keeps account of keys: which ones the host holds, which the user physically holds, and
// which modifiers are latched from the on-screen key strip ("sticky").
import { CAPS_LOCK_MASK, MODIFIER_MASKS, eventModifierFlags } from './keycodes.js';

export class KeyLedger {
  /** Modifier key codes latched from the key strip. */
  sticky = new Set();
  /** Called whenever the sticky set changes. */
  onStickyChange = null;
  #queue;
  #transmit;
  #onWire = new Set();
  #held = new Set();
  /** Key-ups still owed to the host for sticky modifiers consumed by a shortcut, per code. */
  #owed = new Map();

  constructor(queue, transmit) {
    this.#queue = queue;
    this.#transmit = transmit;
  }

  isOnWire(code) {
    return this.#onWire.has(code);
  }

  /** Records a hardware key going down or up; releasing a sticky modifier unlatches it. */
  noteHardware(code, down) {
    if (down) {
      this.#held.add(code);
      return;
    }
    this.#held.delete(code);
    if (this.sticky.delete(code)) this.onStickyChange?.();
  }

  forgetHardware(code) {
    this.#held.delete(code);
  }

  /** Modifier byte of a DOM event (none when omitted) with the sticky modifiers added. */
  flagsWith(event) {
    let flags = eventModifierFlags(event);
    for (const code of this.sticky) flags |= MODIFIER_MASKS[code];
    return flags;
  }

  /**
   * Transmits a key message now and answers whether the host got it. Its modifier byte holds
   * the modifier keys the host has down, plus, for an ordinary key going down, the modifiers
   * in `flags`. A key-up for a key the host does not hold is not sent.
   */
  write(action, code, flags = 0, repeat = false) {
    if (!code || code === 'Unidentified') return false;
    const onWire = this.#onWire;
    const down = action !== 'up';
    if (!down && !onWire.delete(code)) return false;
    let modifiers = flags & CAPS_LOCK_MASK;
    for (const held of onWire) modifiers |= MODIFIER_MASKS[held] || 0;
    if (down) modifiers |= MODIFIER_MASKS[code] || (flags & 0x0f);
    const outcome = this.#transmit({
      type: 'key',
      action: down ? 'down' : 'up',
      code,
      modifiers,
      repeat: down && Boolean(repeat),
    });
    if (outcome === false) {
      onWire.clear();
      return false;
    }
    if (down) onWire.add(code);
    return true;
  }

  /** Like write(), but in order with the other queued input. */
  enqueue(action, code, flags = 0, repeat = false) {
    this.#queue.sealMoves();
    this.#queue.run(() => this.write(action, code, flags, repeat));
  }

  /** Presses and releases a key; an ordinary key uses up the sticky modifiers. */
  tap(code) {
    this.enqueue('down', code);
    this.enqueue('up', code);
    if (this.sticky.size && !MODIFIER_MASKS[code]) this.releaseSticky();
  }

  /** Latches or unlatches a modifier from the key strip. */
  toggle(code) {
    if (!MODIFIER_MASKS[code]) return;
    const { sticky } = this;
    if (!sticky.delete(code)) {
      sticky.add(code);
      this.enqueue('down', code);
    } else if (!this.#held.has(code)) {
      this.enqueue('up', code);
    }
    this.onStickyChange?.();
  }

  /**
   * Empties the sticky set and answers the codes taken. The host still holds those keys;
   * settleTaken() sends their key-ups once the shortcut they belong to has been written.
   */
  takeSticky() {
    const { sticky } = this;
    if (sticky.size === 0) return [];
    const taken = Array.from(sticky);
    sticky.clear();
    for (const code of taken) this.#owed.set(code, (this.#owed.get(code) || 0) + 1);
    this.onStickyChange?.();
    return taken;
  }

  /** Pays the key-ups owed for `taken`, through `emit(action, code, flags)`, except for keys physically held. */
  settleTaken(taken, emit) {
    const owed = this.#owed;
    const due = taken.filter((code) => {
      const count = owed.get(code) || 0;
      if (count === 0) return false;
      if (count > 1) owed.set(code, count - 1);
      else owed.delete(code);
      return !this.#held.has(code);
    });
    for (const code of due) emit('up', code, 0);
  }

  /** Unlatches all sticky modifiers, releasing them on the host in queue order. */
  releaseSticky() {
    const taken = this.takeSticky();
    if (taken.length) this.settleTaken(taken, (action, code) => this.enqueue(action, code));
  }

  /** Forgets all key state; with `tellHost`, first releases every key the host holds. */
  reset(tellHost) {
    const hadSticky = this.sticky.size > 0;
    if (tellHost) {
      for (const code of Array.from(this.#onWire)) this.write('up', code);
    }
    this.#held.clear();
    this.#onWire.clear();
    this.sticky.clear();
    this.#owed.clear();
    if (hadSticky) this.onStickyChange?.();
  }
}
