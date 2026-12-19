// Pinch-zoomable view of the remote video for touch screens. Only the video element moves
// (by CSS transform); `frame` is its on-screen rectangle, which input code uses to map touches
// to remote coordinates. The view also leaves room for the on-screen keyboard.
//
// While one host window is shared (keyboard room reserved), the picture is laid out for the
// stage as it is with the keyboard closed, and the host window keeps that size: the keyboard
// never resizes it. Opening the keyboard only lifts the picture, so its bottom edge rests on
// the key strip (a terminal's prompt is usually at the bottom), or less when the place last
// tapped would leave the top of the screen; closing it lowers the picture back to where it was.
// The lift is drawn by transform alone, one animation frame at a time, so `frame` is right at
// every moment, also halfway through. Three fingers pan the hidden top into view.
import { shellKeyboardCover } from '../app/native-shell.js';
import { ClosedRoom } from './closed-room.js';
import { watchLayout } from './layout-watch.js';
import { markPixelExact, onDevicePixel, snapZoom, wholeScale } from './pixel-scale.js';

/** Class that animates the video while it slides for the keyboard (whole displays), and how long it stays on. */
const SLIDE_CLASS = 'keys-pan';
const KEYBOARD_PAN_MS = 240;
/** Gap kept between the pointer and the top of the keyboard. */
const KEYBOARD_ANCHOR_GAP = 36;
/** Pinch range offered on every screen, also landscape phones and 1x streams. */
const MIN_ZOOM_LIMIT = 5;
/**
 * Length of the lift when the keyboard appears in one jump, close to the keyboard's own
 * animation. A browser that reports the keyboard in steps is followed step by step: each
 * step's slide takes as long as the time since the step before.
 */
export const LIFT_SLIDE_MS = 240;
/**
 * A change of the lift up to this size is a step: of a keyboard the browser reports as it
 * moves, or of a suggestion bar. It slides for the time since the step before, at most
 * LIFT_STEP_MS, so steps a frame apart are followed frame by frame.
 */
const LIFT_STEP_PX = 80;
const LIFT_STEP_MS = 80;

/** A keyboard covering more than this of the page lies over it rather than shrinking it. */
const COVERING_PX = 50;
/**
 * After the keyboard was put away, the page may stay short this long (the key strip goes
 * first, the keyboard and the page follow): a shorter stage meanwhile is not the closed room.
 */
const KEYBOARD_LEAVING_MS = 1000;

const midpoint = (box) => ({ x: box.left + box.width / 2, y: box.top + box.height / 2 });
const within = (value, low, high) => Math.min(high, Math.max(low, value));
/** Eases out without passing the goal, so a slide turned around halfway never overshoots. */
const easeOut = (t) => 1 - (1 - t) ** 3;
const clock = () => globalThis.performance?.now?.() ?? Date.now();

/**
 * Where an image of `size` may sit along one axis of a view with `room`: centred when it fits,
 * otherwise anywhere that leaves no gap. `slack` lets it travel that much further towards the
 * start, which is how the picture rises above the keyboard.
 */
function settleOffset(wanted, room, size, slack) {
  if (size > room) return Math.max(room - size - slack, Math.min(0, wanted));
  const centred = (room - size) / 2;
  return slack > 0 ? Math.max(centred - slack, Math.min(centred, wanted)) : centred;
}

/**
 * The zoom that keeps a zoomed view (`kept`, a sightline) for a picture laid out
 * `fittedWidth` CSS pixels wide at zoom 1 from a video of `videoWidth` × `videoHeight` at
 * `density`. The same picture at another resolution (the host lowered or raised the capture
 * size: same shape) keeps its size on screen, so the same part of the host screen stays in
 * view as large as before. Another picture keeps its sharpness: a video pixel as large as one
 * was before. 1 for an unzoomed view.
 */
