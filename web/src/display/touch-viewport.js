// Pinch-zoomable view of the remote video for touch screens. Only the video element moves
// (by CSS transform); `frame` is its on-screen rectangle, which input code uses to map touches
// to remote coordinates. The view also leaves room for the on-screen keyboard.

/** How long the keyboard-driven pan animation class stays on the video. */
const KEYBOARD_PAN_MS = 240;
/** Gap kept between the pointer and the top of the keyboard. */
const KEYBOARD_ANCHOR_GAP = 36;

export function createTouchViewport(stage, video) {
  let viewport;
  let frame;
  let baseWidth;
  let baseHeight;
  let savedZoom = null;
  let scale = 1;
  let maxScale = 1;
  let dpr = 1;
  let sourceWidth = 0;
  let sourceHeight = 0;
  let keyboardInset = 0;
  let keyboardShiftY = 0;
  let pannedWithKeyboard = false;
  let keyboardPanTimer = null;
  let onChange = null;

  function stopKeyboardPan() {
    if (keyboardPanTimer) {
      clearTimeout(keyboardPanTimer);
      keyboardPanTimer = null;
    }
    video.classList?.remove('keyboard-pan');
  }

  function startKeyboardPan() {
    stopKeyboardPan();
    video.classList?.add('keyboard-pan');
    keyboardPanTimer = setTimeout(() => {
      keyboardPanTimer = null;
      video.classList?.remove('keyboard-pan');
    }, KEYBOARD_PAN_MS);
    keyboardPanTimer?.unref?.();
  }

  // Offset along one axis: centred when the image is smaller than the view, else clamped.
  function clampOffset(start, viewLength, imageLength) {
    return imageLength <= viewLength
      ? (viewLength - imageLength) / 2
      : Math.max(viewLength - imageLength, Math.min(0, start));
  }

  // Vertical offset, which may also slide up by the keyboard inset.
  function clampOffsetY(start, viewLength, imageLength) {
    if (imageLength <= viewLength) {
      const centered = (viewLength - imageLength) / 2;
      return keyboardInset > 0
        ? Math.max(centered - keyboardInset, Math.min(centered, start))
        : centered;
    }
    return Math.max(viewLength - imageLength - keyboardInset, Math.min(0, start));
  }

  const centerOf = (rect) => ({ x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 });

  // Applies a zoom level with the image point (u, v) under the client point `point`.
  function place(requested, u, v, point) {
    scale = Math.max(1, Math.min(maxScale, requested));
    const width = baseWidth * scale;
    const height = baseHeight * scale;
    const x = clampOffset(point.x - viewport.left - u * width, viewport.width, width);
    const y = clampOffsetY(point.y - viewport.top - v * height, viewport.height, height);
    frame = { left: viewport.left + x, top: viewport.top + y, width, height };
    video.style.transform = 'translate3d(' + x + 'px,' + y + 'px,0) scale(' + scale + ')';
    if (scale > 1) {
      const middle = centerOf(viewport);
      savedZoom = {
        pixelRatio: (frame.width / sourceWidth) * dpr,
        u: (middle.x - frame.left) / frame.width,
        v: (middle.y - frame.top) / frame.height,
        sourceWidth,
        sourceHeight,
      };
    } else {
      savedZoom = null;
    }
    onChange?.();
  }

  // Re-fits after stage, video or density changes, keeping the zoomed spot when possible.
  function measure() {
    const next = stage.getBoundingClientRect();
    if (!next.width || !next.height || !video.videoWidth || !video.videoHeight) {
      frame = null;
      scale = maxScale = 1;
      onChange?.();
      return;
    }
    let u = 0.5;
    let v = 0.5;
    let pixelRatio = 0;
    if (frame) {
      const oldCenter = centerOf(viewport);
      u = (oldCenter.x - frame.left) / frame.width;
      v = (oldCenter.y - frame.top) / frame.height;
      pixelRatio = scale > 1 ? (frame.width / sourceWidth) * dpr : 0;
    } else if (
      savedZoom &&
      savedZoom.sourceWidth === video.videoWidth &&
      savedZoom.sourceHeight === video.videoHeight
    ) {
      ({ u, v, pixelRatio } = savedZoom);
    } else {
      savedZoom = null;
    }
    viewport = next;
    dpr = window.devicePixelRatio;
    sourceWidth = video.videoWidth;
    sourceHeight = video.videoHeight;
    const fit = Math.min(next.width / sourceWidth, next.height / sourceHeight);
    // Generous pinch range, also on landscape phones and 1x streams.
    maxScale = Math.max(5, 2 / (fit * dpr));
    baseWidth = sourceWidth * fit;
    baseHeight = sourceHeight * fit;
    video.style.width = baseWidth + 'px';
    video.style.height = baseHeight + 'px';
    stopKeyboardPan();
    place(pixelRatio ? pixelRatio / (fit * dpr) : 1, u, v, centerOf(next));
  }

  function zoomAt(requested, anchor, target = anchor) {
    if (!frame) return;
    stopKeyboardPan();
    keyboardShiftY = 0;
    pannedWithKeyboard = keyboardInset > 0;
    place(
      requested,
      (anchor.x - frame.left) / frame.width,
      (anchor.y - frame.top) / frame.height,
      target,
    );
  }

  // Reserves `px` at the bottom for the keyboard. When it opens, the image slides up so the
  // point at anchorClientY stays visible; when it closes, that automatic slide is undone unless
  // the user panned meanwhile.
  function setKeyboardInset(px, anchorClientY) {
    const next = Math.max(0, Number(px) || 0);
    const previous = keyboardInset;
    if (next === previous && anchorClientY == null) return;
    keyboardInset = next;
    if (!frame || !viewport) return;

    const currentY = frame.top - viewport.top;
    let targetTop = frame.top;
    if (next === 0) {
      if (previous > 0 && keyboardShiftY !== 0 && !pannedWithKeyboard) {
        targetTop = frame.top - keyboardShiftY;
      }
      keyboardShiftY = 0;
      pannedWithKeyboard = false;
    } else {
      if (previous === 0) {
        keyboardShiftY = 0;
        pannedWithKeyboard = false;
      }
      if (!pannedWithKeyboard && Number.isFinite(anchorClientY)) {
        const safeBottom = viewport.top + viewport.height - next - KEYBOARD_ANCHOR_GAP;
        if (anchorClientY > safeBottom) {
          targetTop -= anchorClientY - safeBottom;
        }
      }
    }
    const nextY = clampOffsetY(targetTop - viewport.top, viewport.height, frame.height);
    if (Math.abs(nextY - currentY) > 0.5) {
      if (next > 0 && !pannedWithKeyboard) {
        keyboardShiftY += nextY - currentY;
      }
      startKeyboardPan();
      place(scale, 0, 0, { x: frame.left, y: viewport.top + nextY });
    }
  }

  const view = {
    get viewport() {
      return viewport;
    },
    get frame() {
      return frame;
    },
    get scale() {
      return scale;
    },
    get isZoomed() {
      return scale > 1;
    },
    get keyboardInset() {
      return keyboardInset;
    },
    zoomAt,
    setKeyboardInset,
    panBy(dx, dy) {
      if (frame && (scale > 1 || keyboardInset > 0)) {
        stopKeyboardPan();
        keyboardShiftY = 0;
        pannedWithKeyboard = keyboardInset > 0;
        place(scale, 0, 0, { x: frame.left + dx, y: frame.top + dy });
      }
    },
    set onChange(listener) {
      onChange = listener;
    },
  };
  new ResizeObserver(measure).observe(stage);
  video.addEventListener('resize', measure);
  video.addEventListener('emptied', measure);
  window.addEventListener('resize', measure);
  function watchDensity() {
    const query = matchMedia('(resolution: ' + window.devicePixelRatio + 'dppx)');
    query.addEventListener(
      'change',
      () => {
        measure();
        watchDensity();
      },
      { once: true },
    );
  }
  watchDensity();
  measure();
  return view;
}
