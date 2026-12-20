// Sharing one host window instead of a whole display: its address, the fields that ask the
// host for it, the host's description of it, and when a touch screen should ask the host to
// fit it again.
import { LAST_WINDOW_KEY, usableSizeKey, WINDOW_ROOM_KEY, WINDOW_TEXT_KEY } from '../core/storage-keys.js';

/** A rotation or other change of the page's size is acted on once it has been quiet this long. */
export const REFIT_DELAY_MS = 400;
/** Width changes smaller than this are not worth a request. */
const WIDTH_SLACK_PX = 8;
/** Height changes smaller than this (rounding, a browser bar) neither. */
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
 * A window record from a host answer ({ id, app, title, width, height, resized, usable,
 * virtualDisplay, room, pointer, picked, viewOnly } or a row of GET /api/windows), with
 * checked fields; null without a string id. `virtualDisplay` is true while the host keeps the
 * window on a virtual display for room, `room` the points it may take there. `pointer` is
 * false when the host cannot tell where the window is (some Wayland desktops), so only keys
 * reach it. `picked` marks a window chosen at the computer (POST /api/windows/pick), which the
 * host neither fits nor moves; `viewOnly` one it shares without control.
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
  const appId = cleanLabel(raw.appId);
  if (appId) record.appId = appId;
  if (typeof raw.resized === 'boolean') record.resized = raw.resized;
  const usable = { width: positive(raw.usable?.width), height: positive(raw.usable?.height) };
  if (usable.width && usable.height) record.usable = usable;
  if (typeof raw.virtualDisplay === 'boolean') record.virtualDisplay = raw.virtualDisplay;
  if (raw.pointer === false) record.pointer = false;
  const room = { width: positive(raw.room?.width), height: positive(raw.room?.height) };
  if (room.width && room.height) record.room = room;
  // Back on its own display: an earlier room is no longer true (see succeed()).
  else if (record.virtualDisplay === false) record.room = undefined;
  if (raw.picked === true) record.picked = true;
  if (typeof raw.viewOnly === 'boolean') record.viewOnly = raw.viewOnly;
  return record;
}

/**
 * Whether input may go to what is shown: not to a window the host shares view only (one
 * chosen at the computer on a desktop that allows no control of a single window).
 */
export const takesInput = (shared) => shared?.viewOnly !== true;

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

/**
 * Request fields for sharing `windowId` (none without one); `fit` only when measured, and
 * `windowRoom` with it when the window may go to a virtual display for room (`room`).
 */
export function windowFields(windowId, fit, room = false) {
  if (!windowId) return {};
  if (!fit) return { windowId };
  const fields = { windowId, windowFit: { width: fit.width, height: fit.height } };
  if (room) fields.windowRoom = true;
  return fields;
}

/**
 * Whether a newly measured fit should be sent after `sent`: a different width (rotation,
 * split screen) or a clearly different height (split screen). Fits are measured with the
 * keyboard closed, so the keyboard never makes one worth sending.
 */
export function fitWorthSending(sent, next) {
  if (!next) return false;
  if (!sent) return true;
  return Math.abs(next.width - sent.width) >= WIDTH_SLACK_PX || Math.abs(next.height - sent.height) >= HEIGHT_SLACK_PX;
}

/**
 * Calls `refit()` once the page has kept its size for REFIT_DELAY_MS after a rotation or
 * resize, when `wanted()` says a window is shared and its fit is out of date (a keyboard
 * opening or closing never makes it so). A burst of changes gives one call.
 * Returns { stop() }.
 */
export function watchWindowFit({ target = globalThis.window, wanted, refit }) {
  let timer = null;
  const resized = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      if (wanted()) refit();
    }, REFIT_DELAY_MS);
  };
  const types = ['resize', 'orientationchange'];
  for (const type of types) target?.addEventListener?.(type, resized);
  return {
    stop() {
      clearTimeout(timer);
      for (const type of types) target?.removeEventListener?.(type, resized);
    },
  };
}

/** The stored window text choice of this viewer ('sharp' unless 'large' was chosen). */
export function readWindowText() {
  try {
    return globalThis.localStorage?.getItem(WINDOW_TEXT_KEY) === 'large' ? 'large' : 'sharp';
  } catch {
    return 'sharp';
  }
}

export function storeWindowText(choice) {
  try {
    globalThis.localStorage?.setItem(WINDOW_TEXT_KEY, choice === 'large' ? 'large' : 'sharp');
  } catch {}
}

/**
 * Whether this viewer lets a window shared in Sharp go to a virtual display on the host when
 * the host's own screen is too small for it (off unless chosen: it moves the window off the
 * screen of whoever sits at the host while shared).
 */
