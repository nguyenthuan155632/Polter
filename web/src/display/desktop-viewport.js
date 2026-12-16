// View of the remote video for mouse-driven viewers: fitted to the window, or at 1:1 scale
// ('actual') inside a scrollable stage whose scroll size comes from the `extent` element.
import { watchLayout } from './layout-watch.js';

/** Margin that centres `size` inside `room`; none when the content overflows. */
const centringMargin = (room, size) => Math.max(0, (room - size) / 2);

/** getHostScale() returns the host's backing scale (pixels per point), or 0 when unknown. */
export function createDesktopViewport(stage, video, extent, getHostScale) {
  const picture = { width: 0, height: 0 };
  let mode = 'fit';
  let stageBox;

  // CSS pixels per video pixel in 'actual' mode: one host point per CSS pixel when the host
  // scale is known, otherwise one video pixel per device pixel.
  function actualSizeRatio() {
    const pixelsPerPoint = typeof getHostScale === 'function' ? Number(getHostScale()) : 0;
    return 1 / (pixelsPerPoint > 0 ? pixelsPerPoint : devicePixelRatio);
  }

  function layout() {
    const { left, top } = stage.getBoundingClientRect();
    stageBox = { left, top, width: stage.clientWidth, height: stage.clientHeight };
    const ratio = mode === 'actual'
      ? actualSizeRatio()
      : Math.min(stageBox.width / video.videoWidth, stageBox.height / video.videoHeight);
    picture.width = video.videoWidth * ratio || 0;
    picture.height = video.videoHeight * ratio || 0;
    for (const { style } of [extent, video]) {
      style.width = `${picture.width}px`;
      style.height = `${picture.height}px`;
    }
    const marginX = centringMargin(stageBox.width, picture.width);
    const marginY = centringMargin(stageBox.height, picture.height);
    video.style.transform = `translate(${marginX}px,${marginY}px)`;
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
      const left = stageBox.left + centringMargin(stageBox.width, width) - stage.scrollLeft;
      const top = stageBox.top + centringMargin(stageBox.height, height) - stage.scrollTop;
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
