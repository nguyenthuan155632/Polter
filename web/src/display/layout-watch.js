// Tells a viewport when the picture may need laying out again.

/**
 * Runs `relayout` whenever the stage is resized, the video changes size or is emptied, the
 * window is resized, or the screen's pixel density changes (window moved to another monitor,
 * browser zoom).
 */
export function watchLayout(stage, video, relayout) {
  new ResizeObserver(relayout).observe(stage);
  for (const type of ['resize', 'emptied']) video.addEventListener(type, relayout);
  window.addEventListener('resize', relayout);

  // A resolution media query only fires once it stops matching, so each density gets its own.
  const awaitDensityChange = () => {
    const density = matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
    const densityChanged = () => {
      relayout();
      awaitDensityChange();
    };
    density.addEventListener('change', densityChanged, { once: true });
  };
  awaitDensityChange();
}
