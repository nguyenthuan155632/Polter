// Recognises touch gestures on the remote stage.
//
// Trackpad mode (the default): one finger steers the drawn pointer, a tap clicks, and a
// finger resting for 480 ms starts a drag. Two fingers either scroll or pinch-zoom the local
// view, and a two-finger tap right-clicks. Three fingers pan the zoomed view.
// Direct mode: the finger itself is the pointer.

/** How long a finger rests before it starts a drag in trackpad mode. */
const HOLD_TO_DRAG_MS = 480;
/** One finger (or three) must travel this far before the touch counts as movement. */
const MOVE_DEADZONE_PX = 3;
/** Two fingers must spread or travel this far before the gesture is told apart. */
const PAIR_DEADZONE_PX = 12;
/** A pair is a pinch when its spread is at least this, and at least this share of its travel. */
const PINCH_MIN_SPREAD_PX = 10;
const PINCH_SPREAD_RATIO = 0.7;

function midpoint(touches) {
  let sumX = 0;
  let sumY = 0;
  for (const { clientX, clientY } of touches) {
    sumX += clientX;
    sumY += clientY;
  }
  return { x: sumX / touches.length, y: sumY / touches.length };
}

function fingerSpan([first, second]) {
  return Math.hypot(second.clientX - first.clientX, second.clientY - first.clientY);
}

/**
 * Installs the touch handlers on the stage. `pointer` is the remote pointer (pos, buttons,
 * locate, emit), `cursor` its drawn counterpart, `keys` supplies the sticky modifier flags
 * and `queue` takes the wheel messages. Answers { cancel(), isActive() }.
 */
export function attachTouchGestures({ stage, viewport, touchUi, textSink, touchMode, pointer, cursor, keys, queue }) {
  // The gesture in progress: { kind, fingers, origin, last, direct, moved, dragging } plus,
  // for two fingers, { span, firstSpan, target }. `kind` is 'trackpad' or 'finger' for one
  // finger, 'pan' for three or more, and for two 'pair' until it resolves to 'pinch' or 'scroll'.
  let gesture = null;
  let holdTimer = 0;

  const emit = (action, button = 0) => pointer.emit(action, button, keys.flagsWith());

  function click(button) {
    cursor.flash();
    emit('down', button);
    emit('up', button);
  }

  function releaseDrag() {
    if (gesture?.dragging) emit('up');
    clearTimeout(holdTimer);
  }

  function holdElapsed() {
    if (!gesture) return;
    gesture.dragging = true;
    emit('down');
  }

  // After the view was zoomed or panned, the drawn pointer may lie outside it.
  function bringPointerIntoView(ended) {
    if (ended.direct) return;
    cursor.keepInView();
    emit('move');
  }

  function tapOrRelease(ended) {
    if (ended.dragging) releaseDrag();
    else if (!ended.moved) click(0);
  }

  // What lifting the last finger does, by the kind the gesture ended as.
  const lift = {
    trackpad: tapOrRelease,
    finger: tapOrRelease,
    pair(ended) {
      if (ended.target) click(2);
    },
    scroll() {},
    pinch: bringPointerIntoView,
    pan: bringPointerIntoView,
  };

  function onStart(event) {
    if (!touchUi || !viewport.frame) return;
    cursor.wake();
    if (event.cancelable) event.preventDefault();
    releaseDrag();
    const touches = event.targetTouches;
    const fingers = touches.length;
    if (fingers === 0) return;
    const at = midpoint(touches);
    const direct = touchMode() === 'direct' && pointer.buttons === 0;
    if (document.activeElement !== textSink) stage.focus({ preventScroll: true });
    const kind = fingers > 2 ? 'pan' : fingers === 2 ? 'pair' : direct ? 'finger' : 'trackpad';
    gesture = { kind, fingers, origin: at, last: at, direct, moved: false, dragging: false };
    if (kind === 'pair') {
      gesture.span = fingerSpan(touches);
      gesture.firstSpan = gesture.span;
      // Scrolling acts where the pointer is; in direct mode, where the fingers are.
      const target = direct ? pointer.locate(at.x, at.y) : pointer.pos;
      gesture.target = target;
      if (target) pointer.pos = target;
    } else if (kind === 'finger') {
      const target = pointer.locate(at.x, at.y);
      if (target) pointer.pos = target;
      else gesture = null;
    } else if (kind === 'trackpad') {
      cursor.nudge(0, 0);
      emit('move');
      if (pointer.buttons === 0) holdTimer = setTimeout(holdElapsed, HOLD_TO_DRAG_MS);
    }
  }

  // Two fingers. The gesture is classified once, from the motion since it began: fingers
  // moving apart zoom the view, fingers moving together scroll the host.
  function movePair(active, touches, at, dx, dy) {
    const span = fingerSpan(touches);
    if (active.kind === 'pair') {
      const spread = Math.abs(span - active.firstSpan);
      const travel = Math.hypot(at.x - active.origin.x, at.y - active.origin.y);
      if (spread < PAIR_DEADZONE_PX && travel < PAIR_DEADZONE_PX) return false;
      const pinching = spread >= PINCH_MIN_SPREAD_PX && spread >= travel * PINCH_SPREAD_RATIO;
      active.kind = pinching ? 'pinch' : 'scroll';
    }
    if (active.kind === 'pinch') {
      if (active.span > 0) viewport.zoomAt((viewport.scale * span) / active.span, active.last, at);
      if (!active.direct) cursor.keepInView();
    } else if (active.target) {
      const { x, y } = pointer.pos;
      queue.post({ type: 'wheel', x, y, dx: -dx, dy: -dy, modifiers: keys.flagsWith() });
    }
    active.span = span;
    return true;
  }

  // One finger, or three and more.
  function moveSolo(active, at, dx, dy) {
    if (!active.moved && Math.hypot(dx, dy) < MOVE_DEADZONE_PX) return false;
    clearTimeout(holdTimer);
    if (active.kind === 'pan') {
      viewport.panBy(dx, dy);
      return true;
    }
    if (active.kind === 'finger') {
      if (!active.dragging) emit('down');
      active.dragging = true;
      pointer.pos = pointer.locate(at.x, at.y, true);
    } else {
      cursor.nudge(dx, dy);
    }
    emit('move');
    return true;
  }

  function onMove(event) {
    const active = gesture;
    if (!active || !viewport.frame) return;
    if (event.cancelable) event.preventDefault();
    const touches = event.targetTouches;
    if (touches.length !== active.fingers) return;
    const at = midpoint(touches);
    const dx = at.x - active.last.x;
    const dy = at.y - active.last.y;
    const tracked = active.fingers === 2 ? movePair(active, touches, at, dx, dy) : moveSolo(active, at, dx, dy);
    if (!tracked) return;
    active.moved = true;
    active.last = at;
  }

  function onEnd(event) {
    const ended = gesture;
    if (!ended) return;
    if (event.cancelable) event.preventDefault();
    clearTimeout(holdTimer);
    if (event.targetTouches.length > 0) return;
    lift[ended.kind](ended);
    gesture = null;
  }

  // These handlers call preventDefault, so they cannot be passive.
  const cancelling = { passive: false };
  stage.addEventListener('touchstart', onStart, cancelling);
  stage.addEventListener('touchmove', onMove, cancelling);
  stage.addEventListener('touchend', onEnd, cancelling);
  stage.addEventListener('touchcancel', () => {
    releaseDrag();
    gesture = null;
  });

  return {
    cancel() {
      clearTimeout(holdTimer);
      gesture = null;
    },
    isActive: () => gesture !== null,
  };
}
