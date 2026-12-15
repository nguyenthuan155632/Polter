// Touch gestures on the remote stage.
//
// Trackpad mode (default): one finger moves the synthetic pointer, a tap clicks, holding
// 480 ms starts a drag; two fingers scroll or pinch-zoom the local view, a two-finger tap
// right-clicks; three fingers pan the zoomed view. Direct mode: the finger is the pointer.
import { clampUnit } from './keycodes.js';
import { attachTextSink } from './soft-keyboard.js';
import { createTouchPointer } from './touch-pointer.js';

/** Hold time before a resting finger starts a drag in trackpad mode. */
const HOLD_TO_DRAG_MS = 480;

/**
 * Pointer acceleration: 1 for slow steps (<= 3 px), rising to at most 1.45 for fast steps
 * (>= 12 px) on wide frames; frames up to 450 px wide get no acceleration.
 */
export function trackpadAcceleration(frameWidth, stepPx) {
  if (!Number.isFinite(frameWidth) || !Number.isFinite(stepPx)) return 1;
  const maxGain = 1 + 0.45 * clampUnit((frameWidth - 450) / 650);
  return 1 + (maxGain - 1) * clampUnit((stepPx - 3) / 9);
}

const centroid = (touches) => {
  let x = 0;
  let y = 0;
  for (const touch of touches) {
    x += touch.clientX;
    y += touch.clientY;
  }
  return { x: x / touches.length, y: y / touches.length };
};

const fingerSpan = (touches) =>
  Math.hypot(touches[1].clientX - touches[0].clientX, touches[1].clientY - touches[0].clientY);

/**
 * Attaches touch gestures, the synthetic pointer and the text sink. `state` is the input
 * controller's { pos, buttons, sticky } object; the other callbacks come from the controller.
 */
