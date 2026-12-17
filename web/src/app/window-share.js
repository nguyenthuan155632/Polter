// Sharing one host window instead of a whole display: its address, the fields that ask the
// host for it, the host's description of it, and when a touch screen should ask the host to
// fit it again.

/** Window-related resizes are acted on once they have been quiet this long (rotation settles). */
export const REFIT_DELAY_MS = 400;
/** Fit changes smaller than this are not worth a request. */
const FIT_SLACK_PX = 8;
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
 * split screen) or more height (keyboard or browser bar gone). Less height alone is the
 * on-screen keyboard opening, which the window should not follow.
 */
export function fitWorthSending(sent, next) {
  if (!next) return false;
  if (!sent) return true;
  return Math.abs(next.width - sent.width) >= FIT_SLACK_PX || next.height - sent.height >= FIT_SLACK_PX;
}

/**
 * Calls `refit()` once the viewer's size has been still for REFIT_DELAY_MS after a resize
 * or rotation, when `wanted()` says a window is shared and its fit is out of date.
 * Returns a function that stops watching.
 */
export function watchWindowFit({ target = globalThis.window, wanted, refit, delay = REFIT_DELAY_MS }) {
  let timer = null;
  const settle = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      if (wanted()) refit();
    }, delay);
  };
  const types = ['resize', 'orientationchange'];
  for (const type of types) target?.addEventListener?.(type, settle);
  return () => {
    clearTimeout(timer);
    for (const type of types) target?.removeEventListener?.(type, settle);
  };
}
