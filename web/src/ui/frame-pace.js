// How evenly the picture reaches the screen: frames shown per second, the gap between them
// and the time from a frame's arrival to its display. Counted from the video element's frame
// callbacks, which report what the browser really presented, not what the decoder produced.

const rounded = (value) => (Number.isFinite(value) ? Math.round(value) : null);

/**
 * Collects presented frames between two readings. note(metadata) takes the metadata of a
 * video frame callback; read() answers { shown, gapMs, worstGapMs, toScreenMs } for the frames
 * noted since the last read() and starts over. `gapMs` is the mean time between two frames,
 * `worstGapMs` the longest one, `toScreenMs` the mean time from the arrival of a frame's last
 * packet to its display; each is null when it could not be measured.
 */
export function createPaceTally() {
  let lastShownAt = null;
  let shown = 0;
  let gaps = 0;
  let gapSum = 0;
  let worstGap = 0;
  let waits = 0;
  let waitSum = 0;

  return {
    note({ expectedDisplayTime, presentationTime, receiveTime } = {}) {
      const shownAt = Number.isFinite(expectedDisplayTime) ? expectedDisplayTime : presentationTime;
      if (!Number.isFinite(shownAt)) return;
      shown += 1;
      if (lastShownAt !== null && shownAt > lastShownAt) {
        const gap = shownAt - lastShownAt;
        gaps += 1;
        gapSum += gap;
        worstGap = Math.max(worstGap, gap);
      }
      lastShownAt = shownAt;
      if (Number.isFinite(receiveTime) && shownAt >= receiveTime) {
        waits += 1;
        waitSum += shownAt - receiveTime;
      }
    },

    read() {
      const reading = {
        shown,
        gapMs: gaps ? rounded(gapSum / gaps) : null,
        worstGapMs: gaps ? rounded(worstGap) : null,
        toScreenMs: waits ? rounded(waitSum / waits) : null,
      };
      shown = gaps = gapSum = worstGap = waits = waitSum = 0;
      return reading;
    },

    /** Forgets the last frame, so a pause is not counted as one long gap. */
    forget() {
      lastShownAt = null;
      shown = gaps = gapSum = worstGap = waits = waitSum = 0;
    },
  };
}

/**
 * One reading as badge text: '58 shown · gap 17/42 ms · 23 ms to screen (buffer 4, decode 9)'.
 * `parts` names where that time went: { bufferMs, decodeMs } from the stream meter.
 */
export function paceLine({ shown, gapMs, worstGapMs, toScreenMs }, { bufferMs = null, decodeMs = null } = {}) {
  const split = [bufferMs !== null && `buffer ${bufferMs}`, decodeMs !== null && `decode ${decodeMs}`].filter(Boolean).join(', ');
  return [
    `${shown} shown`,
    gapMs !== null && `gap ${gapMs}/${worstGapMs} ms`,
    toScreenMs !== null && `${toScreenMs} ms to screen${split ? ` (${split})` : ''}`,
  ].filter(Boolean).join(' · ');
}

/**
 * Watches a video element's presented frames while started. read() answers the tally's
 * reading, or null where the browser has no frame callbacks.
 */
export function watchFramePace(video) {
  const supported = typeof video?.requestVideoFrameCallback === 'function';
  const tally = createPaceTally();
  let handle = null;

  const onFrame = (_now, metadata) => {
    tally.note(metadata);
    handle = video.requestVideoFrameCallback(onFrame);
  };

  return {
    start() {
      if (!supported || handle !== null) return;
      tally.forget();
      handle = video.requestVideoFrameCallback(onFrame);
    },
    stop() {
      if (handle === null) return;
      video.cancelVideoFrameCallback?.(handle);
      handle = null;
    },
    read: () => (supported && handle !== null ? tally.read() : null),
  };
}
