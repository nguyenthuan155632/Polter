// Recognises touch gestures on the remote stage.
//
// Trackpad mode (the default): one finger steers the drawn pointer, a tap clicks, and a
// finger resting for 480 ms starts a drag. Two fingers either scroll or pinch-zoom the local
// view, and a two-finger tap right-clicks. A scroll whose fingers lift while moving glides on
// and slows down by itself. Three fingers pan the zoomed view.
// Direct mode: the finger itself is the pointer.
//
// While a window is shared, a quick sideways two-finger flick switches the app's tab instead
// of scrolling (see the FLICK_ constants).

/** How long a finger rests before it starts a drag in trackpad mode. */
const HOLD_TO_DRAG_MS = 480;
/** One finger (or three) must travel this far before the touch counts as movement. */
const MOVE_DEADZONE_PX = 3;
/** Two fingers must spread or travel this far before the gesture is told apart. */
const PAIR_DEADZONE_PX = 12;
/** A pair is a pinch when its spread is at least this, and at least this share of its travel. */
const PINCH_MIN_SPREAD_PX = 10;
const PINCH_SPREAD_RATIO = 0.7;

// Two-finger flicks. A pair that has travelled PAIR_DEADZONE_PX is told apart as before; when
// its travel so far is mostly sideways (horizontal at least FLICK_AXIS_RATIO times vertical,
// within about 27 degrees of horizontal) it may be a flick, and its wheel deltas are held back
// instead of sent. Anything steeper scrolls at once, exactly as without flicks, so vertical
// scrolling gets no delay and a fast vertical scroll can never become a flick. A held pair
// is a flick when its fingers lift within FLICK_MAX_MS of touching down, after at least
// FLICK_MIN_PX of sideways travel at an average of FLICK_MIN_SPEED px/ms or more, still
// within the angle. Otherwise (slower, longer, shorter or turning steeper) it is a sideways
// scroll: the held deltas go out in one wheel message and it scrolls on from there. At worst
// a sideways scroll starts FLICK_MAX_MS late, which only matters for horizontal scrolling.
/** Sideways travel must be at least this many times the vertical travel. */
const FLICK_AXIS_RATIO = 2;
/** A flick lifts within this long of touching down; a longer pair is a drag. */
export const FLICK_MAX_MS = 300;
/** Least sideways travel of a flick, in CSS pixels (about a third of a phone's width). */
const FLICK_MIN_PX = 40;
/** Least average sideways speed of a flick, in CSS pixels per ms (300 px/s). */
const FLICK_MIN_SPEED = 0.3;

// Scroll momentum. The speed of a scroll is taken over its last GLIDE_WINDOW_MS; fingers that
// lift faster than GLIDE_MIN_SPEED let it glide on, the speed falling to 1/e every
// GLIDE_DECAY_MS until it is under GLIDE_STOP_SPEED. Fingers that rested for GLIDE_REST_MS
// before lifting stop the scroll where it is.
const GLIDE_WINDOW_MS = 100;
const GLIDE_REST_MS = 60;
/** Speeds in CSS pixels per ms. */
const GLIDE_MIN_SPEED = 0.25;
const GLIDE_STOP_SPEED = 0.02;
const GLIDE_DECAY_MS = 325;
const GLIDE_FRAME_MS = 16;

/**
 * The speed ({ vx, vy } in pixels per ms) a scroll glides on with after its fingers lift at
 * `liftedAt`, from `track`, the scroll's positions as [{ at, x, y }] in the order made; null
 * when the fingers had come to rest or were too slow.
 */
export function glideSpeed(track, liftedAt) {
  const last = track.at(-1);
  if (!last || liftedAt - last.at > GLIDE_REST_MS) return null;
  const first = track.find((point) => last.at - point.at <= GLIDE_WINDOW_MS);
  const elapsed = last.at - first.at;
  if (!(elapsed > 0)) return null;
  const vx = (last.x - first.x) / elapsed;
  const vy = (last.y - first.y) / elapsed;
  return Math.hypot(vx, vy) >= GLIDE_MIN_SPEED ? { vx, vy } : null;
}

