// The capture size a desktop viewer asks for while a session runs. A whole display shown fitted
// to the stage needs no more pixels than the stage has, so a browser window smaller than the
// screen asks for a smaller picture: sharper text at the same bitrate. Each change costs the
// host a key frame, so small changes are left alone and requests are spaced out.

/** No side of a limit is below this many pixels (the host clamps to the same). */
const MIN_SIDE = 320;
/** A change of the fitted picture under this share in both dimensions is not asked for. */
export const LIMIT_SLACK = 0.08;
/** Wait after the last change before asking (a window edge being dragged). */
export const LIMIT_DELAY_MS = 400;
/** Least time between two requests. */
export const LIMIT_GAP_MS = 1000;

const evenDown = (pixels) => Math.floor(pixels / 2) * 2;

/**
 * The limit for a stage of `width` × `height` CSS pixels at `density` (devicePixelRatio): its
 * device pixels in even numbers, each side within 320 and the `full` limit (the one the offer
 * sent). Null when a size is unknown.
 */
export function stageLimit({ width, height, density, full }) {
  if (!full || ![width, height, density].every((value) => Number.isFinite(value) && value > 0)) return null;
  const side = (css, most) => Math.min(most, Math.max(MIN_SIDE, evenDown(Math.round(css * density))));
  return { maxWidth: side(width, full.maxWidth), maxHeight: side(height, full.maxHeight) };
}

/**
 * The limit a desktop viewer wants now: the stage's for a whole display shown fitted ('fit'),
 * the full one in any other mode (actual size, scrolled: the picture is not shrunk) and for a
 * shared window, which is sized by its own fit. Null on touch screens, whose offer limit
 * stays (it leaves room for a pinch), and while nothing is known.
 */
export function wantedLimit({ touchUi, windowShared, mode, stage, density, full }) {
  if (touchUi || !full) return null;
  if (windowShared || mode !== 'fit') return full;
  return stageLimit({ width: stage?.width, height: stage?.height, density, full });
}

/**
 * The size the host fits a source of `source` ({ pixelWidth, pixelHeight }) to under `limit`,
 * scaled down only; the limit's own size when the source is unknown.
 */
export function fittedSize(limit, source) {
  const { pixelWidth: width, pixelHeight: height } = source ?? {};
  if (!(width > 0 && height > 0)) return { width: limit.maxWidth, height: limit.maxHeight };
  const scale = Math.min(1, limit.maxWidth / width, limit.maxHeight / height);
  return { width: width * scale, height: height * scale };
}

const sameLimit = (a, b) => a.maxWidth === b.maxWidth && a.maxHeight === b.maxHeight;

/**
 * Whether to ask for `next` when `sent` is in force, for a source of `source`: not when the
 * fitted picture stays the same or changes by less than LIMIT_SLACK in both dimensions, except
 * that a return to the `full` limit is always asked for.
 */
export function worthSending(sent, next, source, full) {
  if (!next) return false;
  if (!sent) return true;
  if (sameLimit(sent, next)) return false;
  const before = fittedSize(sent, source);
  const after = fittedSize(next, source);
  if (Math.abs(before.width - after.width) < 0.5 && Math.abs(before.height - after.height) < 0.5) return false;
  if (full && sameLimit(next, full)) return true;
  const changed = (was, now) => Math.abs(now - was) >= was * LIMIT_SLACK;
  return changed(before.width, after.width) || changed(before.height, after.height);
}

/**
 * Keeps the host's limit in step with what `read()` ({ limit, source, full } or null) wants,
 * through `send(limit)` (a promise). poke() after anything that may change it: the request
 * goes LIMIT_DELAY_MS after the last poke and at least LIMIT_GAP_MS after the one before.
 * start(sent) begins a session whose offer asked for `sent`.
 */
export function createLimitKeeper({ read, send, now = () => Date.now(), timers = globalThis }) {
  let sent = null;
  let sentAt = -Infinity;
  let timer = null;
  let session = 0;

  function flush() {
    timer = null;
    const wanted = read();
    if (!wanted || !worthSending(sent, wanted.limit, wanted.source, wanted.full)) return;
    const before = sent;
    const asked = session;
    sent = wanted.limit;
    sentAt = now();
    Promise.resolve()
      .then(() => send(wanted.limit))
      .catch(() => {
        // Not taken: the next change asks again.
        if (asked === session && sent === wanted.limit) sent = before;
      });
  }

  function poke() {
    if (!sent) return;
    timers.clearTimeout(timer);
    const wait = Math.max(LIMIT_DELAY_MS, LIMIT_GAP_MS - (now() - sentAt));
    timer = timers.setTimeout(flush, wait);
    timer?.unref?.();
  }

  return {
    poke,
    start(offered) {
      session += 1;
      timers.clearTimeout(timer);
      timer = null;
      sent = offered ?? null;
      sentAt = -Infinity;
      poke();
    },
    stop() {
      session += 1;
      timers.clearTimeout(timer);
      timer = null;
      sent = null;
    },
  };
}