export function attachTouchInput({
  stage,
  viewport,
  touchUi,
  pointerEl,
  textSink,
  touchMode,
  state,
  modifierFlags,
  locate,
  emitPointer,
  deliver,
  transmitNow,
  writeKeyEvent,
  queueInput,
  queuePaste,
  tapKey,
  releaseStickyModifiers,
  takeStickyModifiers,
  releaseTakenModifiers,
  beforePaste,
  onRemoteCopy,
}) {
  const pointer = createTouchPointer({ viewport, touchUi, pointerEl, touchMode, state });

  let gesture;
  let holdTimer;

  // Keeps the pointer inside the visible part of the (zoomed) frame.
  function clampPointerToView() {
    const { frame, viewport: view } = viewport;
    if (!frame || !view) return;
    const left = Math.max(0, (view.left - frame.left) / frame.width);
    const right = Math.min(1, (view.right - frame.left) / frame.width);
    const top = Math.max(0, (view.top - frame.top) / frame.height);
    const bottom = Math.min(1, (view.bottom - frame.top) / frame.height);
    state.pos = {
      x: Math.max(left, Math.min(right, state.pos.x)),
      y: Math.max(top, Math.min(bottom, state.pos.y)),
    };
    pointer.render();
  }

  // Moves the pointer by a finger delta; when zoomed, pans the view to keep it near the edge margin.
  function movePointerBy(dx, dy) {
    const { frame, viewport: view } = viewport;
    if (!frame || !view) return;
    const gain = trackpadAcceleration(frame.width, Math.hypot(dx, dy));
    state.pos = {
      x: clampUnit(state.pos.x + (dx * gain) / frame.width),
      y: clampUnit(state.pos.y + (dy * gain) / frame.height),
    };
    if (viewport.isZoomed && (dx || dy)) {
      const screenX = frame.left + frame.width * state.pos.x;
      const screenY = frame.top + frame.height * state.pos.y;
      const margin = Math.min(32, view.width * 0.12, view.height * 0.12);
      let panX = 0;
      let panY = 0;
      if (screenX < view.left + margin) panX = view.left + margin - screenX;
      else if (screenX > view.right - margin) panX = view.right - margin - screenX;
      if (screenY < view.top + margin) panY = view.top + margin - screenY;
      else if (screenY > view.bottom - margin) panY = view.bottom - margin - screenY;
      if (panX || panY) viewport.panBy(panX, panY);
    }
    pointer.render();
  }

  function endDrag() {
    if (gesture?.drag) emitPointer('up', 0, modifierFlags());
    clearTimeout(holdTimer);
  }

  stage.addEventListener(
    'touchstart',
    (event) => {
      if (!touchUi || !viewport.frame) return;
      pointer.resumeAfterHardwarePointer();
      if (event.cancelable) event.preventDefault();
      endDrag();
      const touches = event.targetTouches;
      const count = touches.length;
      if (!count) return;
      const point = centroid(touches);
      const direct = touchMode() === 'direct' && !state.buttons;
      if (document.activeElement !== textSink) stage.focus({ preventScroll: true });
      gesture = { count, last: point, start: point, direct, moved: false, drag: false };
      if (count >= 3) {
        gesture.kind = 'pan';
      } else if (count === 2) {
        gesture.kind = 'pair';
        gesture.span = fingerSpan(touches);
        gesture.startSpan = gesture.span;
        gesture.target = direct ? locate(point.x, point.y) : state.pos;
        if (gesture.target) state.pos = gesture.target;
      } else if (direct) {
        const target = locate(point.x, point.y);
        if (target) state.pos = target;
        else gesture = null;
      } else {
        movePointerBy(0, 0);
        emitPointer('move', 0, modifierFlags());
        if (!state.buttons) {
          holdTimer = setTimeout(() => {
            if (!gesture) return;
            gesture.drag = true;
            emitPointer('down', 0, modifierFlags());
          }, HOLD_TO_DRAG_MS);
        }
      }
    },
    { passive: false },
  );

  stage.addEventListener(
    'touchmove',
    (event) => {
      if (!gesture || !viewport.frame) return;
      if (event.cancelable) event.preventDefault();
      const active = gesture;
      const touches = event.targetTouches;
      if (touches.length !== active.count) return;
      const point = centroid(touches);
      const dx = point.x - active.last.x;
      const dy = point.y - active.last.y;
      const travel = Math.hypot(dx, dy);
      if (active.count === 2) {
        const span = fingerSpan(touches);
        if (active.kind === 'pair') {
          const spread = Math.abs(span - active.startSpan);
          const totalTravel = Math.hypot(point.x - active.start.x, point.y - active.start.y);
          if (Math.max(spread, totalTravel) < 12) return;
          // Decide once from cumulative motion: spreading zooms, moving together scrolls.
          active.kind = spread >= totalTravel * 0.7 && spread >= 10 ? 'pinch' : 'scroll';
        }
        if (active.kind === 'pinch') {
          if (active.span > 0) viewport.zoomAt((viewport.scale * span) / active.span, active.last, point);
          if (!active.direct) {
            clampPointerToView();
          }
        } else if (active.target) {
          deliver({ type: 'wheel', ...state.pos, dx: -dx, dy: -dy, modifiers: modifierFlags() });
        }
        active.span = span;
      } else {
        if (!active.moved && travel < 3) return;
        clearTimeout(holdTimer);
        if (active.kind === 'pan') {
          viewport.panBy(dx, dy);
        } else {
          if (active.direct) {
            if (!active.drag) emitPointer('down', 0, modifierFlags());
            active.drag = true;
            state.pos = locate(point.x, point.y, true);
          } else {
            movePointerBy(dx, dy);
          }
          emitPointer('move', 0, modifierFlags());
        }
      }
      active.moved = true;
      active.last = point;
    },
    { passive: false },
  );

  stage.addEventListener(
    'touchend',
    (event) => {
      if (!gesture) return;
      if (event.cancelable) event.preventDefault();
      clearTimeout(holdTimer);
      if (event.targetTouches.length) return;
      if (gesture.drag) {
        endDrag();
      } else if (gesture.kind === 'pinch' || gesture.kind === 'pan') {
        if (!gesture.direct) {
          clampPointerToView();
          emitPointer('move', 0, modifierFlags());
        }
      } else if (!gesture.moved && (gesture.count === 1 || gesture.target)) {
        const button = gesture.count === 2 ? 2 : 0;
        pointer.pulseClick();
        emitPointer('down', button, modifierFlags());
        emitPointer('up', button, modifierFlags());
      }
      gesture = null;
    },
    { passive: false },
  );

  stage.addEventListener('touchcancel', () => {
    endDrag();
    gesture = null;
  });

  const textInput = attachTextSink({
    stage,
    textSink,
    state,
    modifierFlags,
    deliver,
    transmitNow,
    writeKeyEvent,
    queueInput,
    queuePaste,
    tapKey,
    releaseStickyModifiers,
    takeStickyModifiers,
    releaseTakenModifiers,
    beforePaste,
    onRemoteCopy,
  });

  return {
    renderPointer: pointer.render,
    avoidBadge: pointer.avoidBadge,
    clearBadgeAvoidance: pointer.clearBadgeAvoidance,
    movePointerBy,
    cancelGesture() {
      clearTimeout(holdTimer);
      gesture = null;
    },
    cancelTextInput: textInput.cancel,
    isGestureActive: () => Boolean(gesture),
    openTextInput: textInput.open,
    closeTextInput: textInput.close,
    isTextInputOpen: textInput.isOpen,
  };
}