export function keptZoom(kept, fittedWidth, videoWidth, videoHeight, density) {
  if (!kept?.sharpness || !(fittedWidth > 0 && videoWidth > 0 && videoHeight > 0 && density > 0)) return 1;
  const sameShape = kept.sourceWidth > 0 && kept.sourceHeight > 0 &&
    Math.abs(videoWidth / videoHeight - kept.sourceWidth / kept.sourceHeight) <= 0.01 * (videoWidth / videoHeight);
  if (sameShape && kept.deviceWidth > 0) return kept.deviceWidth / (fittedWidth * density);
  return (kept.sharpness * videoWidth) / (fittedWidth * density);
}

class TouchViewport {
  #stage;
  #video;
  #bounds;
  #frame = null;
  #fitted = { width: 0, height: 0 };
  #source = { width: 0, height: 0 };
  #density = 1;
  #zoom = 1;
  /** The zoom a pinch asks for before it is stopped on a pixel-exact scale (see snapZoom). */
  #wantedZoom = 1;
  #zoomLimit = 1;
  /** Device pixels per stream pixel with the picture fitted (zoom 1). */
  #fitScale = 0;
  /** What a zoomed view showed, kept so the zoom survives the video briefly losing its size. */
  #remembered = null;
  #keyboardInset = 0;
  /** How far the picture was slid automatically to reveal the pointer above the keyboard. */
  #keyboardSlide = 0;
  #movedByUser = false;
  #slideTimer = null;
  #listener = null;
  /** True while the keyboard's room is reserved (a shared window). */
  #reserve = false;
  #closedRoom = new ClosedRoom();
  /** Height of the stage with the keyboard closed, at the current width. */
  #closedHeight = 0;
  /** When the keyboard inset last went to 0. */
  #closedAt = -Infinity;

  // While reserved: the picture's offset in the stage with the keyboard closed, and how far it
  // is lifted for the keyboard now (`lift`, animated towards `liftGoal`).
  #base = { x: 0, y: 0 };
  #lift = 0;
  #liftGoal = 0;
  #liftAnimation = null;
  #liftChangedAt = -Infinity;
  /** The user panned or zoomed with the keyboard open: the lift is theirs until it closes. */
  #liftByUser = false;

