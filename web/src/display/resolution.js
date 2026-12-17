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

/**
 * Display mode that matches the viewer: device pixels with hiDPI off for Windows hosts,
 * points with hiDPI (default: devicePixelRatio >= 1.5) for macOS hosts.
 */
export function matchTargetFor(platform, { hiDPI } = {}) {
  const points = measureViewerScreen();
  const density = Math.max(1, globalThis.window?.devicePixelRatio || 1);
  if (platform !== 'windows') return { ...points, hiDPI: hiDPI ?? density >= 1.5 };
  return { ...whole({ width: points.width * density, height: points.height * density }), hiDPI: false };
}

/** Smallest window fit worth asking for; anything less is a stage still being laid out. */
const SMALLEST_FIT = 120;

/**
 * Lowest window height asked for while the keyboard is up. A terminal window needs its title
 * bar (about 28 points) plus some ten lines of text to stay useful; less is a sliver, and
 * many apps refuse it anyway. Where the room above the keyboard is lower (a phone in
 * landscape), the window keeps this height and the viewer lets it reach behind the top of
 * the screen, with its bottom line still just above the key strip.
 */
export const KEYBOARD_ROOM_MIN_HEIGHT = 200;

/**
 * Size, in CSS pixels, that a shared host window should take to fill this touch screen: the
 * stage without the safe areas (notch, home indicator), read from the --safe-* properties of
 * the root element, and without `inset`, the bottom strip the on-screen keyboard and the key
 * strip cover (which also hides the bottom safe area). With a keyboard up the height does
 * not go below KEYBOARD_ROOM_MIN_HEIGHT. Null while the stage has no usable size.
 */
export function measureWindowFit(stage, inset = 0) {
  const box = nonEmpty(stage?.getBoundingClientRect?.());
  const root = globalThis.document?.documentElement;
  if (!box) return null;
  const style = root && globalThis.getComputedStyle ? globalThis.getComputedStyle(root) : null;
  const safe = (side) => Math.max(0, parseFloat(style?.getPropertyValue(`--safe-${side}`)) || 0);
  const covered = Math.max(0, Number(inset) || 0);
  const open = box.height - safe('top');
  let height = open - Math.max(safe('bottom'), covered);
  if (covered > 0) height = Math.min(open - safe('bottom'), Math.max(height, KEYBOARD_ROOM_MIN_HEIGHT));
  const fit = whole({ width: box.width - safe('left') - safe('right'), height });
  return fit.width >= SMALLEST_FIT && fit.height >= SMALLEST_FIT ? fit : null;
}
