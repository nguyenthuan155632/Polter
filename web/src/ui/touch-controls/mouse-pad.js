// The on-screen mouse for touch screens: buttons that click, hold or drag the remote pointer
// while the pad leans a little after the finger, and the scroll wheel between them.
import { byId } from '../../core/dom.js';
import { ScrollWheel } from './scroll-wheel.js';

/** Finger travel before a held button starts dragging. */
const DRAG_AFTER_PX = 3;
/** How far the pad leans after a dragging finger: sideways, upwards, downwards (px)... */
const LEAN_X_PX = 14;
const LEAN_UP_PX = 6;
const LEAN_DOWN_PX = 2;
/** ...and the finger travel that gets most of the way there. */
const LEAN_X_SOFTNESS = 60;
const LEAN_Y_SOFTNESS = 50;
const SETTLE = 'transform 0.28s cubic-bezier(0.22, 1, 0.36, 1)';

/** Leans the pad while any of its buttons drags, and lets it settle back afterwards. */
class PadLean {
  #draggers = 0;

  constructor(pad) {
    this.pad = pad;
  }

  start() {
    this.#draggers += 1;
    this.pad.classList.add('dragging');
  }

  follow(dx, dy) {
    const x = (LEAN_X_PX * Math.tanh(dx / LEAN_X_SOFTNESS)).toFixed(2);
    const y = ((dy < 0 ? LEAN_UP_PX : LEAN_DOWN_PX) * Math.tanh(dy / LEAN_Y_SOFTNESS)).toFixed(2);
    this.#place(`${x}px`, `${y}px`, 'none');
    this.pad.style.transform = `translate3d(calc(-50% + ${x}px), ${y}px, 0) scale(var(--dock-scale, 1))`;
  }

  stop() {
    this.#draggers = Math.max(0, this.#draggers - 1);
    if (this.#draggers > 0) return;
    this.pad.classList.remove('dragging');
    this.#place('0px', '0px', SETTLE);
    this.pad.style.transform = '';
  }

  #place(x, y, transition) {
    this.pad.style.setProperty('--dock-tx', x);
    this.pad.style.setProperty('--dock-ty', y);
    this.pad.style.transition = transition;
  }
}

/** One pad button: press, hold and slide to drag, lift. */
class PadButton {
  /** The finger on the button: pointer id, where it went down and where it was last seen. */
  #finger = null;

  constructor(element, lean, input) {
    this.element = element;
    this.lean = lean;
    this.input = input;
    this.code = Number(element.dataset.padButton);
    element.addEventListener('pointerdown', (event) => this.#press(event));
    element.addEventListener('pointermove', (event) => this.#slide(event));
    const lift = (event) => this.#lift(event);
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) element.addEventListener(type, lift);
  }

  #press(event) {
    event.preventDefault();
    event.stopPropagation();
    if (this.#finger) return;
    this.element.classList.add('held');
    try {
      this.element.setPointerCapture?.(event.pointerId);
    } catch {}
    const { pointerId: id, clientX: x, clientY: y } = event;
    this.#finger = { id, fromX: x, fromY: y, x, y, dragging: false };
    this.input.padButtonDown(this.code);
  }

  #slide(event) {
    const finger = this.#finger;
    if (finger?.id !== event.pointerId) return;
    event.preventDefault();
    event.stopPropagation();
    const { clientX: x, clientY: y } = event;
    const awayX = x - finger.fromX;
    const awayY = y - finger.fromY;
    if (!finger.dragging && Math.hypot(awayX, awayY) < DRAG_AFTER_PX) return;
    if (!finger.dragging) {
      finger.dragging = true;
      this.lean.start();
    }
    this.lean.follow(awayX, awayY);
    const [dx, dy] = [x - finger.x, y - finger.y];
    finger.x = x;
    finger.y = y;
    this.input.padDrag(dx, dy);
  }

  #lift(event) {
    const finger = this.#finger;
    const pointer = event?.pointerId;
    if (finger && pointer != null && pointer !== finger.id) return;
    this.#finger = null;
    if (finger?.dragging) this.lean.stop();
    const { element } = this;
    if (!element.classList.contains('held')) return;
    element.classList.remove('held');
    if (pointer != null && element.hasPointerCapture?.(pointer)) element.releasePointerCapture(pointer);
    this.input.padButtonUp(this.code);
  }
}

export function mountMousePad(input) {
  const pad = byId('mouse-pad');
  const lean = new PadLean(pad);
  for (const button of pad.querySelectorAll('[data-pad-button]')) new PadButton(button, lean, input);
  const wheel = byId('mouse-wheel');
  if (wheel) new ScrollWheel(wheel, input);
}
