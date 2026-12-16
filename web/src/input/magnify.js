// Relays magnify (pinch-zoom) gestures to the host as begin / change / end messages that
// carry incremental amounts. Sources are Safari's gesture events and Ctrl+wheel, which is how
// other browsers report a trackpad pinch.

/** A Ctrl+wheel pinch ends when no further wheel event arrives within this time. */
const WHEEL_PINCH_IDLE_MS = 120;
const MAX_WHEEL_EXPONENT = 4;

export class MagnifyRelay {
  #post;
  /** Where the running gesture last was; null between gestures. */
  #at = null;
  #scale = 1;
  #idleTimer = 0;

  constructor(post) {
    this.#post = post;
  }

  get active() {
    return this.#at !== null;
  }

  #say(phase, point, amount) {
    this.#post({ type: 'magnify', phase, x: point.x, y: point.y, amount });
  }

  // Begins the gesture if needed, then reports a non-zero amount.
  #step(point, amount) {
    if (!this.#at) this.#say('begin', point, 0);
    this.#at = point;
    if (amount && Number.isFinite(amount)) this.#say('change', point, amount);
  }

  end() {
    if (this.#at) this.#say('end', this.#at, 0);
    this.#at = null;
    clearTimeout(this.#idleTimer);
  }

  /** Safari gesturestart at `point`. */
  gestureBegan(point) {
    this.#scale = 1;
    this.#step(point, 0);
  }

  /** Safari gesturechange: `scale` is cumulative, so the amount is its relative change. */
  gestureScaled(point, scale) {
    this.#step(point || this.#at, scale / this.#scale - 1);
    this.#scale = scale;
  }

  /** One Ctrl+wheel step of `deltaPx` pixels at `point`. */
  wheelPinched(point, deltaPx) {
    const exponent = -deltaPx / 100;
    const bounded = Number.isFinite(exponent)
      ? Math.max(-MAX_WHEEL_EXPONENT, Math.min(MAX_WHEEL_EXPONENT, exponent))
      : 0;
    this.#step(point, Math.expm1(bounded));
    clearTimeout(this.#idleTimer);
    this.#idleTimer = setTimeout(() => this.end(), WHEEL_PINCH_IDLE_MS);
  }
}