/**
 * One step of a glide at speed ({ vx, vy }) lasting `elapsed` ms: how far it scrolls
 * ({ dx, dy }) and the speed it has left (`speed`, null once it has stopped).
 */
export function glideStep({ vx, vy }, elapsed) {
  const kept = Math.exp(-elapsed / GLIDE_DECAY_MS);
  const reach = GLIDE_DECAY_MS * (1 - kept);
  const speed = { vx: vx * kept, vy: vy * kept };
  const moving = Math.hypot(speed.vx, speed.vy) >= GLIDE_STOP_SPEED;
  return { dx: vx * reach, dy: vy * reach, speed: moving ? speed : null };
}

const mostlySideways = (dx, dy) => Math.abs(dx) >= FLICK_AXIS_RATIO * Math.abs(dy);

/**
 * The tab step of a two-finger move of (dx, dy) CSS pixels lasting `elapsed` ms: 1 (next tab)
 * for a flick to the left, -1 (previous tab) for one to the right, 0 for no flick.
 */
export function flickStep(dx, dy, elapsed) {
  if (!(elapsed >= 0) || elapsed > FLICK_MAX_MS) return 0;
  if (Math.abs(dx) < FLICK_MIN_PX || !mostlySideways(dx, dy)) return 0;
  if (Math.abs(dx) / Math.max(elapsed, 1) < FLICK_MIN_SPEED) return 0;
  return dx < 0 ? 1 : -1;
}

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
 * and `queue` takes the wheel messages. `flicks()` says whether two-finger flicks switch tabs
 * now, and `onFlick(step)` switches (1 next, -1 previous); `now()` is the clock in ms.
 * Answers { cancel(), isActive() }.
 */
