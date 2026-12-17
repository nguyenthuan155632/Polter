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
