// Refresh rates of the viewer and the host, and the frame rates offered from them.

/** Snaps a measured or reported refresh rate to 60, 90 or 120 Hz. */
export function snapRefreshRate(hz) {
  return hz >= 110 ? 120 : hz >= 82 ? 90 : 60;
}

/**
 * Measures the viewer's refresh rate from the median of 14 animation frame intervals.
 * Resolves to 60 after 400 ms if frames do not arrive (hidden tab).
 */
export function measureViewerRefreshRate() {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (hz) => {
      if (settled) return;
      settled = true;
      resolve(hz);
    };
    const fallback = setTimeout(() => finish(60), 400);
    const intervals = [];
    let previous = 0;
    const step = (now) => {
      if (settled) return;
      if (previous) intervals.push(now - previous);
      previous = now;
      if (intervals.length < 14) {
        requestAnimationFrame(step);
        return;
      }
      clearTimeout(fallback);
      intervals.sort((a, b) => a - b);
      const median = intervals[Math.floor(intervals.length / 2)];
      const hz = median > 0 ? 1000 / median : 60;
      finish(snapRefreshRate(hz));
    };
    requestAnimationFrame(step);
  });
}

/** Frame rates (30, 60, 90, 120) not above the host display's and the viewer's refresh rates. */
export function frameRateChoices(hostRefreshRate, viewerHz) {
  const hostHz = snapRefreshRate(Number(hostRefreshRate) || 60);
  const cap = Math.min(hostHz, viewerHz);
  return [30, 60, 90, 120].filter((fps) => fps <= cap);
}

/** Stream settings for the preferences: 30 fps at 3 Mbit/s in Data Saver, else the highest choice. */
export function streamProfile(prefs, choices) {
  const dataSaver = Boolean(prefs?.dataSaver);
  return {
    fps: dataSaver ? 30 : choices[choices.length - 1] || 60,
    maxBitrateMbps: dataSaver ? 3 : null,
  };
}
