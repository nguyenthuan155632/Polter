// Choosing what to show: reads the host's status, picks a display (from the address, the
// last one viewed, or the primary one) and brings it on screen, in the running session when
// the host can switch it there and in a new session otherwise. One window of a display can be
// shown instead (macOS hosts, or one chosen at the computer on GNOME and KDE); it travels the
// same way and its display stays the fallback.
import { byId } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { LAST_DISPLAY_KEY } from '../core/storage-keys.js';
import { matchTargetFor } from '../display/resolution.js';
import { t } from '../i18n/translate.js';
import { live } from '../transport/session-store.js';
import { hostUpdate } from '../ui/host-update.js';
import { applyFrost } from './preferences.js';
import { sameDeviceStep } from './same-device.js';
import { modeOf, sameSize } from './view.js';
import {
  fitWorthSending,
  forgetWindow,
  matchRememberedWindow,
  readRememberedWindow,
  readWindow,
  readWindowList,
  rememberWindow,
  routedWindowId,
  sameChoice,
  succeed,
  watchWindowFit,
  windowPath,
} from './window-share.js';

/** A 'closed' message this soon after a switch may be about the window shown before it. */
const RECENT_SWITCH_MS = 2000;
const NOTICE_MS = 4000;
/**
 * How long opening waits for the host's window list to find the window shared last. Past it
 * the display is shown, as without a remembered window; a slow list must not hold up the start.
 */
export const WINDOW_LOOKUP_MS = 1500;

const displayPath = (display) => `/display/${encodeURIComponent(display.id)}`;
const firstChoice = (displays) => displays.find((display) => display.primary) || displays[0];

/**
 * What to open with when the host shares windows and `remembered` is the window shared last:
 * the row of `listWindows()` (front to back) that matches it (see matchRememberedWindow) and
 * its display among `displays`, or null when nothing matches, the list fails or takes longer
 * than `waitMs`. Never throws.
 */
export async function findRememberedWindow({ remembered, displays, listWindows, waitMs = WINDOW_LOOKUP_MS }) {
  if (!remembered) return null;
  let timer;
  const late = new Promise((resolve) => {
    timer = setTimeout(() => resolve(null), waitMs);
  });
  try {
    const rows = await Promise.race([listWindows().catch(() => null), late]);
    const shared = matchRememberedWindow(remembered, rows);
    if (!shared) return null;
    const display = displays.find((item) => item.id === shared.displayId) ??
      displays.find((item) => item.id === remembered.displayId);
    return display ? { display, shared } : null;
  } finally {
    clearTimeout(timer);
  }
}

// The display id in a '/display/<id>' address; null on any other address.
function routedDisplayId() {
  const [, section, id = ''] = location.pathname.split('/');
  if (section !== 'display') return null;
  try {
    return decodeURIComponent(id);
  } catch {
    return null;
  }
}

/**
 * `parts` holds the collaborators that are built after the picker: overlay, transport,
 * panels, viewport, sound, refreshTouchMode() and screenHzKnown (a promise that settles
 * once the screen's refresh rate is measured).
 */
