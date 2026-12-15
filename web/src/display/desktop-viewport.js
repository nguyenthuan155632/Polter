// View of the remote video for mouse-driven viewers: fitted to the window, or at 1:1 scale
// ('actual') inside a scrollable stage whose scroll size comes from the `extent` element.

/** getHostScale() returns the host's backing scale (pixels per point), or 0 when unknown. */
export function createDesktopViewport(stage, video, extent, getHostScale) {
  let viewMode = 'fit';
  let viewport;
  let imageWidth = 0;
  let imageHeight = 0;
  stage.classList.add('desktop-view');
  extent.hidden = false;

  function measure() {
    const bounds = stage.getBoundingClientRect();
    const width = stage.clientWidth;
    const height = stage.clientHeight;
    viewport = { left: bounds.left, top: bounds.top, width, height };
    const hostScale = typeof getHostScale === 'function' ? Number(getHostScale()) : 0;
    const actualScale = hostScale > 0 ? 1 / hostScale : 1 / devicePixelRatio;
    const scale = viewMode === 'actual'
      ? actualScale
      : Math.min(width / video.videoWidth, height / video.videoHeight);
    imageWidth = video.videoWidth * scale || 0;
    imageHeight = video.videoHeight * scale || 0;
    extent.style.width = imageWidth + 'px';
    extent.style.height = imageHeight + 'px';
    const left = Math.max(0, (width - imageWidth) / 2);
    const top = Math.max(0, (height - imageHeight) / 2);
    video.style.width = imageWidth + 'px';
    video.style.height = imageHeight + 'px';
    video.style.transform = 'translate(' + left + 'px,' + top + 'px)';
  }

  new ResizeObserver(measure).observe(stage);
  video.addEventListener('resize', measure);
  video.addEventListener('emptied', measure);
  window.addEventListener('resize', measure);
  function watchDensity() {
    matchMedia('(resolution: ' + devicePixelRatio + 'dppx)').addEventListener('change', () => {
      measure();
      watchDensity();
    }, { once: true });
  }
  watchDensity();
  measure();
  return {
    get viewport() {
      return viewport;
    },
    get frame() {
      if (!imageWidth || !imageHeight) return null;
      return {
        left: viewport.left + Math.max(0, (viewport.width - imageWidth) / 2) - stage.scrollLeft,
        top: viewport.top + Math.max(0, (viewport.height - imageHeight) / 2) - stage.scrollTop,
        width: imageWidth,
        height: imageHeight,
      };
    },
    get viewMode() {
      return viewMode;
    },
    setViewMode(next) {
      viewMode = next;
      stage.classList.toggle('actual-size', next === 'actual');
      stage.scrollTo(0, 0);
      measure();
    },
  };
}
