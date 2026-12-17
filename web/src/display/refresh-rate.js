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

/** Stream settings for the preferences: 30 fps at 3 Mbit/s in Data Saver, else the highest choice. */
export function streamProfile(prefs, choices) {
  if (prefs?.dataSaver) return { fps: 30, maxBitrateMbps: 3 };
  return { fps: choices.at(-1) || DEFAULT_HZ, maxBitrateMbps: null };
}
