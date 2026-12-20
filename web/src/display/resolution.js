// Size of the viewer's screen, used to give the host display the viewer's resolution.

const STAGE_ID = 'remote-stage';

const whole = ({ width, height }) => ({ width: Math.round(width), height: Math.round(height) });
const nonEmpty = (box) => (box?.width > 0 && box?.height > 0 ? box : null);

// An installed or OS-level full-screen window: the display mode says so and the window has
// no browser chrome left around the page.
function isChromelessFullscreen(win) {
  if (typeof win?.matchMedia !== 'function') return false;
  if (!win.matchMedia('(display-mode: fullscreen)').matches) return false;
  return win.outerHeight > 0 && Math.abs(win.outerHeight - win.innerHeight) <= 2;
}

/**
 * The viewer screen size in CSS pixels. In full screen (element or display-mode) the
 * remote stage, or the full-screen element, or the window is measured instead, so that
 * notches and menu bars are left out.
 */
export function measureViewerScreen() {
  const page = globalThis.document;
  const win = globalThis.window;
  const covering = page?.fullscreenElement;
  if (covering || isChromelessFullscreen(win)) {
    const area =
      nonEmpty(page?.getElementById(STAGE_ID)?.getBoundingClientRect?.()) ??
      nonEmpty(covering?.getBoundingClientRect?.()) ??
      nonEmpty(win && { width: win.innerWidth, height: win.innerHeight });
    if (area) return whole(area);
  }
  return whole(screen);
}

/** Hosts whose display modes are in device pixels, with no HiDPI scaling of their own. */
export const PIXEL_MODE_HOSTS = ['windows', 'linux'];

/**
 * Display mode that matches the viewer: device pixels with hiDPI off for Windows and Linux
 * hosts, points with hiDPI (default: devicePixelRatio >= 1.5) for macOS hosts.
 */
export function matchTargetFor(platform, { hiDPI } = {}) {
  const points = measureViewerScreen();
  const density = Math.max(1, globalThis.window?.devicePixelRatio || 1);
  if (!PIXEL_MODE_HOSTS.includes(platform)) return { ...points, hiDPI: hiDPI ?? density >= 1.5 };
  return { ...whole({ width: points.width * density, height: points.height * density }), hiDPI: false };
}

/** Smallest window fit worth asking for; anything less is a stage still being laid out. */
const SMALLEST_FIT = 120;

/**
 * Size, in CSS pixels, that a shared host window should take to fill this touch screen: the
 * stage without the safe areas (notch, home indicator), read from the --safe-* properties of
 * the root element. `room` ({ width, height }) stands for the stage's own size: the stage with
 * the on-screen keyboard closed, which the window keeps while the keyboard comes and goes.
 * With `edgeToEdge` the safe areas are filled too: the Android app hides the system bars, and
 * a picture that stops short of them leaves a band above and below.
 * Null while the stage has no usable size.
 */
export function measureWindowFit(stage, room = null, { edgeToEdge = false } = {}) {
  const box = nonEmpty(room) ?? nonEmpty(stage?.getBoundingClientRect?.());
  const root = globalThis.document?.documentElement;
  if (!box) return null;
  const style = root && globalThis.getComputedStyle ? globalThis.getComputedStyle(root) : null;
  const safe = (side) => (edgeToEdge ? 0 : Math.max(0, parseFloat(style?.getPropertyValue(`--safe-${side}`)) || 0));
  const fit = whole({
    width: box.width - safe('left') - safe('right'),
    height: box.height - safe('top') - safe('bottom'),
  });
  return fit.width >= SMALLEST_FIT && fit.height >= SMALLEST_FIT ? fit : null;
}
