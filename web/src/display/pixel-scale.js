// How many device pixels one stream pixel covers, and the stops where that is a whole number:
// there the picture can be shown without resampling, so text stays crisp.

/** A scale this close to a whole number (relative) counts as that number. */
const EXACT_TOLERANCE = 0.002;
/** A pinch passing within this share of a whole-number scale stops on it. */
export const SNAP_BAND = 0.04;

/**
 * Device pixels per stream pixel for a stream of `streamWidth` × `streamHeight` shown in a
 * box of `cssWidth` × `cssHeight` CSS pixels at `density` (devicePixelRatio), scaled to fit
 * the box. Null when a size is unknown.
 */
export function deviceScale({ streamWidth, streamHeight, cssWidth, cssHeight, density }) {
  const sizes = [streamWidth, streamHeight, cssWidth, cssHeight, density];
  if (!sizes.every((value) => Number.isFinite(value) && value > 0)) return null;
  return Math.min(cssWidth / streamWidth, cssHeight / streamHeight) * density;
}

/** The whole number a scale is (1 for pixel-exact, 2 for each stream pixel as 2 × 2), or 0. */
export function wholeScale(scale) {
  if (!(scale > 0)) return 0;
  const whole = Math.round(scale);
  return whole >= 1 && Math.abs(scale - whole) <= whole * EXACT_TOLERANCE ? whole : 0;
}

/** A scale for people: '1:1' when pixel-exact, else '0.75×' (two decimals at most). */
export function scaleLabel(scale) {
  if (!(scale > 0)) return '';
  if (wholeScale(scale) === 1) return '1:1';
  const shown = wholeScale(scale) || Number(scale.toFixed(2));
  return `${shown}×`;
}

/**
 * The zoom to show for a wanted `zoom` of a picture fitted at `fitScale` device pixels per
 * stream pixel: where the resulting scale passes within SNAP_BAND of a whole number, the zoom
 * that makes it exactly that number (1:1 first of all); else `zoom`. Stops outside
 * `low`..`high` are not taken.
 */
export function snapZoom(zoom, fitScale, low = 1, high = Infinity) {
  if (!(fitScale > 0) || !(zoom > 0)) return zoom;
  const scale = fitScale * zoom;
  const whole = Math.max(1, Math.round(scale));
  if (Math.abs(scale - whole) > whole * SNAP_BAND) return zoom;
  const stop = whole / fitScale;
  return stop >= low - 1e-9 && stop <= high + 1e-9 ? Math.min(high, Math.max(low, stop)) : zoom;
}

/**
 * The offset (CSS pixels from `origin`, a client coordinate) nearest to `offset` that puts the
 * picture's edge on a whole device pixel at `density`.
 */
export function onDevicePixel(offset, origin, density) {
  if (!(density > 0) || !Number.isFinite(offset) || !Number.isFinite(origin)) return offset;
  return Math.round((origin + offset) * density) / density - origin;
}

/** Class of the video while it is shown at a whole-number scale. */
const EXACT_CLASS = 'pixel-exact';

/**
 * Marks `video` as shown at a whole-number `scale`: there each stream pixel covers whole
 * device pixels, so the stylesheet turns smoothing off (smoothing would only blur it, most
 * of all at 1:1 with a rounding error). Any other scale keeps the browser's smooth scaling.
 */
export function markPixelExact(video, scale) {
  const classes = video?.classList;
  if (!classes) return;
  if (wholeScale(scale) > 0) classes.add(EXACT_CLASS);
  else classes.remove(EXACT_CLASS);
}
