// Refresh rates of the viewer and the host, and the frame rates offered from them.

const OFFERED_FRAME_RATES = [30, 60, 90, 120];
const DEFAULT_HZ = 60;
/** Animation frame intervals sampled to find the viewer's refresh rate. */
const SAMPLED_INTERVALS = 14;
/** Hidden tabs get no animation frames; stop waiting for them after this long. */
const SAMPLING_TIMEOUT_MS = 400;

/** Snaps a measured or reported refresh rate to 60, 90 or 120 Hz. */
export function snapRefreshRate(hz) {
  if (hz >= 110) return 120;
  if (hz >= 82) return 90;
  return DEFAULT_HZ;
}

function rateFromIntervals(intervals) {
  const ascending = intervals.sort((a, b) => a - b);
  const median = ascending[Math.floor(ascending.length / 2)];
  return snapRefreshRate(median > 0 ? 1000 / median : DEFAULT_HZ);
}

/**
 * Measures the viewer's refresh rate from the median of 14 animation frame intervals.
 * Resolves to 60 after 400 ms if frames do not arrive (hidden tab).
 */
export function measureViewerRefreshRate() {
  return new Promise((resolve) => {
    const intervals = [];
    let lastFrameAt = 0;
    let timedOut = false;
    const timeout = setTimeout(() => {
      timedOut = true;
      resolve(DEFAULT_HZ);
    }, SAMPLING_TIMEOUT_MS);

    const sample = (frameAt) => {
      if (timedOut) return;
      if (lastFrameAt) intervals.push(frameAt - lastFrameAt);
      lastFrameAt = frameAt;
      if (intervals.length === SAMPLED_INTERVALS) {
        clearTimeout(timeout);
        resolve(rateFromIntervals(intervals));
      } else {
        requestAnimationFrame(sample);
      }
    };
    requestAnimationFrame(sample);
  });
}

/** Frame rates (30, 60, 90, 120) not above the host display's and the viewer's refresh rates. */
export function frameRateChoices(hostRefreshRate, viewerHz) {
  const ceiling = Math.min(snapRefreshRate(Number(hostRefreshRate) || DEFAULT_HZ), viewerHz);
  return OFFERED_FRAME_RATES.filter((fps) => fps <= ceiling);
}

/**
 * Highest frame rate Best starts with on touch devices. Phones offer 90 and 120 Hz screens,
 * but their decoders, though they claim to keep up, drop frames on large pictures well
 * before that.
 */
export const TOUCH_BEST_FPS = 60;

/** Pixels per second a touch device is trusted to decode: a 1080p picture at TOUCH_BEST_FPS. */
const TOUCH_PIXEL_RATE = 1920 * 1080 * TOUCH_BEST_FPS;

/**
 * Highest frame rate Best starts with on a touch device showing one window of `windowPixels`
 * on a display of `displayPixels`: above TOUCH_BEST_FPS only while the window, at that rate,
 * is no more work than a 1080p picture or the whole display at TOUCH_BEST_FPS. A phone-sized
 * terminal window can then follow a 90 or 120 Hz screen.
 */
export function touchFrameRateLimit(windowPixels, displayPixels) {
  if (!(windowPixels > 0)) return TOUCH_BEST_FPS;
  const display = displayPixels > 0 ? displayPixels * TOUCH_BEST_FPS : Infinity;
  return Math.max(TOUCH_BEST_FPS, Math.floor(Math.min(TOUCH_PIXEL_RATE, display) / windowPixels));
}

/**
 * Stream settings for the preferences: 30 fps at 3 Mbit/s in Data Saver, else the highest
 * choice, at most `touchLimit` on touch devices and at most `ceiling` (a step down after
 * the decoder fell behind).
 */
export function streamProfile(prefs, choices, { touchUi = false, ceiling = Infinity, touchLimit = TOUCH_BEST_FPS } = {}) {
  if (prefs?.dataSaver) return { fps: 30, maxBitrateMbps: 3 };
  const limit = Math.min(touchUi ? touchLimit : Infinity, ceiling);
  const allowed = (choices.length ? choices : [DEFAULT_HZ]).filter((fps) => fps <= limit);
  return { fps: allowed.at(-1) ?? Math.min(DEFAULT_HZ, limit), maxBitrateMbps: null };
}

/** The next lower frame rate to try when the decoder falls behind at `fps`, or null. */
export const lowerFrameRate = (fps) => (fps > 60 ? 60 : fps > 30 ? 30 : null);
