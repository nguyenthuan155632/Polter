// The on-screen mouse for touch screens: two buttons that click, hold or drag the remote
// pointer, and a wheel that scrolls (and middle-clicks on tap).
import { byId } from '../../core/dom.js';

/** Finger travel before a held pad button starts dragging. */
const BUTTON_DRAG_START_PX = 3;
/** Finger travel before the wheel starts scrolling. */
const WHEEL_SCROLL_START_PX = 4;
/** Holding the wheel this far from where it started keeps scrolling... */
const WHEEL_HOLD_DEADZONE_PX = 20;
/** ...once the finger has rested this long. */
const WHEEL_HOLD_REST_MS = 280;
const WHEEL_DRAG_GAIN = 2.2;

export function attachMousePad({ input }) {
  const pad = byId('mouse-pad');

  let draggingCount = 0;
  for (const button of pad.querySelectorAll('[data-pad-button]')) {
    const code = Number(button.dataset.padButton);
    let activeDrag = null;
    const release = (event) => {
      if (activeDrag && event?.pointerId != null && event.pointerId !== activeDrag.id) return;
      const wasMoved = Boolean(activeDrag?.moved);
      activeDrag = null;
      if (wasMoved) {
        draggingCount = Math.max(0, draggingCount - 1);
        if (draggingCount === 0) {
          pad.classList.remove('dragging');
          pad.style.setProperty('--dock-tx', '0px');
          pad.style.setProperty('--dock-ty', '0px');
          pad.style.transition = 'transform 0.28s cubic-bezier(0.22, 1, 0.36, 1)';
          pad.style.transform = '';
        }
      }
      if (!button.classList.contains('held')) return;
      button.classList.remove('held');
      if (event?.pointerId != null && button.hasPointerCapture?.(event.pointerId)) {
        button.releasePointerCapture(event.pointerId);
      }
      input.padButtonUp(code);
    };
    button.addEventListener('pointerdown', (event) => {
      event.preventDefault();
      event.stopPropagation();
      if (activeDrag) return;
      button.classList.add('held');
      try {
        button.setPointerCapture?.(event.pointerId);
      } catch {}
      activeDrag = {
        id: event.pointerId,
        startX: event.clientX,
        startY: event.clientY,
        lastX: event.clientX,
        lastY: event.clientY,
        moved: false,
      };
      input.padButtonDown(code);
    });
    button.addEventListener('pointermove', (event) => {
      if (!activeDrag || event.pointerId !== activeDrag.id) return;
      event.preventDefault();
      event.stopPropagation();
      const offsetX = event.clientX - activeDrag.startX;
      const offsetY = event.clientY - activeDrag.startY;
      if (!activeDrag.moved) {
        if (Math.hypot(offsetX, offsetY) < BUTTON_DRAG_START_PX) return;
        activeDrag.moved = true;
        draggingCount += 1;
        pad.classList.add('dragging');
      }
      // The pad follows the finger a little, with a soft limit.
      const tx = (14 * Math.tanh(offsetX / 60)).toFixed(2);
      const ty = ((offsetY < 0 ? 6 : 2) * Math.tanh(offsetY / 50)).toFixed(2);
      pad.style.setProperty('--dock-tx', tx + 'px');
      pad.style.setProperty('--dock-ty', ty + 'px');
      pad.style.transition = 'none';
      pad.style.transform = `translate3d(calc(-50% + ${tx}px), ${ty}px, 0) scale(var(--dock-scale, 1))`;
      const dx = event.clientX - activeDrag.lastX;
      const dy = event.clientY - activeDrag.lastY;
      activeDrag.lastX = event.clientX;
      activeDrag.lastY = event.clientY;
      input.padDrag(dx, dy);
    });
    button.addEventListener('pointerup', release);
    button.addEventListener('pointercancel', release);
    button.addEventListener('lostpointercapture', release);
  }

  const wheel = byId('mouse-wheel');
  if (wheel) {
    let wheelDrag = null;
    let wheelOffset = 0;
    // While the finger rests away from its start point, keeps scrolling at a speed that
    // grows with the distance.
    const tickHeldWheel = (now) => {
      if (!wheelDrag) return;
      const dt = Math.min(0.05, Math.max(0, (now - wheelDrag.lastTickAt) / 1000));
      wheelDrag.lastTickAt = now;
      const offset = wheelDrag.currentY - wheelDrag.startY;
      const distance = Math.abs(offset);
      if (distance >= WHEEL_HOLD_DEADZONE_PX && now - wheelDrag.lastMoveAt >= WHEEL_HOLD_REST_MS && dt > 0) {
        const excess = Math.min(48, distance - WHEEL_HOLD_DEADZONE_PX);
        const speed = 110 + excess * 9;
        const step = Math.sign(offset) * speed * dt;
        wheelOffset = (wheelOffset + step * 0.45) % 600;
        wheel.style.setProperty('--wheel-offset', wheelOffset.toFixed(1) + 'px');
        input.scroll(0, step);
      }
      wheelDrag.autoRaf = requestAnimationFrame(tickHeldWheel);
    };
    const endWheel = (event, triggerTap) => {
      if (!wheelDrag || (event && wheelDrag.id !== event.pointerId)) return;
      const wasScrolled = wheelDrag.scrolled;
      if (wheelDrag.autoRaf) cancelAnimationFrame(wheelDrag.autoRaf);
      if (event?.pointerId != null && wheel.hasPointerCapture?.(event.pointerId)) {
        wheel.releasePointerCapture(event.pointerId);
      }
      wheel.classList.remove('held', 'scrolling');
      wheelDrag = null;
      if (triggerTap && !wasScrolled) {
        input.padButtonDown(1);
        input.padButtonUp(1);
      }
    };
    wheel.addEventListener('pointerdown', (event) => {
      event.preventDefault();
      event.stopPropagation();
      try {
        wheel.setPointerCapture?.(event.pointerId);
      } catch {}
      wheel.classList.add('held');
      const now = performance.now();
      wheelDrag = {
        id: event.pointerId,
        startY: event.clientY,
        lastY: event.clientY,
        currentY: event.clientY,
        scrolled: false,
        lastMoveAt: now,
        lastTickAt: now,
        autoRaf: 0,
      };
    });
    wheel.addEventListener('pointermove', (event) => {
      if (!wheelDrag || wheelDrag.id !== event.pointerId) return;
      event.preventDefault();
      event.stopPropagation();
      const dy = event.clientY - wheelDrag.lastY;
      wheelDrag.currentY = event.clientY;
      if (!wheelDrag.scrolled) {
        if (Math.abs(event.clientY - wheelDrag.startY) < WHEEL_SCROLL_START_PX) return;
        wheelDrag.scrolled = true;
        wheel.classList.remove('held');
        wheel.classList.add('scrolling');
        wheelDrag.lastTickAt = performance.now();
        wheelDrag.autoRaf = requestAnimationFrame(tickHeldWheel);
      }
      if (Math.abs(dy) >= 0.5) {
        wheelDrag.lastMoveAt = performance.now();
      }
      wheelDrag.lastY = event.clientY;
      wheelOffset = (wheelOffset + dy) % 600;
      wheel.style.setProperty('--wheel-offset', wheelOffset.toFixed(1) + 'px');
      input.scroll(0, dy * WHEEL_DRAG_GAIN);
    });
    wheel.addEventListener('pointerup', (event) => endWheel(event, true));
    wheel.addEventListener('pointercancel', (event) => endWheel(event, false));
    wheel.addEventListener('lostpointercapture', (event) => endWheel(event, false));
  }
}
