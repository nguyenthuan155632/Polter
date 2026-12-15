// Size of the viewer's screen, used to give the host display the viewer's resolution.

/**
 * The viewer screen size in CSS pixels. In full screen (element or display-mode) the
 * remote stage, or the full-screen element, or the window is measured instead, so that
 * notches and menu bars are left out.
 */
export function measureViewerScreen() {
  const doc = typeof document !== 'undefined' ? document : null;
  const fullscreenElement = doc?.fullscreenElement || null;
  const win = typeof window !== 'undefined' ? window : null;
  const isFullscreen =
    Boolean(fullscreenElement) ||
    (typeof win?.matchMedia === 'function' &&
      win.matchMedia('(display-mode: fullscreen)').matches &&
      win.outerHeight > 0 &&
      Math.abs(win.outerHeight - win.innerHeight) <= 2);
  if (isFullscreen) {
    const stageRect = doc?.getElementById('remote-stage')?.getBoundingClientRect?.();
    const rect = stageRect?.width > 0 && stageRect?.height > 0
      ? stageRect
      : fullscreenElement?.getBoundingClientRect?.();
    if (rect?.width > 0 && rect?.height > 0) {
      return { width: Math.round(rect.width), height: Math.round(rect.height) };
    }
    if (win?.innerWidth > 0 && win?.innerHeight > 0) {
      return { width: Math.round(win.innerWidth), height: Math.round(win.innerHeight) };
    }
  }
  return { width: Math.round(screen.width), height: Math.round(screen.height) };
}

/**
 * Display mode that matches the viewer: device pixels with hiDPI off for Windows hosts,
 * points with hiDPI (default: devicePixelRatio >= 1.5) for macOS hosts.
 */
export function matchTargetFor(platform, { hiDPI } = {}) {
  const { width, height } = measureViewerScreen();
  const dpr = Math.max(1, (typeof window !== 'undefined' ? window.devicePixelRatio : 1) || 1);
  if (platform === 'windows') {
    return { width: Math.round(width * dpr), height: Math.round(height * dpr), hiDPI: false };
  }
  return { width, height, hiDPI: hiDPI ?? dpr >= 1.5 };
}
