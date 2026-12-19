// The pointer drawn on touch screens in trackpad mode: moving it, keeping it in view while
// zoomed, drawing it, and dimming the mouse pad and the stats badge when it passes over them.
import { clampUnit } from './keycodes.js';

/** Radius of the mouse pad's rounded top corners, which are cut out of its hit area. */
const PAD_CORNER_RADIUS = 76;
/** The stats badge hides while the pointer is within this many pixels of it. */
const BADGE_MARGIN_PX = 12;
/** How long a tap shows the pressed look. */
const CLICK_FLASH_MS = 95;
/** While zoomed, the view pans to keep the pointer at least this far from its edges. */
const EDGE_MARGIN_PX = 32;
const EDGE_MARGIN_SHARE = 0.12;

/** Top gain of a fast finger step on the narrowest frames. */
const BASE_TOP_GAIN = 4;
/** What the top gain adds on the widest frames. */
const WIDE_TOP_GAIN_EXTRA = 0.9;

/**
 * Gain applied to finger travel. Steps up to 3 px are passed through unchanged for
 * precision; the gain then rises with step size, reaching at 12 px a maximum that grows
 * with the frame width from 4 (frames up to 450 px) to 4.9 (1100 px and wider), so a quick
 * sweep crosses the picture without lifting the finger.
 */
export function trackpadAcceleration(frameWidth, stepPx) {
  if (!Number.isFinite(frameWidth) || !Number.isFinite(stepPx)) return 1;
  const widthShare = clampUnit((frameWidth - 450) / 650);
  const speedShare = clampUnit((stepPx - 3) / 9);
  const topGain = BASE_TOP_GAIN + WIDE_TOP_GAIN_EXTRA * widthShare;
  return 1 + (topGain - 1) * speedShare;
}

// Getter for an element's client rect that measures again only after a resize or after a
// mutation matching `mutations`.
function trackedRect(element, mutations) {
  let rect = null;
  const forget = () => {
    rect = null;
  };
  window.addEventListener('resize', forget, { passive: true });
  window.visualViewport?.addEventListener('resize', forget, { passive: true });
  new MutationObserver(forget).observe(element, mutations);
  return () => (rect ??= element.getBoundingClientRect());
}

// Whether a point is on a rect whose two top corners are rounded off as elliptical arcs.
function insideRoundedTop(rect, x, y) {
  if (x < rect.left || x > rect.right || y < rect.top || y > rect.bottom) return false;
  const radiusX = Math.min(PAD_CORNER_RADIUS, rect.width / 2);
  const radiusY = Math.min(PAD_CORNER_RADIUS, rect.height);
  const arcY = rect.top + radiusY;
  if (y >= arcY) return true;
  let arcX = rect.left + radiusX;
  if (x >= arcX) {
    arcX = rect.right - radiusX;
    if (x <= arcX) return true;
  }
  const offX = (x - arcX) / radiusX;
  const offY = (y - arcY) / radiusY;
  return offX * offX + offY * offY <= 1;
}

const within = (value, low, high) => Math.max(low, Math.min(high, value));
// How far `at` must shift to come back between `low` and `high`.
const edgePull = (at, low, high) => (at < low ? low - at : at > high ? high - at : 0);

export class SyntheticPointer {
  #viewport;
  #touchUi;
  #element;
  #touchMode;
  #pointer;
  #pad = document.getElementById('mouse-pad');
  #badge = document.getElementById('stats-badge');
  #padRect = null;
  #badgeRect = null;
  #flashTimer = null;
  /** A real mouse is in use; the drawn pointer stays hidden until the next touch. */
  #mouseInUse = false;

