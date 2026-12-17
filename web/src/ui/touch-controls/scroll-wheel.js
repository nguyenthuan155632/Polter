// The scroll wheel in the middle of the on-screen mouse: dragging it scrolls, resting the
// finger away from where it started keeps scrolling, and a tap is a middle click.
const MIDDLE_BUTTON = 1;
/** Finger travel before the wheel starts scrolling. */
const SCROLL_AFTER_PX = 4;
/** Scroll distance per pixel of finger travel. */
const DRAG_GAIN = 2.2;
/** A finger held at least this far from its start... */
const CRUISE_RANGE_PX = 20;
/** ...and still for this long keeps the page scrolling. */
const CRUISE_AFTER_MS = 280;
/** Cruise speed in px/s: a base plus a step per pixel past the range, up to a cap. */
const CRUISE_BASE = 110;
const CRUISE_STEP = 9;
const CRUISE_EXTRA_CAP_PX = 48;
/** Longest frame gap counted in one cruise step, in seconds. */
const CRUISE_MAX_DT = 0.05;
/** The ridges drawn on the wheel repeat every this many pixels. */
const RIDGE_PERIOD_PX = 600;
/** Share of a cruise step that turns the drawn ridges. */
const CRUISE_SPIN_SHARE = 0.45;

export class ScrollWheel {
  #grip = null;
  #spin = 0;

  constructor(element, input) {
    this.element = element;
    this.input = input;
    this.cruise = this.cruise.bind(this);
    element.addEventListener('pointerdown', (event) => this.#press(event));
    element.addEventListener('pointermove', (event) => this.#move(event));
    element.addEventListener('pointerup', (event) => this.#release(event, true));
    element.addEventListener('pointercancel', (event) => this.#release(event, false));
    element.addEventListener('lostpointercapture', (event) => this.#release(event, false));
  }

  #turn(px) {
    this.#spin = (this.#spin + px) % RIDGE_PERIOD_PX;
    this.element.style.setProperty('--wheel-offset', `${this.#spin.toFixed(1)}px`);
  }

  #press(event) {
    event.preventDefault();
    event.stopPropagation();
    try {
      this.element.setPointerCapture?.(event.pointerId);
    } catch {}
    this.element.classList.add('held');
    const now = performance.now();
    this.#grip = { id: event.pointerId, originY: event.clientY, seenY: event.clientY, fingerY: event.clientY, scrolling: false, movedAt: now, tickedAt: now, frame: 0 };
  }

  #move(event) {
    const grip = this.#grip;
    if (!grip || grip.id !== event.pointerId) return;
    event.preventDefault();
    event.stopPropagation();
    const y = event.clientY;
    const dy = y - grip.seenY;
    grip.fingerY = y;
    if (!grip.scrolling) {
      if (Math.abs(y - grip.originY) < SCROLL_AFTER_PX) return;
      grip.scrolling = true;
      this.element.classList.remove('held');
      this.element.classList.add('scrolling');
      grip.tickedAt = performance.now();
      grip.frame = requestAnimationFrame(this.cruise);
    }
    if (Math.abs(dy) >= 0.5) grip.movedAt = performance.now();
    grip.seenY = y;
    this.#turn(dy);
    this.input.scroll(0, dy * DRAG_GAIN);
  }

  /** Animation frame step: scrolls on while the finger rests away from its start. */
  cruise(now) {
    const grip = this.#grip;
    if (!grip) return;
    const dt = Math.min(CRUISE_MAX_DT, Math.max(0, (now - grip.tickedAt) / 1000));
    grip.tickedAt = now;
    const pull = grip.fingerY - grip.originY;
    const reach = Math.abs(pull);
    if (dt > 0 && reach >= CRUISE_RANGE_PX && now - grip.movedAt >= CRUISE_AFTER_MS) {
      const speed = CRUISE_BASE + Math.min(CRUISE_EXTRA_CAP_PX, reach - CRUISE_RANGE_PX) * CRUISE_STEP;
      const step = Math.sign(pull) * speed * dt;
      this.#turn(step * CRUISE_SPIN_SHARE);
      this.input.scroll(0, step);
    }
    grip.frame = requestAnimationFrame(this.cruise);
  }

  #release(event, asTap) {
    const grip = this.#grip;
    if (!grip || (event && grip.id !== event.pointerId)) return;
    if (grip.frame) cancelAnimationFrame(grip.frame);
    if (event?.pointerId != null && this.element.hasPointerCapture?.(event.pointerId)) {
      this.element.releasePointerCapture(event.pointerId);
    }
    this.element.classList.remove('held', 'scrolling');
    this.#grip = null;
    if (asTap && !grip.scrolling) {
      this.input.padButtonDown(MIDDLE_BUTTON);
      this.input.padButtonUp(MIDDLE_BUTTON);
    }
  }
}