export function readWindowRoom() {
  try {
    return globalThis.localStorage?.getItem(WINDOW_ROOM_KEY) === '1';
  } catch {
    return false;
  }
}

export function storeWindowRoom(on) {
  try {
    globalThis.localStorage?.setItem(WINDOW_ROOM_KEY, on ? '1' : '0');
  } catch {}
}

/** The usable size ({ width, height } in points) last reported for display `displayId`, or null. */
export function readUsable(displayId) {
  try {
    const stored = JSON.parse(globalThis.localStorage?.getItem(usableSizeKey(displayId)) || 'null');
    return stored?.width > 0 && stored?.height > 0 ? { width: stored.width, height: stored.height } : null;
  } catch {
    return null;
  }
}

export function storeUsable(displayId, usable) {
  try {
    globalThis.localStorage?.setItem(usableSizeKey(displayId), JSON.stringify(usable));
  } catch {}
}

/**
 * Factor by which a window fitted in Sharp is larger than the screen in points: the screen's
 * device pixels per host pixel (devicePixelRatio over the host's pixels per point, read from
 * the display), never below 1, and no more than lets `base`, the screen's room with the
 * keyboard closed, fit into `usable` (the host's usable area, or else the display) whole, so
 * the window keeps the screen's shape. 1 when a size is unknown. With `room` (the host may
 * put the window on a virtual display) the display does not limit it: the host does.
 *
 * `base` is the room with the keyboard closed, which the window keeps while it is open.
 */
export function sharpFactor({ base, density, display, usable, room = false }) {
  const hostScale = display?.width > 0 && display?.pixelWidth > 0 ? display.pixelWidth / display.width : 0;
  if (!(hostScale > 0) || !(density > 0) || !(base?.width > 0 && base?.height > 0)) return 1;
  if (room) return Math.max(1, density / hostScale);
  const limit = usable?.width > 0 && usable?.height > 0 ? usable : display;
  const across = limit.width > 0 ? limit.width / base.width : Infinity;
  const down = limit.height > 0 ? limit.height / base.height : Infinity;
  return Math.max(1, Math.min(density / hostScale, across, down));
}

/** `fit` made `factor` times larger, in whole points (rounded down, so it stays inside a limit). */
export function scaleFit(fit, factor) {
  if (!fit || factor === 1) return fit;
  const down = (side) => Math.floor(side * factor + 1e-6);
  return { width: down(fit.width), height: down(fit.height) };
}

// The window shared last. Window ids change when an app restarts, so the app's identity (its
// bundle id where the host gives one, and its name) is kept with the id; the title never is.

/** The window shared last ({ id, app, appId, displayId }), or null. */
export function readRememberedWindow() {
  try {
    const stored = JSON.parse(globalThis.localStorage?.getItem(LAST_WINDOW_KEY) || 'null');
    if (typeof stored?.id !== 'string' || !stored.id) return null;
    const remembered = { id: stored.id, app: typeof stored.app === 'string' ? stored.app : '' };
    if (typeof stored.appId === 'string' && stored.appId) remembered.appId = stored.appId;
    if (typeof stored.displayId === 'string') remembered.displayId = stored.displayId;
    return remembered;
  } catch {
    return null;
  }
}

/** Remembers `shared` (a window record) as the window to show next time; needs its app. */
export function rememberWindow(shared, displayId) {
  if (!shared?.id || !(shared.app || shared.appId)) return;
  const record = { id: shared.id, app: shared.app || '' };
  if (shared.appId) record.appId = shared.appId;
  if (typeof displayId === 'string') record.displayId = displayId;
  try {
    globalThis.localStorage?.setItem(LAST_WINDOW_KEY, JSON.stringify(record));
  } catch {}
}

export function forgetWindow() {
  try {
    globalThis.localStorage?.removeItem(LAST_WINDOW_KEY);
  } catch {}
}

/**
 * The row of `windows` (GET /api/windows, front to back) to show for `remembered`: the same
 * window if its id is still there and still belongs to the same app, else the app's front
 * window; null without a match. The app is told by its bundle id when both sides have one,
 * else by its name.
 */
export function matchRememberedWindow(remembered, windows) {
  if (!(remembered?.app || remembered?.appId) || !Array.isArray(windows)) return null;
  const sameApp = (row) =>
    remembered.appId && row.appId ? row.appId === remembered.appId : Boolean(remembered.app) && row.app === remembered.app;
  return windows.find((row) => row.id === remembered.id && sameApp(row)) ?? windows.find(sameApp) ?? null;
}