  constructor(stage, video) {
    this.#stage = stage;
    this.#video = video;
    watchLayout(stage, video, () => this.#refit());
    this.#refit();
  }

  /** Stage rectangle in client coordinates, as of the last layout. */
  get viewport() {
    return this.#bounds;
  }

  /** On-screen rectangle of the picture, or null while the stage or video has no size. */
  get frame() {
    return this.#frame;
  }

  get scale() {
    return this.#zoom;
  }

  get isZoomed() {
    return this.#zoom > 1;
  }

  get keyboardInset() {
    return this.#keyboardInset;
  }

  /** How far the picture is lifted for the keyboard now (shared windows), in CSS pixels. */
  get lift() {
    return this.#lift;
  }

  set onChange(listener) {
    this.#listener = listener;
  }

  /**
   * Whether the stage may be short of its closed size now: the keyboard is open, or was put
   * away a moment ago, and the browser shrinks the page for it. A keyboard that covers the page
   * leaves the stage whole.
   */
  #pageShrunk() {
    if (this.#keyboardInset === 0) return clock() - this.#closedAt < KEYBOARD_LEAVING_MS;
    const win = globalThis.window;
    const visual = win?.visualViewport;
    const covering = visual && win.innerHeight - visual.height - (visual.offsetTop || 0) > COVERING_PX;
    return !covering && !(shellKeyboardCover() > COVERING_PX);
  }

  /**
   * The stage as it is with the keyboard closed ({ width, height }), measured now: the size a
   * shared window is fitted to. Null while the stage has no size.
   */
  closedStage() {
    const box = this.#stage.getBoundingClientRect();
    if (!(box.width > 0 && box.height > 0)) return null;
    return this.#closedRoom.note(box, this.#pageShrunk());
  }

  /**
   * Lays the picture out for a shared window (`on`) or over the whole stage again as before.
   */
  reserveKeyboardRoom(on) {
    if (this.#reserve === Boolean(on)) return;
    this.#reserve = Boolean(on);
    this.#forgetSlide();
    this.#stopLift(0);
    this.#liftByUser = false;
    this.#refit();
  }

  /**
   * False for a shared window: it is already sized to fill this screen, so zooming would only
   * cut parts of it off.
   */
  get canZoom() {
    return !this.#reserve;
  }

  /**
   * Zooms so that the image point now under `anchor` ends up under `target`. A pinch that
   * passes a zoom where one stream pixel covers a whole number of device pixels (1:1 first of
   * all) rests there for a moment, so the picture can be shown without resampling.
   */
  zoomAt(requested, anchor, target = anchor) {
    if (!this.#frame || !this.canZoom) return;
    this.#takeOver();
    // `requested` builds on the zoom shown; the pinch goes on from the zoom it asked for.
    const wanted = this.#clampZoom((this.#wantedZoom * requested) / this.#zoom);
    this.#show(snapZoom(wanted, this.#fitScale, 1, this.#zoomLimit), this.#fractionAt(anchor), target);
    this.#wantedZoom = wanted;
  }

  #clampZoom(requested) {
    return this.canZoom ? Math.max(1, Math.min(this.#zoomLimit, requested)) : 1;
  }

  /** Moves a zoomed (or keyboard-raised) picture by a client distance. */
  panBy(dx, dy) {
    const frame = this.#frame;
    if (!frame) return;
    if (this.#reserve) {
      this.#panReserved(dx, dy);
      return;
    }
    if (this.#zoom > 1 || this.#keyboardInset > 0) {
      this.#takeOver();
      this.#moveTo(frame.left + dx, frame.top + dy);
    }
  }

  /**
   * Reserves `px` at the bottom for the keyboard and key strip. The point to keep in sight
   * (the remote pointer: where the user last tapped) is given as a client Y, which a whole
   * display uses, and as a height share of the picture (0..1), which a shared window uses.
   * When the keyboard opens the picture slides up; when it closes, back to where it was.
   */
  setKeyboardInset(px, anchorClientY, anchorShare) {
    const anchor = this.#reserve ? anchorShare : anchorClientY;
    const inset = Math.max(0, Number(px) || 0);
    const before = this.#keyboardInset;
    if (this.#reserve) {
      if (inset === before) return;
      this.#keyboardInset = inset;
      if (inset === 0) this.#closedAt = clock();
      if (before === 0 || inset === 0) this.#liftByUser = false;
      this.#remeasure();
      return;
    }
    if (anchor == null && inset === before) return;
    this.#keyboardInset = inset;
    this.#slideWholeDisplay(inset, before, anchor);
  }

  // ----- a whole display: the picture slides within the stage (unchanged from before) -----

  #slideWholeDisplay(inset, before, anchorClientY) {
    const frame = this.#frame;
    const bounds = this.#bounds;
    if (!frame || !bounds) return;
    let wantedTop = frame.top;
    if (inset === 0) {
      if (before > 0 && !this.#movedByUser) wantedTop -= this.#keyboardSlide;
      this.#forgetSlide();
    } else {
      if (before === 0) this.#forgetSlide();
      if (!this.#movedByUser && Number.isFinite(anchorClientY)) {
        const covered = anchorClientY - (bounds.top + bounds.height - inset - KEYBOARD_ANCHOR_GAP);
        if (covered > 0) wantedTop -= covered;
      }
    }

    const offsetNow = frame.top - bounds.top;
    const offset = settleOffset(wantedTop - bounds.top, bounds.height, frame.height, inset);
    const travel = offset - offsetNow;
    if (Math.abs(travel) > 0.5) {
      if (inset > 0 && !this.#movedByUser) this.#keyboardSlide += travel;
      this.#animateSlide();
      this.#moveTo(frame.left, bounds.top + offset);
    }
  }

  #forgetSlide() {
    this.#keyboardSlide = 0;
    this.#movedByUser = false;
  }

  #animateSlide() {
    this.#endSlideAnimation();
    const { classList } = this.#video;
    classList?.add(SLIDE_CLASS);
    this.#slideTimer = setTimeout(() => {
      this.#slideTimer = null;
      classList?.remove(SLIDE_CLASS);
    }, KEYBOARD_PAN_MS);
    this.#slideTimer?.unref?.();
  }

  #endSlideAnimation() {
    clearTimeout(this.#slideTimer);
    this.#slideTimer = null;
    this.#video.classList?.remove(SLIDE_CLASS);
  }

  // ----- a shared window: laid out for the closed stage, lifted for the keyboard -----

  /** Bottom of the room above the keyboard and key strip, in stage coordinates. */
  #roomBottom() {
    return Math.max(1, this.#bounds.height - this.#keyboardInset);
  }

  /** The lift that sets the picture's bottom edge on the key strip (none when it already ends above it). */
  #restingLift() {
    return Math.max(0, this.#base.y + this.#fitted.height * this.#zoom - this.#roomBottom());
  }

  /**
   * The lift the keyboard calls for: the picture's bottom edge rests on the key strip, since
   * what is typed into (a terminal's prompt) is most often at the bottom of a window. Where
   * the user panned to is kept.
   */
  #wantedLift() {
    if (this.#keyboardInset === 0) return 0;
    const resting = this.#restingLift();
    return this.#liftByUser ? within(this.#liftGoal, 0, resting) : resting;
  }

  // The stage may have changed height (a keyboard that shrinks the page) or the inset moved:
  // the lift follows, unless the width changed, which lays the picture out anew.
  #remeasure() {
    const box = this.#stage.getBoundingClientRect();
    if (!this.#bounds || Math.abs(box.width - this.#bounds.width) > 0.5 || !this.#frame) {
      this.#refit();
      return;
    }
    this.#bounds = box;
    this.#closedHeight = this.#closedRoom.note(box, this.#pageShrunk()).height;
    this.#liftTo(this.#wantedLift(), true);
  }

