// What kind of device the viewer runs on; decided once when the page starts.

/**
 * `touchUi`: the primary pointer is coarse, or the device has a touch screen, a narrow
 * window and no fine pointer. `phoneUi`: a touch device whose shorter screen side is
 * under 600 CSS pixels.
 */
export function detectDevice() {
  const touchUi =
    matchMedia('(pointer: coarse)').matches ||
    (navigator.maxTouchPoints > 0 && matchMedia('(max-width: 1024px)').matches && !matchMedia('(pointer: fine)').matches);
  return { touchUi, phoneUi: touchUi && Math.min(screen.width, screen.height) < 600 };
}
