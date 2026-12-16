// Pinch-zoomable view of the remote video for touch screens. Only the video element moves
// (by CSS transform); `frame` is its on-screen rectangle, which input code uses to map touches
// to remote coordinates. The view also leaves room for the on-screen keyboard.
import { watchLayout } from './layout-watch.js';

/** Class that animates the video while it slides for the keyboard, and how long it stays on. */
const SLIDE_CLASS = 'keys-pan';
const KEYBOARD_PAN_MS = 240;
/** Gap kept between the pointer and the top of the keyboard. */
const KEYBOARD_ANCHOR_GAP = 36;
/** Pinch range offered on every screen, also landscape phones and 1x streams. */
const MIN_ZOOM_LIMIT = 5;

const midpoint = (box) => ({ x: box.left + box.width / 2, y: box.top + box.height / 2 });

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

class TouchViewport {
  #stage;
  #video;
  #bounds;
  #frame = null;
  #fitted = { width: 0, height: 0 };
  #source = { width: 0, height: 0 };
  #density = 1;
  #zoom = 1;
  #zoomLimit = 1;
  /** What a zoomed view showed, kept so the zoom survives the video briefly losing its size. */
  #remembered = null;
  #keyboardInset = 0;
  /** How far the picture was slid automatically to reveal the pointer above the keyboard. */
  #keyboardSlide = 0;
  #movedByUser = false;
  #slideTimer = null;
  #listener = null;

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

  set onChange(listener) {
    this.#listener = listener;
  }

  /** Zooms so that the image point now under `anchor` ends up under `target`. */
  zoomAt(requested, anchor, target = anchor) {
    if (!this.#frame) return;
    this.#takeOver();
    this.#show(requested, this.#fractionAt(anchor), target);
  }

  /** Moves a zoomed (or keyboard-raised) picture by a client distance. */
  panBy(dx, dy) {
    const frame = this.#frame;
    if (!frame) return;
    if (this.#zoom > 1 || this.#keyboardInset > 0) {
      this.#takeOver();
      this.#moveTo(frame.left + dx, frame.top + dy);
    }
  }

  /**
   * Reserves `px` at the bottom for the keyboard. When it opens, the image slides up so the
   * point at anchorClientY stays visible; when it closes, that automatic slide is undone unless
   * the user panned meanwhile.
   */
  setKeyboardInset(px, anchorClientY) {
    const inset = Math.max(0, Number(px) || 0);
    const before = this.#keyboardInset;
    if (anchorClientY == null && inset === before) return;
    this.#keyboardInset = inset;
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

  // A zoom or pan by the user: from here on the keyboard no longer moves the picture back.
  #takeOver() {
    this.#endSlideAnimation();
    this.#keyboardSlide = 0;
    this.#movedByUser = this.#keyboardInset > 0;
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

  /** Position of a client point inside the picture, as fractions of its width and height. */
  #fractionAt(point) {
    const frame = this.#frame;
    return { u: (point.x - frame.left) / frame.width, v: (point.y - frame.top) / frame.height };
  }

  // Sharpness (video pixels per device pixel) and image point at the middle of the view.
  #sightline() {
    return {
      sharpness: (this.#frame.width / this.#source.width) * this.#density,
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

  // Lays the picture out again after the stage, video or density changed.
  #refit() {
    const bounds = this.#stage.getBoundingClientRect();
    const { videoWidth, videoHeight } = this.#video;
    if (!(bounds.width && bounds.height && videoWidth && videoHeight)) {
      this.#frame = null;
      this.#zoom = 1;
      this.#zoomLimit = 1;
      this.#listener?.();
      return;
    }
    const keep = this.#sightlineToKeep(videoWidth, videoHeight);
    const density = window.devicePixelRatio;
    const fit = Math.min(bounds.width / videoWidth, bounds.height / videoHeight);
    this.#bounds = bounds;
    this.#density = density;
    this.#source = { width: videoWidth, height: videoHeight };
    this.#fitted = { width: videoWidth * fit, height: videoHeight * fit };
    this.#zoomLimit = Math.max(MIN_ZOOM_LIMIT, 2 / (fit * density));
    const { style } = this.#video;
    style.width = `${this.#fitted.width}px`;
    style.height = `${this.#fitted.height}px`;
    this.#endSlideAnimation();
    this.#show(keep.sharpness ? keep.sharpness / (fit * density) : 1, keep, midpoint(bounds));
  }

  #moveTo(left, top) {
    this.#show(this.#zoom, { u: 0, v: 0 }, { x: left, y: top });
  }

  // Applies a zoom level with the image point (u, v) under the client point `at`, as far as
  // the limits allow.
  #show(requested, { u, v }, at) {
    const bounds = this.#bounds;
    const zoom = Math.max(1, Math.min(this.#zoomLimit, requested));
    const width = this.#fitted.width * zoom;
    const height = this.#fitted.height * zoom;
    const x = settleOffset(at.x - bounds.left - u * width, bounds.width, width, 0);
    const y = settleOffset(at.y - bounds.top - v * height, bounds.height, height, this.#keyboardInset);
    this.#zoom = zoom;
    this.#frame = { left: bounds.left + x, top: bounds.top + y, width, height };
    this.#video.style.transform = `translate3d(${x}px,${y}px,0) scale(${zoom})`;
    this.#remembered = zoom > 1 ? this.#sightline() : null;
    this.#listener?.();
  }
}

export function createTouchViewport(stage, video) {
  return new TouchViewport(stage, video);
}