export function createDisplayPicker({ view, device, labels, parts }) {
  const { touchUi, phoneUi } = device;
  const notify = (text) => parts.transfer?.showToast(text, NOTICE_MS);

  function reportFailure(context, failure) {
    parts.overlay.showConnection(t('start.failed'), true, { context, error: failure.message || String(failure) });
  }

  function showNothingToView(status) {
    parts.overlay.showConnection(t('start.noDisplay'), true);
    byId('add-virtual-button').hidden = status.virtualDisplays === false;
  }

  function clearView() {
    parts.panels?.closePanel();
    parts.transport.stop();
    view.clear();
    parts.transport.holdReconnects();
  }

  // A virtual display takes this screen's resolution, except on phones.
  function wantsViewerMode(display) {
    if (!display.isVirtual || phoneUi) return false;
    const { platform } = view.host;
    const mode = modeOf(display, platform);
    const target = matchTargetFor(platform);
    return !sameSize(mode, target) || mode.hiDPI !== target.hiDPI;
  }

  async function withViewerMode(display) {
    const route = `/api/displays/${encodeURIComponent(display.id)}/mode`;
    try {
      return await hostRequest(route, 'POST', matchTargetFor(view.host.platform));
    } catch {
      // The virtual display keeps its mode when the host cannot apply this one.
      return display;
    }
  }

  function nameTheTab() {
    const { host, display } = view;
    const shown = view.window?.app || (view.window?.picked ? t('windows.picked') : '') || display.name;
    document.title = host.displays.length > 1 || view.window
      ? `${host.name} · ${shown} · Polter`
      : `${host.name} · Polter`;
    labels.displayName();
  }

  /**
   * Makes `display` (and its window `shared`, or the whole display without one) the current
   * choice: preferences, address, title and every label that names it.
   */
  function adopt(display, push, shared = null) {
    view.setDisplay(display);
    view.setWindow(shared);
    parts.viewport.reserveKeyboardRoom?.(Boolean(shared) && !view.windowLocked);
    view.loadPrefs();
    localStorage.setItem(LAST_DISPLAY_KEY, display.id);
    if (shared) rememberWindow(shared, display.id);
    const path = shared ? windowPath(display.id, shared.id) : displayPath(display);
    if (push) history.pushState(null, '', path);
    else if (location.pathname !== path) history.replaceState(null, '', path);
    nameTheTab();
    if (!touchUi) parts.viewport.setViewMode(view.prefs.view);
    labels.badges();
    parts.refreshTouchMode();
    applyFrost(view.prefs);
    parts.sound.refresh();
    parts.overlay.resetWeakNetworkDetector();
    parts.overlay.refreshHud();
  }

  // The host can move a connected session to another display unless the codec changed or
  // sound is wanted on a session that has no audio track.
  function canSwitchInPlace(link, previousCodec) {
    const { prefs } = view;
    return Boolean(link?.id) &&
      link.pc?.connectionState === 'connected' &&
      !hostUpdate.updating &&
      previousCodec === prefs.codec &&
      !(prefs.audio && !link.audio);
  }

  // Asks the host to show the current display (or window) in `link`, one switch at a time;
  // `extra` fields go with the request.
  // Resolves to false when the switch failed and a new session is needed, true otherwise
  // (switched, fell back from a vanished window, or overtaken by a newer choice).
  async function switchInPlace(link, ticket, extra = {}) {
    const overtaken = () => !view.ticketHolds(ticket) || live.session !== link;
    let asked = {};
    try {
      while (link.switching) {
        await link.switching;
        if (overtaken()) return true;
      }
      const { fps, maxBitrateMbps } = view.profile();
      // A small window may run faster than a whole display: the choice follows the picture.
      if (view.prefs.fps !== fps) {
        view.prefs.fps = fps;
        labels.badges();
      }
      asked = view.windowFields();
      const request = hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/display`, 'POST', {
        displayId: view.display.id,
        ...asked,
        fps,
        maxBitrateMbps,
        updateBitrate: true,
        showCursor: touchUi && view.prefs.touch === 'touch',
        ...extra,
      });
      link.switching = request.catch(() => {});
      let answer;
      try {
        answer = await request;
      } finally {
        if (link.switching) link.switching = null;
      }
      link.switchedAt = performance.now();
      link.decodeWatch?.settle();
      if (overtaken()) return true;
      adoptWindowAnswer(asked.windowId, answer.window);
      parts.transport.claimDisplay(view.display.id);
      link.playback.reapplyAudio();
      link.sendText('request-keyframe');
      return true;
    } catch (failure) {
      if (asked.windowId && failure.status === 404 && !overtaken()) {
        windowGone(asked.windowId);
        return true;
      }
      return !view.ticketHolds(ticket);
    }
  }

  /**
   * Takes in the host's description of the shared window after asking for `windowId`. An
   * answer for an older choice changes nothing; an answer without the window means the host
   * shows the whole display; another id is the tab the host shows in its place.
   */
  function adoptWindowAnswer(windowId, answer) {
    if (!sameChoice(view.window, windowId)) return;
    const shown = readWindow(answer);
    if (!shown) {
      leaveWindow(t('windows.gone'));
      return;
    }
    const wasInRoom = view.window.virtualDisplay === true;
    follow(shown);
    // The host cannot aim the pointer inside this window: said once, as it is shared.
    if (shown.pointer === false) notify(t('windows.keysOnly'));
    if (!wasInRoom && shown.virtualDisplay === true) notify(t('windows.roomMoved'));
    parts.tabStrip?.answer(answer);
    // The host's usable area may change the Sharp factor. The host has already shrunk a fit
    // that was too large, keeping its shape, so a refit follows only when the size really
    // differs from the one asked (see fitWorthSending). A window on a virtual display is not
    // held to its display's area.
    if (!shown.virtualDisplay && view.rememberUsable(shown.usable) && live.session) refit();
  }

  // Makes `next` the shared window's current state (see succeed()); a new id replaces the
  // address, and nothing else changes: no request, history entry, zoom or fit.
  function follow(next, moved = false) {
    const before = view.window.id;
    view.window = succeed(view.window, next, moved);
    rememberWindow(view.window, view.display.id);
    if (view.window.id !== before) history.replaceState(null, '', windowPath(view.display.id, view.window.id));
    nameTheTab();
  }

  // Shows the fallback display again without asking the host, which already shows it.
  function leaveWindow(notice) {
    if (!view.window) return;
    view.newTicket();
    adopt(view.display, false);
    notify(notice);
  }

  /** The host no longer has `windowId`: show its display instead, with a short notice. */
  function windowGone(windowId) {
    if (view.window?.id !== windowId) {
      // An id the shared window had before a tab switch: sharing goes on under the new one,
      // whose size is asked for again.
      if (!sameChoice(view.window, windowId)) return;
      view.sentFit = null;
      if (live.session) refit();
      else parts.transport.connect();
      return;
    }
    notify(t('windows.gone'));
    select(view.display, false, view.newTicket(), false);
  }

  /** The user chose a whole display: it is shown, and no window is remembered any more. */
  function selectDisplay(display, push, ticket) {
    forgetWindow();
    return select(display, push, ticket);
  }

  /** Shares one window: `shared` is a row of GET /api/windows. */
  function selectWindow(shared) {
    const display = view.host?.displays?.find((item) => item.id === shared.displayId) || view.display;
    if (!display) return Promise.resolve();
    return select(display, true, view.newTicket(), false, shared);
  }

  // The window being chosen at the computer, while the host waits for that choice.
  let picking = null;

  /**
   * Has the person at the computer choose a window in the desktop's own sharing dialog
   * (hosts with status `windowPicker`), then shares it like a window from the list. The host
   * answers once a window is chosen or the dialog refused, which may take minutes. Resolves
   * to true once shared, false otherwise, with the host's reason as a notice. A call while
   * one waits joins it.
   */
  function pickWindow() {
    picking ??= (async () => {
      try {
        const answer = await hostRequest('/api/windows/pick', 'POST', {});
        const chosen = readWindow(answer?.window);
        if (!chosen) throw new Error(t('windows.pickFailed'));
        if (chosen.viewOnly) notify(t('windows.viewOnlyNote'));
        await selectWindow(chosen);
        return true;
      } catch (failure) {
        notify(failure?.message || t('windows.pickFailed'));
        return false;
      } finally {
        picking = null;
      }
    })();
    return picking;
  }

  /** Whether a window is being chosen at the computer now. */
  const isPickingWindow = () => picking !== null;

  /**
   * Shows the current choice afresh: the host fits the shared window again, brings it to the
   * front and sends a key frame, or sends a key frame of the whole display. A session that
   * cannot be switched in place is replaced by a new one.
   */
  async function refreshView() {
    if (!view.display) return;
    const ticket = view.newTicket();
    const link = live.session;
    view.sentFit = null;
    if (canSwitchInPlace(link, view.prefs?.codec) && (await switchInPlace(link, ticket, { raise: true }))) return;
    if (view.ticketHolds(ticket)) parts.transport.connect();
  }

  // Nothing is refitted while the host shows the whole display for its lock screen. A changed
  // room choice is sent even when the size stays: it alone takes the window off the virtual
  // display.
  const fitIsStale = () =>
    Boolean(view.window) && !view.windowLocked &&
    (fitWorthSending(view.sentFit, view.windowFit()) || view.roomChanged());

  // Asks the host to fit the shared window to this screen again, in the running session. One
  // request at a time: changes made meanwhile give one more request, measured when it is sent,
  // so the last answer is always about the latest size.
  let refitting = false;
  let refitAgain = false;
  async function refit() {
    if (refitting) {
      refitAgain = true;
      return;
    }
    refitting = true;
    try {
      do {
        refitAgain = false;
        const link = live.session;
        if (!fitIsStale() || !canSwitchInPlace(link, view.prefs?.codec)) break;
        await switchInPlace(link, view.latestTicket());
      } while (refitAgain);
    } finally {
      refitting = false;
    }
  }
  if (touchUi) watchWindowFit({ wanted: fitIsStale, refit });

  /** The window text or room choice changed: refit the shared window in the running session. */
  function windowTextChanged() {
    if (view.window && live.session) refit();
  }

  /** Asks again for the shared window without extra room, even when nothing seems changed. */
  function bringWindowBack() {
    if (!view.window || !live.session) return;
    view.sentFit = null;
    refit();
  }

  /**
   * The host's screen is locked or shows the screen saver (`locked`), or is open again: while
   * locked the host shows the whole display so the lock screen can be seen and typed into,
   * and the picture is laid out as a whole display; the window stays the choice, and the host
   * shows it again by itself once unlocked, at `width` x `height` points when given.
   */
  function screenLocked(locked, width, height) {
    const was = view.windowLocked;
    view.windowLocked = locked;
    parts.viewport.reserveKeyboardRoom?.(!locked);
    if (!locked && width > 0 && height > 0) view.window = { ...view.window, width, height };
    if (was !== locked) notify(t(locked ? 'windows.locked' : 'windows.unlocked'));
    // The stage may have turned meanwhile.
    if (!locked && was && live.session) refit();
  }

  /**
   * Returns the handler for the host's 'window' messages on `link`: the shared window was
   * closed (the host already shows its display), hidden, shown again, resized, or moved to
   * another tab of the same window, which the host already shows; or the host's screen was
   * locked or unlocked (see screenLocked).
   */
  function followWindow(link) {
    const resizes = ['moved', 'resized', 'locked', 'unlocked'];
    return (message) => {
      const { state, width, height } = message;
      if (live.session !== link || !view.window) return;
      if (resizes.includes(state)) link.decodeWatch?.settle();
      if (state === 'moved') {
        const next = readWindow(message.window);
        if (next && (message.from === view.window.id || next.id === view.window.id)) follow(next, true);
      } else if (state === 'closed') {
        // Possibly about the window shown before the latest switch: ask again, and the host
        // answers 404 when it really is the current one that is gone.
        const recent = performance.now() - (link.switchedAt ?? -Infinity) < RECENT_SWITCH_MS;
        if (link.switching || recent) switchInPlace(link, view.latestTicket());
        else leaveWindow(t('windows.closed'));
      } else if (state === 'hidden' || state === 'visible') {
        notify(t(`windows.${state}`));
      } else if (state === 'resized' && width > 0 && height > 0) {
        view.window = { ...view.window, width, height };
      } else if (state === 'locked' || state === 'unlocked') {
        screenLocked(state === 'locked', width, height);
      }
    };
  }

  /**
   * Shows `next`, or only its window `shared`. `push` adds a history entry; `matchViewer`
   * lets a virtual display take this screen's resolution first.
   */
  async function select(next, push, ticket = view.newTicket(), matchViewer = true, shared = null) {
    if (!view.ticketHolds(ticket)) return;
    await parts.screenHzKnown;
    if (!view.ticketHolds(ticket)) return;
    let display = next;
    if (matchViewer && !shared && wantsViewerMode(next)) display = await withViewerMode(next);
    if (!view.ticketHolds(ticket)) return;
    const running = live.session;
    const previousCodec = view.prefs?.codec;
    adopt(display, push, shared);
    if (canSwitchInPlace(running, previousCodec) && await switchInPlace(running, ticket)) return;
    parts.transport.stop();
    await parts.transport.connect();
  }

  // Picks the display for a freshly read status and shows it.
  async function open(status, ticket) {
    const wanted = routedDisplayId();
    const lastDisplay = wanted ?? localStorage.getItem(LAST_DISPLAY_KEY);
    const match = status.displays.find((display) => display.id === lastDisplay);
    const next = match ?? firstChoice(status.displays);
    if (!status.screenRecording && status.platform === 'macos') throw new Error(t('start.needCapture'));
    if (!next) {
      showNothingToView(status);
      return;
    }
    // An address that names a display the host no longer has moves on to the one shown instead.
    if (wanted && !match) history.replaceState(null, '', displayPath(next));
    const sharing = status.windowSharing === true;
    const windowId = match && sharing ? routedWindowId(location.pathname) : null;
    // Without an address (or with the address of the window shared last, which a restarted
    // app may have given a new id), the window shared last is looked up before anything is
    // shown, so the display does not flash up first. It is looked up once per opening: when
    // it has gone by the time it is asked for, its display stays.
    const remembered = sharing ? readRememberedWindow() : null;
    const lookUp = remembered && (wanted === null || (windowId && windowId === remembered.id));
    if (lookUp) {
      const listWindows = async () => readWindowList(await hostRequest('/api/windows'));
      const found = await findRememberedWindow({ remembered, displays: status.displays, listWindows });
      if (!view.ticketHolds(ticket)) return;
      if (found) {
        await select(found.display, false, ticket, false, found.shared);
        return;
      }
    }
    await select(next, false, ticket, !windowId, windowId ? { id: windowId } : null);
  }

  /** Drops the current session and starts over from the host's status. */
  async function load() {
    const ticket = view.newTicket();
    clearView();
    const { overlay } = parts;
    try {
      const status = await hostRequest('/api/status');
      if (!view.ticketHolds(ticket)) return;
      view.host = status;
      const finished = hostUpdate.completedVersion;
      if (finished && status.update?.current !== finished) hostUpdate.completedVersion = null;
      overlay.receiveHostUpdate(status.update);
      if (hostUpdate.updating) return;
      if (status.sameDevice) {
        const step = sameDeviceStep(status);
        if (step.go) {
          location.replace(step.go);
          return;
        }
        overlay.showConnection(t(step.say), true);
        byId('reconnect-button').hidden = true;
        return;
      }
      // A host with no working video encoder cannot send a picture: say why before trying.
      if (typeof status.videoProblem === 'string' && status.videoProblem) {
        overlay.showConnection(status.videoProblem, true);
        return;
      }
      await open(status, ticket);
    } catch (failure) {
      if (!view.ticketHolds(ticket)) return;
      if (failure.status === 401 || failure.authRequired) {
        overlay.showAuth();
        return;
      }
      const prerequisites = [t('start.needCapture'), t('start.displayGone')];
      if (prerequisites.includes(failure.message)) overlay.showConnection(failure.message, true);
      else reportFailure('Web Viewer status', failure);
    }
  }

  /** The offer after repeated startup failures: H.264 with Data Saver, in a new session. */
  function useLighterStream() {
    const { display, prefs } = view;
    if (hostUpdate.updating || !display || !prefs) return;
    parts.transport.forgetStartupFailures();
    parts.transport.allowHevcAgain();
    prefs.codec = 'H264';
    prefs.dataSaver = true;
    prefs.fps = view.profile(prefs).fps;
    view.save();
    labels.badges();
    parts.transport.connect();
  }

  /** Creates a virtual display in this screen's resolution and shows it. */
  async function addVirtualDisplay() {
    const button = byId('add-virtual-button');
    const ticket = view.newTicket();
    button.disabled = true;
    try {
      const created = await hostRequest('/api/displays', 'POST', matchTargetFor(view.host?.platform));
      await select(created, true, ticket);
    } catch (failure) {
      if (!view.ticketHolds(ticket)) return;
      if (failure.code === 'vdd-not-installed') parts.overlay.showConnection(failure.message, true);
      else reportFailure('Add virtual display', failure);
      button.hidden = false;
    } finally {
      button.disabled = false;
    }
  }

  return {
    load,
    select,
    selectDisplay,
    selectWindow,
    pickWindow,
    isPickingWindow,
    refreshView,
    followWindow,
    windowTextChanged,
    bringWindowBack,
    adoptWindowAnswer,
    windowGone,
    useLighterStream,
    addVirtualDisplay,
  };
}
