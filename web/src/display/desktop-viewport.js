// View of the remote video for mouse-driven viewers: fitted to the window, or at 1:1 scale
// ('actual') inside a scrollable stage whose scroll size comes from the `extent` element.
import { watchLayout } from './layout-watch.js';
import { markPixelExact, onDevicePixel, wholeScale } from './pixel-scale.js';

/** Margin that centres `size` inside `room`; none when the content overflows. */
const centringMargin = (room, size) => Math.max(0, (room - size) / 2);

/**
 * CSS pixels per video pixel at actual size, where one host point takes one CSS pixel.
 * `shown` is the size in points of what the video shows (the display, or the shared window)
 * and `pixelsPerPoint` the host's backing scale. Taken from the points over the video's size,
 * so a stream the host sends smaller than its native pixels (a lowered capture size) keeps
 * the picture's size on screen; at the native size it is exactly 1 / pixelsPerPoint. Points
 * of another shape than the video (a window record not yet updated) fall back to
 * 1 / pixelsPerPoint. 0 when nothing is known.
 */
export function actualSizeRatio({ shown, pixelsPerPoint, videoWidth, videoHeight }) {
  const native = pixelsPerPoint > 0 ? 1 / pixelsPerPoint : 0;
  if (!(videoWidth > 0 && videoHeight > 0 && shown?.width > 0 && shown?.height > 0)) return native;
  const shape = shown.width / shown.height;
  if (Math.abs(videoWidth / videoHeight - shape) > shape * 0.02) return native;
  const byPoints = shown.width / videoWidth;
  return native && Math.abs(byPoints / native - 1) < 0.01 ? native : byPoints;
}

/**
 * getActualRatio(videoWidth, videoHeight) returns the CSS pixels per video pixel at actual
 * size (see actualSizeRatio), or 0 when unknown: then one video pixel takes one device pixel.
 * onLayout() runs after each layout: the stage, the video, the density or the mode changed.
 */
export function createDesktopViewport(stage, video, extent, getActualRatio, onLayout) {
  const picture = { width: 0, height: 0, marginX: 0, marginY: 0 };
  let mode = 'fit';
  let stageBox;

  function actualRatio() {
    const ratio = typeof getActualRatio === 'function' ? Number(getActualRatio(video.videoWidth, video.videoHeight)) : 0;
    return ratio > 0 ? ratio : 1 / devicePixelRatio;
  }

  function layout() {
    const { left, top } = stage.getBoundingClientRect();
    stageBox = { left, top, width: stage.clientWidth, height: stage.clientHeight };
    const ratio = mode === 'actual'
      ? actualRatio()
      : Math.min(stageBox.width / video.videoWidth, stageBox.height / video.videoHeight);
    picture.width = video.videoWidth * ratio || 0;
    picture.height = video.videoHeight * ratio || 0;
    for (const { style } of [extent, video]) {
      style.width = `${picture.width}px`;
      style.height = `${picture.height}px`;
    }
    // At a whole-number scale (1:1 in 'actual' mode when host and screen share a density) the
    // picture's edges go on whole device pixels, so it is not resampled.
    const density = globalThis.window?.devicePixelRatio || 1;
    const scale = ratio * density;
    const exact = wholeScale(scale) > 0;
    const margin = (room, size, origin) => {
      const centred = centringMargin(room, size);
      return exact ? onDevicePixel(centred, origin, density) : centred;
    };
    picture.marginX = margin(stageBox.width, picture.width, stageBox.left);
    picture.marginY = margin(stageBox.height, picture.height, stageBox.top);
    video.style.transform = `translate(${picture.marginX}px,${picture.marginY}px)`;
    markPixelExact(video, scale);
    onLayout?.();
  }

  stage.classList.add('desk-mode');
  extent.hidden = false;
  watchLayout(stage, video, layout);
  layout();

  return {
    get viewport() {
      return stageBox;
    },
    /** On-screen rectangle of the picture, or null while the video has no size. */
    get frame() {
      const { width, height } = picture;
      if (!(width && height)) return null;
      const left = stageBox.left + picture.marginX - stage.scrollLeft;
      const top = stageBox.top + picture.marginY - stage.scrollTop;
      return { left, top, width, height };
    },
    get viewMode() {
      return mode;
    },
    setViewMode(next) {
      mode = next;
      stage.classList.toggle('native-scale', mode === 'actual');
      stage.scrollTo(0, 0);
      layout();
    },
  };
}