  /** `pointer` is the remote pointer: `pos` in 0..1 coordinates and the `buttons` mask. */
  constructor({ viewport, touchUi, pointerEl, touchMode, pointer }) {
    this.#viewport = viewport;
    this.#touchUi = touchUi;
    this.#element = pointerEl;
    this.#touchMode = touchMode;
    this.#pointer = pointer;
    const hiddenOnly = { attributes: true, attributeFilter: ['hidden'] };
    if (this.#pad) this.#padRect = trackedRect(this.#pad, hiddenOnly);
    if (this.#badge) {
      this.#badgeRect = trackedRect(this.#badge, { ...hiddenOnly, childList: true, subtree: true, characterData: true });
    }
    if (!touchUi) return;
    const noticeMouse = (event) => {
      if (this.#mouseInUse || event.pointerType !== 'mouse') return;
      this.#mouseInUse = true;
      this.draw();
    };
    window.addEventListener('pointermove', noticeMouse, { passive: true });
    window.addEventListener('pointerdown', noticeMouse, { passive: true });
    if ('onChange' in viewport) viewport.onChange = () => this.draw();
  }

  /** A touch brings the drawn pointer back after mouse use. */
  wake() {
    if (!this.#mouseInUse) return;
    this.#mouseInUse = false;
    this.draw();
  }

  /** Marks the stats badge while a point is on or near it. */
  avoidBadge(clientX, clientY) {
    const badge = this.#badge;
    if (!badge || badge.hidden) return;
    const rect = this.#badgeRect();
    const acrossNear = clientX >= rect.left - BADGE_MARGIN_PX && clientX <= rect.right + BADGE_MARGIN_PX;
    const downNear = clientY >= rect.top - BADGE_MARGIN_PX && clientY <= rect.bottom + BADGE_MARGIN_PX;
    badge.classList.toggle('pointer-near', acrossNear && downNear);
  }

  clearBadgeAvoidance() {
    this.#badge?.classList.remove('pointer-near');
  }

  /**
   * Moves the pointer by a finger step, accelerated. While zoomed, the view is panned so the
   * pointer keeps its margin from the view's edges.
   */
  nudge(dx, dy) {
    const { frame, viewport: view } = this.#viewport;
    if (!frame || !view) return;
    const pointer = this.#pointer;
    const gain = trackpadAcceleration(frame.width, Math.hypot(dx, dy));
    const x = clampUnit(pointer.pos.x + (dx * gain) / frame.width);
    const y = clampUnit(pointer.pos.y + (dy * gain) / frame.height);
    pointer.pos = { x, y };
    if (this.#viewport.isZoomed && (dx || dy)) {
      const margin = Math.min(EDGE_MARGIN_PX, view.width * EDGE_MARGIN_SHARE, view.height * EDGE_MARGIN_SHARE);
      const panX = edgePull(frame.left + frame.width * x, view.left + margin, view.right - margin);
      const panY = edgePull(frame.top + frame.height * y, view.top + margin, view.bottom - margin);
      if (panX || panY) this.#viewport.panBy(panX, panY);
    }
    this.draw();
  }

  /** Pulls the pointer back onto the part of the frame that the zoomed view shows. */
  keepInView() {
    const { frame, viewport: view } = this.#viewport;
    if (!frame || !view) return;
    const pointer = this.#pointer;
    const toUnitX = (clientX) => (clientX - frame.left) / frame.width;
    const toUnitY = (clientY) => (clientY - frame.top) / frame.height;
    pointer.pos = {
      x: within(pointer.pos.x, Math.max(0, toUnitX(view.left)), Math.min(1, toUnitX(view.right))),
      y: within(pointer.pos.y, Math.max(0, toUnitY(view.top)), Math.min(1, toUnitY(view.bottom))),
    };
    this.draw();
  }

  /** Shows the pressed look for the length of a tap. */
  flash() {
    const element = this.#element;
    if (!element || element.hidden) return;
    clearTimeout(this.#flashTimer);
    element.classList.add('pressed');
    this.#flashTimer = setTimeout(() => {
      this.#flashTimer = null;
      if (this.#pointer.buttons === 0) element.classList.remove('pressed');
    }, CLICK_FLASH_MS);
  }

  /** Places the pointer element; it shows only in trackpad mode on a touch screen. */
  draw() {
    const element = this.#element;
    if (!element) return;
    const { frame, viewport: view } = this.#viewport;
    const shown = Boolean(this.#touchUi && !this.#mouseInUse && this.#touchMode() !== 'direct' && frame && view);
    element.hidden = !shown;
    if (!shown) {
      this.#pad?.classList.remove('pointer-under');
      if (this.#touchUi) this.clearBadgeAvoidance();
      return;
    }
    const { pos, buttons } = this.#pointer;
    const left = frame.left - view.left + pos.x * frame.width;
    const top = frame.top - view.top + pos.y * frame.height;
    // The pointer is drawn small on the unzoomed view and reaches full size at 3x zoom.
    const size = 0.42 + 0.58 * clampUnit(((this.#viewport.scale || 1) - 1) / 2);
    element.style.transform = `translate3d(${left.toFixed(1)}px,${top.toFixed(1)}px,0) scale(${size.toFixed(3)})`;

    const clientX = view.left + left;
    const clientY = view.top + top;
    const pad = this.#pad;
    if (pad && !pad.hidden) {
      pad.classList.toggle('pointer-under', insideRoundedTop(this.#padRect(), clientX, clientY));
    }
    this.avoidBadge(clientX, clientY);

    if (buttons !== 0) {
      clearTimeout(this.#flashTimer);
      element.classList.add('pressed');
    } else if (!this.#flashTimer) {
      element.classList.remove('pressed');
    }
  }
}