  /**
   * Moves the lift to `goal`: at once, or sliding from where the picture is now, for
   * LIFT_SLIDE_MS or, for a step, less (see LIFT_STEP_PX). Asking for the goal already being
   * slid to changes nothing.
   */
  #liftTo(goal, animated) {
    const running = this.#liftAnimation;
    if (running && Math.abs(running.to - goal) < 0.5) return;
    if (!running && Math.abs(goal - this.#liftGoal) < 0.5 && Math.abs(goal - this.#lift) < 0.5) return;
    const change = Math.abs(goal - this.#liftGoal);
    this.#liftGoal = goal;
    const now = clock();
    const sinceLast = now - this.#liftChangedAt;
    this.#liftChangedAt = now;
    const raf = globalThis.requestAnimationFrame;
    const still = globalThis.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches === true;
    if (!animated || still || typeof raf !== 'function' || Math.abs(goal - this.#lift) < 0.5) {
      this.#stopLift(goal);
      this.#paint();
      return;
    }
    const duration = change <= LIFT_STEP_PX ? Math.min(LIFT_STEP_MS, Math.max(0, sinceLast)) : LIFT_SLIDE_MS;
    if (duration < 1) {
      this.#stopLift(goal);
      this.#paint();
      return;
    }
    if (running) globalThis.cancelAnimationFrame?.(running.handle);
    const animation = { from: this.#lift, to: goal, start: now, duration, handle: 0 };
    const frame = () => {
      if (this.#liftAnimation !== animation) return;
      const t = Math.min(1, (clock() - animation.start) / animation.duration);
      this.#lift = animation.from + (animation.to - animation.from) * easeOut(t);
      this.#paint();
      if (t < 1) animation.handle = raf(frame);
      else this.#liftAnimation = null;
    };
    this.#liftAnimation = animation;
    animation.handle = raf(frame);
  }

  /** Ends a slide in progress, leaving the lift at `at` (where it is now by default). */
  #stopLift(at = this.#lift) {
    if (this.#liftAnimation) globalThis.cancelAnimationFrame?.(this.#liftAnimation.handle);
    this.#liftAnimation = null;
    this.#lift = at;
  }

  // A pan with the keyboard open moves the picture between its top and its resting place;
  // past those (a zoomed picture) the closed layout pans too.
  #panReserved(dx, dy) {
    if (this.#keyboardInset === 0) {
      if (this.#zoom > 1) this.#moveTo(this.#frame.left + dx, this.#frame.top + dy);
      return;
    }
    this.#stopLift();
    const base = this.#base;
    const height = this.#fitted.height * this.#zoom;
    const top = base.y - this.#lift;
    const highest = Math.min(base.y - this.#restingLift(), this.#roomBottom() - height);
    const lowest = Math.max(base.y, 0);
    const next = within(top + dy, Math.min(highest, lowest), lowest);
    if (next > base.y) base.y = next;
    this.#lift = base.y - next;
    this.#liftGoal = this.#lift;
    this.#liftByUser = true;
    if (dx && this.#zoom > 1) {
      const width = this.#fitted.width * this.#zoom;
      base.x = settleOffset(base.x + dx, this.#bounds.width, width, 0);
    }
    this.#paint();
  }

  /** Draws the picture at its closed place less the lift, and reports the new frame. */
  #paint() {
    const zoom = this.#zoom;
    const width = this.#fitted.width * zoom;
    const height = this.#fitted.height * zoom;
    this.#place(this.#base.x, this.#base.y - this.#lift, width, height);
  }

  /**
   * Puts the picture at offset (x, y) in the stage and reports the new frame. At a
   * whole-number scale (1:1 above all) its edges go on whole device pixels, so each stream
   * pixel lands on its own device pixels; any other scale resamples wherever it sits.
   */
  #place(x, y, width, height) {
    const bounds = this.#bounds;
    const zoom = this.#zoom;
    const exact = wholeScale(this.#fitScale * zoom) > 0;
    const left = exact ? onDevicePixel(x, bounds.left, this.#density) : x;
    const top = exact ? onDevicePixel(y, bounds.top, this.#density) : y;
    this.#frame = { left: bounds.left + left, top: bounds.top + top, width, height };
    this.#video.style.transform = `translate3d(${left}px,${top}px,0) scale(${zoom})`;
    markPixelExact(this.#video, this.#fitScale * zoom);
    this.#remembered = zoom > 1 ? this.#sightline() : null;
    this.#listener?.();
  }

  // ----- shared by both -----

  // A zoom or pan by the user: from here on the keyboard no longer moves the picture back.
  #takeOver() {
    this.#endSlideAnimation();
    this.#keyboardSlide = 0;
    this.#movedByUser = this.#keyboardInset > 0;
    if (this.#reserve && this.#keyboardInset > 0) {
      this.#stopLift();
      this.#liftGoal = this.#lift;
      this.#liftByUser = true;
    }
  }

  /** Position of a client point inside the picture, as fractions of its width and height. */
  #fractionAt(point) {
    const frame = this.#frame;
    return { u: (point.x - frame.left) / frame.width, v: (point.y - frame.top) / frame.height };
  }

  // The picture's sharpness (device pixels per video pixel) and width in device pixels, and
  // the image point at the middle of the view.
  #sightline() {
    return {
      sharpness: (this.#frame.width / this.#source.width) * this.#density,
      deviceWidth: this.#frame.width * this.#density,
      ...this.#fractionAt(midpoint(this.#bounds)),
      sourceWidth: this.#source.width,
      sourceHeight: this.#source.height,
    };
  }

  // The sightline a new layout should keep: the current one, or the remembered one when the
  // same video comes back after a spell without a size.
  #sightlineToKeep(videoWidth, videoHeight) {
    if (this.#frame) {
      const current = this.#sightline();
      return this.#zoom > 1 ? current : { ...current, sharpness: 0 };
    }
    const kept = this.#remembered;
    if (kept?.sourceWidth === videoWidth && kept.sourceHeight === videoHeight) return kept;
    this.#remembered = null;
    return { u: 0.5, v: 0.5, sharpness: 0 };
  }

  // Lays the picture out again after the stage, video or density changed. For a shared window
  // a change of the stage's height alone (a keyboard that shrinks the page) only moves the lift.
  #refit() {
    const bounds = this.#stage.getBoundingClientRect();
    const { videoWidth, videoHeight } = this.#video;
    const keyboardOpen = this.#keyboardInset > 0;
    const closedHeight = bounds.width && bounds.height ? this.#closedRoom.note(bounds, this.#pageShrunk()).height : 0;
    if (!(bounds.width && bounds.height && videoWidth && videoHeight)) {
      this.#frame = null;
      this.#zoom = this.#wantedZoom = 1;
      this.#zoomLimit = 1;
      markPixelExact(this.#video, 0);
      this.#listener?.();
      return;
    }
    const density = window.devicePixelRatio;
    const sameLayout =
      this.#reserve &&
      this.#frame &&
      Math.abs(bounds.width - this.#bounds.width) <= 0.5 &&
      closedHeight === this.#closedHeight &&
      density === this.#density &&
      videoWidth === this.#source.width &&
      videoHeight === this.#source.height;
    if (sameLayout) {
      this.#bounds = bounds;
      this.#liftTo(this.#wantedLift(), true);
      return;
    }
    const keep = this.#sightlineToKeep(videoWidth, videoHeight);
    const roomHeight = this.#reserve ? closedHeight : bounds.height;
    const fit = Math.min(bounds.width / videoWidth, roomHeight / videoHeight);
    this.#bounds = bounds;
    this.#closedHeight = closedHeight;
    this.#density = density;
    this.#source = { width: videoWidth, height: videoHeight };
    this.#fitted = { width: videoWidth * fit, height: videoHeight * fit };
    this.#fitScale = fit * density;
    this.#zoomLimit = Math.max(MIN_ZOOM_LIMIT, 2 / (fit * density));
    const { style } = this.#video;
    style.width = `${this.#fitted.width}px`;
    style.height = `${this.#fitted.height}px`;
    this.#endSlideAnimation();
    if (this.#reserve) {
      // A new layout (picture, rotation): drawn in place, no slide.
      this.#stopLift(0);
      this.#liftByUser = false;
    }
    this.#show(keptZoom(keep, this.#fitted.width, videoWidth, videoHeight, density), keep, midpoint(bounds));
    if (this.#reserve && keyboardOpen) this.#liftTo(this.#wantedLift(), false);
  }

  #moveTo(left, top) {
    this.#show(this.#zoom, { u: 0, v: 0 }, { x: left, y: top });
  }

  // Applies a zoom level with the image point (u, v) under the client point `at`, as far as
  // the limits allow. For a shared window `at` is where the point is shown now, lift included.
  #show(requested, { u, v }, at) {
    const bounds = this.#bounds;
    // A shared window is never zoomed, whatever zoom the display it replaced was shown at.
    const zoom = this.#clampZoom(requested);
    const width = this.#fitted.width * zoom;
    const height = this.#fitted.height * zoom;
    const x = settleOffset(at.x - bounds.left - u * width, bounds.width, width, 0);
    this.#zoom = this.#wantedZoom = zoom;
    if (this.#reserve) {
      if (this.#liftAnimation) this.#stopLift();
      const y = settleOffset(at.y + this.#lift - bounds.top - v * height, this.#closedHeight, height, 0);
      this.#base = { x, y };
      this.#lift = within(this.#lift, 0, this.#keyboardInset > 0 ? this.#restingLift() : 0);
      this.#liftGoal = this.#lift;
      this.#paint();
      return;
    }
    const y = settleOffset(at.y - bounds.top - v * height, bounds.height, height, this.#keyboardInset);
    this.#place(x, y, width, height);
  }
}

export function createTouchViewport(stage, video) {
  return new TouchViewport(stage, video);
}
