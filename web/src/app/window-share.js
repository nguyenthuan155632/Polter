// Sharing one host window instead of a whole display: its address, the fields that ask the
// host for it, the host's description of it, and when a touch screen should ask the host to
// fit it again.

/** A rotation or other change of width is acted on once it has been quiet this long. */
export const REFIT_DELAY_MS = 400;
/**
 * The keyboard opening or closing is acted on sooner, as the user waits for it: once its
 * animation, the prediction bar and the key strip have settled.
 */
export const KEYBOARD_REFIT_DELAY_MS = 250;
/** Width changes smaller than this are not worth a request. */
const WIDTH_SLACK_PX = 8;
/** Height changes smaller than this (a keyboard bar showing or hiding, rounding) neither. */
const HEIGHT_SLACK_PX = 24;
/** Longest app name or title kept from the host. */
const LABEL_LIMIT = 200;

/** '/display/<display>/window/<window>': the address of a shared window. */
export const windowPath = (displayId, windowId) =>
  `/display/${encodeURIComponent(displayId)}/window/${encodeURIComponent(windowId)}`;

/** The window id in a '/display/<id>/window/<window>' address; null on any other address. */
export function routedWindowId(pathname) {
  const [, section, , part, id] = String(pathname).split('/');
  if (section !== 'display' || part !== 'window' || !id) return null;
  try {
    return decodeURIComponent(id);
  } catch {
    return null;
  }
}

/**
 * Text from the host made safe to show: a string without control or direction-changing
 * characters (which could make one title look like another), trimmed and shortened.
 */
export function cleanLabel(text) {
  if (typeof text !== 'string') return '';
  const plain = text.replace(/[\u0000-\u001f\u007f-\u009f؜‎‏‪-‮⁦-⁩]/g, ' ');
  const tidy = plain.replace(/\s+/g, ' ').trim();
  return tidy.length > LABEL_LIMIT ? `${tidy.slice(0, LABEL_LIMIT - 1)}…` : tidy;
}

const positive = (value) => (Number.isFinite(value) && value > 0 ? Math.round(value) : 0);

/**
 * A window record from a host answer ({ id, app, title, width, height, resized } or a row
 * of GET /api/windows), with checked fields; null without a string id.
 */
export function readWindow(raw) {
  if (typeof raw?.id !== 'string' || !raw.id) return null;
  const record = {
    id: raw.id,
    app: cleanLabel(raw.app),
    title: cleanLabel(raw.title),
    width: positive(raw.width),
    height: positive(raw.height),
  };
  if (typeof raw.displayId === 'string') record.displayId = raw.displayId;
  if (typeof raw.resized === 'boolean') record.resized = raw.resized;
  return record;
}

/**
 * One choice of window can live on under new ids: each tab of a macOS window is a window of
 * its own, and switching tabs makes the host share the visible one instead. The record keeps
 * the ids it had before as `previousIds`. True when `id` is the shared window's id or one it
 * had earlier.
 */
export const sameChoice = (shared, id) => Boolean(shared && id) && (shared.id === id || Boolean(shared.previousIds?.includes(id)));

/**
 * The shared window after the host named `next` (a checked record) for it: the same window
 * with fresher details or its successor, the old id kept in previousIds. An answer naming a
 * tab already left behind may predate the switch and leaves the shared window unchanged; a
 * `moved` message (`moved` true) is the host's latest word, also back to an earlier tab.
 */
export function succeed(shared, next, moved = false) {
  const previousIds = shared.previousIds ?? [];
  if (next.id === shared.id) return { ...shared, ...next, previousIds: shared.previousIds };
  if (previousIds.includes(next.id) && !moved) return shared;
  return { ...shared, ...next, previousIds: [...previousIds.filter((id) => id !== next.id), shared.id] };
}

/** The windows of a GET /api/windows answer, unreadable rows left out. */
export const readWindowList = (answer) =>
  (Array.isArray(answer?.windows) ? answer.windows : []).map(readWindow).filter(Boolean);

/** Request fields for sharing `windowId` (none without one); `fit` only when measured. */
export function windowFields(windowId, fit) {
  if (!windowId) return {};
  return fit ? { windowId, windowFit: { width: fit.width, height: fit.height } } : { windowId };
}

/**
 * Whether a newly measured fit should be sent after `sent`: a different width (rotation,
 * split screen) or a clearly different height (the keyboard opened or closed, so the window
 * should fill what is left above it). Small height changes are not followed.
 */
export function fitWorthSending(sent, next) {
  if (!next) return false;
  if (!sent) return true;
  return Math.abs(next.width - sent.width) >= WIDTH_SLACK_PX || Math.abs(next.height - sent.height) >= HEIGHT_SLACK_PX;
}

/**
 * Calls `refit()` once things have been still after a rotation (REFIT_DELAY_MS) or after the
 * keyboard moved (KEYBOARD_REFIT_DELAY_MS), when `wanted()` says a window is shared and its fit
 * is out of date. A burst of changes gives one call; a rotation in the burst makes it wait the
 * longer delay. A window resize that keeps the width is the keyboard (browsers that shrink the
 * page for it). Returns { keyboardMoved(), stop() }.
 */
export function watchWindowFit({ target = globalThis.window, wanted, refit }) {
  let timer = null;
  let rotating = false;
  let width = target?.innerWidth;
  const schedule = (rotation) => {
    clearTimeout(timer);
    rotating ||= rotation;
    timer = setTimeout(() => {
      timer = null;
      rotating = false;
      if (wanted()) refit();
    }, rotating ? REFIT_DELAY_MS : KEYBOARD_REFIT_DELAY_MS);
  };
  const resized = (event) => {
    const now = target?.innerWidth;
    const turned = event?.type === 'orientationchange' || now !== width;
    width = now;
    schedule(turned);
  };
  const types = ['resize', 'orientationchange'];
  for (const type of types) target?.addEventListener?.(type, resized);
  return {
    keyboardMoved: () => schedule(false),
    stop() {
      clearTimeout(timer);
      for (const type of types) target?.removeEventListener?.(type, resized);
    },
  };
}