export function attachTouchGestures({
  stage,
  viewport,
  touchUi,
  textSink,
  touchMode,
  pointer,
  cursor,
  keys,
  queue,
  flicks = () => false,
  onFlick = () => {},
  now = () => performance.now(),
}) {
  // The gesture in progress: { kind, fingers, origin, last, direct, moved, dragging, began }
  // plus, for two fingers, { span, firstSpan, target, held }. `kind` is 'trackpad' or 'finger'
  // for one finger, 'pan' for three or more, and for two 'pair' until it resolves to 'pinch',
  // 'scroll' or 'swipe' (a possible flick, whose wheel deltas are `held`), then 'flicked'.
  let gesture = null;
  let holdTimer = 0;
  let swipeTimer = 0;
  let glideTimer = 0;

  const emit = (action, button = 0) => pointer.emit(action, button, keys.flagsWith());

  function click(button) {
    cursor.flash();
    emit('down', button);
    emit('up', button);
  }

  function releaseDrag() {
    if (gesture?.dragging) emit('up');
    clearTimeout(holdTimer);
    clearTimeout(swipeTimer);
  }

  const postWheel = (dx, dy) => {
    const { x, y } = pointer.pos;
    queue.post({ type: 'wheel', x, y, dx, dy, modifiers: keys.flagsWith() });
  };

  function stopGlide() {
    clearTimeout(glideTimer);
    glideTimer = 0;
  }

  // The scroll's fingers lifted: it glides on while it has speed left.
  function glide(ended) {
    let speed = glideSpeed(ended.track ?? [], now());
    let before = now();
    const step = () => {
      const at = now();
      const moved = at > before ? glideStep(speed, at - before) : null;
      if (!moved) {
        glideTimer = 0;
        return;
      }
      before = at;
      postWheel(moved.dx, moved.dy);
      speed = moved.speed;
      glideTimer = speed ? setTimeout(step, GLIDE_FRAME_MS) : 0;
    };
    if (speed) glideTimer = setTimeout(step, GLIDE_FRAME_MS);
  }

  // A scroll step: sent, and noted for the glide after it.
  function scrollBy(active, dx, dy) {
    postWheel(dx, dy);
    const track = (active.track ??= []);
    const last = track.at(-1) ?? { x: 0, y: 0 };
    track.push({ at: now(), x: last.x + dx, y: last.y + dy });
    while (track.length > 2 && track.at(-1).at - track[1].at > GLIDE_WINDOW_MS) track.shift();
  }

  // A possible flick turned out to be a sideways scroll: the held deltas go out now.
  function swipeIsScroll(active) {
    clearTimeout(swipeTimer);
    active.kind = 'scroll';
    const { dx, dy } = active.held;
    if (active.target && (dx || dy)) postWheel(dx, dy);
  }

  // The first finger of a possible flick lifted: switch a tab, or scroll after all.
  function settleSwipe(active) {
    clearTimeout(swipeTimer);
    const step = flickStep(active.last.x - active.origin.x, active.last.y - active.origin.y, now() - active.began);
    if (!step) {
      swipeIsScroll(active);
      return;
    }
    active.kind = 'flicked';
    onFlick(step);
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
    scroll: glide,
    swipe: settleSwipe,
    flicked() {},
    pinch: bringPointerIntoView,
    pan: bringPointerIntoView,
  };

  function onStart(event) {
    if (!touchUi || !viewport.frame) return;
    cursor.wake();
    if (event.cancelable) event.preventDefault();
    stopGlide();
    releaseDrag();
    const touches = event.targetTouches;
    const fingers = touches.length;
    if (fingers === 0) return;
    const at = midpoint(touches);
    const direct = touchMode() === 'direct' && pointer.buttons === 0;
    if (document.activeElement !== textSink) stage.focus({ preventScroll: true });
    const kind = fingers > 2 ? 'pan' : fingers === 2 ? 'pair' : direct ? 'finger' : 'trackpad';
    gesture = { kind, fingers, origin: at, last: at, direct, moved: false, dragging: false, began: now() };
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
      // Where the view cannot zoom (a shared window), two fingers always scroll.
      const spreading = spread >= PINCH_MIN_SPREAD_PX && spread >= travel * PINCH_SPREAD_RATIO;
      const pinching = spreading && viewport.canZoom !== false;
      active.kind = pinching ? 'pinch' : 'scroll';
      const sideways = mostlySideways(at.x - active.origin.x, at.y - active.origin.y);
      if (!pinching && sideways && flicks()) {
        active.kind = 'swipe';
        active.held = { dx: 0, dy: 0 };
        const left = FLICK_MAX_MS - (now() - active.began);
        swipeTimer = setTimeout(() => {
          if (gesture === active && active.kind === 'swipe') swipeIsScroll(active);
        }, Math.max(0, left));
      }
    }
    if (active.kind === 'swipe') {
      const overdue = now() - active.began > FLICK_MAX_MS;
      const steep = !mostlySideways(at.x - active.origin.x, at.y - active.origin.y);
      if (overdue || steep) swipeIsScroll(active);
    }
    if (active.kind === 'pinch') {
      if (active.span > 0) viewport.zoomAt((viewport.scale * span) / active.span, active.last, at);
      if (!active.direct) cursor.keepInView();
    } else if (active.kind === 'swipe') {
      active.held.dx -= dx;
      active.held.dy -= dy;
    } else if (active.kind === 'scroll' && active.target) {
      scrollBy(active, -dx, -dy);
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
    // Fingers of a flick rarely lift together: the first one up decides.
    if (ended.kind === 'swipe') settleSwipe(ended);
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
    stopGlide();
    gesture = null;
  });

  return {
    cancel() {
      clearTimeout(holdTimer);
      clearTimeout(swipeTimer);
      stopGlide();
      gesture = null;
    },
    isActive: () => gesture !== null,
  };
}
