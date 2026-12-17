// The remote pointer as this viewer drives it: where it is, which buttons are down, and the
// pointer messages that tell the host.
import { BUTTON_MASKS, clampUnit } from './keycodes.js';

/** Presses of one button this close together in time (ms) and place (px) form a multi-click. */
const MULTI_CLICK_MS = 480;
const MULTI_CLICK_PX = 5;

export class RemotePointer {
  /** Position in 0..1 coordinates of the remote display. */
  pos = { x: 0.5, y: 0.5 };
  /** Mask of the buttons this viewer holds down. */
  buttons = 0;
  #viewport;
  #post;
  #afterEmit;
  #click = { button: -1, count: 0 };
  /** Mask of the buttons the host was told are down. */
  #hostButtons = 0;

  /** `post(message)` queues a message; `afterEmit()` runs after every pointer message. */
  constructor(viewport, post, afterEmit) {
    this.#viewport = viewport;
    this.#post = post;
    this.#afterEmit = afterEmit;
  }

  /**
   * Converts a client point to remote coordinates. With `clamp` a point off the picture is
   * pulled onto its edge; without, a point outside the view or the picture gives null.
   */
  locate(clientX, clientY, clamp = false) {
    const { frame, viewport: view } = this.#viewport;
    if (!frame) return null;
    const x = (clientX - frame.left) / frame.width;
    const y = (clientY - frame.top) / frame.height;
    if (!clamp) {
      if (clientX < view.left || clientX >= view.left + view.width) return null;
      if (clientY < view.top || clientY >= view.top + view.height) return null;
      if (x < 0 || x > 1 || y < 0 || y > 1) return null;
    }
    return { x: clampUnit(x), y: clampUnit(y) };
  }

  /** Client Y of the pointer, or null before the first video frame. */
  clientY() {
    const { frame } = this.#viewport;
    return frame ? frame.top + this.pos.y * frame.height : null;
  }

  /**
   * Posts a pointer message for the current position. `detail` is the browser's click count
   * when it supplies one; otherwise repeated presses are counted here, up to a triple click.
   */
  emit(action, button, flags = 0, detail = 0) {
    const mask = BUTTON_MASKS[button];
    if (action === 'down') {
      this.#click = this.#nextClick(button, detail);
      this.buttons |= mask;
    } else if (action === 'up') {
      this.buttons &= ~mask;
    }
    const { x, y } = this.pos;
    this.#post({
      type: 'pointer',
      action,
      x,
      y,
      button,
      buttons: this.buttons,
      clickCount: detail || this.#click.count || 1,
      modifiers: flags,
    });
    this.#afterEmit();
  }

  #nextClick(button, detail) {
    const at = performance.now();
    const { x, y } = this.pos;
    const previous = this.#click;
    const { frame } = this.#viewport;
    const repeats =
      previous.button === button &&
      at - previous.at < MULTI_CLICK_MS &&
      Boolean(frame) &&
      Math.abs(previous.x - x) * frame.width < MULTI_CLICK_PX &&
      Math.abs(previous.y - y) * frame.height < MULTI_CLICK_PX;
    const count = detail || (repeats ? Math.min(3, previous.count + 1) : 1);
    return { x, y, button, count, at };
  }

  /** Follows what a transmitted pointer message did to the host's buttons. */
  noteOutcome(message, outcome) {
    const pressed = message.action === 'down';
    if (!pressed && message.action !== 'up') return;
    if (outcome === false) {
      this.#hostButtons = 0;
      return;
    }
    const mask = BUTTON_MASKS[message.button] || 0;
    if (pressed) this.#hostButtons |= mask;
    else this.#hostButtons &= ~mask;
  }

  /** Lets go of every button; with `tellHost`, sends an up for each one down here or there. */
  releaseButtons(tellHost) {
    if (tellHost) {
      const down = this.#hostButtons | this.buttons;
      BUTTON_MASKS.forEach((mask, button) => {
        if (down & mask) this.emit('up', button);
      });
    }
    this.buttons = 0;
    this.#hostButtons = 0;
  }
}
