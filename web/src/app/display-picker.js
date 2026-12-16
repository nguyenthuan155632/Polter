// Choosing what to show: reads the host's status, picks a display (from the address, the
// last one viewed, or the primary one) and brings it on screen, in the running session when
// the host can switch it there and in a new session otherwise.
import { byId } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { LAST_DISPLAY_KEY } from '../core/storage-keys.js';
import { matchTargetFor } from '../display/resolution.js';
import { t } from '../i18n/translate.js';
import { live } from '../transport/session-store.js';
import { hostUpdate } from '../ui/host-update.js';
import { modeOf, sameSize } from './view.js';

const displayPath = (display) => `/display/${encodeURIComponent(display.id)}`;
const firstChoice = (displays) => displays.find((display) => display.primary) || displays[0];

// The display id in a '/display/<id>' address; null on any other address.
function routedDisplayId() {
  const [, section, id = ''] = location.pathname.split('/');
  return section === 'display' ? decodeURIComponent(id) : null;
}

/**
 * `parts` holds the collaborators that are built after the picker: overlay, transport,
 * panels, viewport, sound, refreshTouchMode() and screenHzKnown (a promise that settles
 * once the screen's refresh rate is measured).
 */
export function createDisplayPicker({ view, device, labels, parts }) {
  const { touchUi, phoneUi } = device;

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

  // Makes `display` the current one: preferences, address, title and every label that names it.
  function adopt(display, push) {
    view.setDisplay(display);
    view.loadPrefs();
    localStorage.setItem(LAST_DISPLAY_KEY, display.id);
    const path = displayPath(display);
    if (push) history.pushState(null, '', path);
    else if (location.pathname !== path) history.replaceState(null, '', path);
    const { host, prefs } = view;
    document.title = host.displays.length > 1
      ? `${host.name} · ${display.name} · Polter`
      : `${host.name} · Polter`;
    if (!touchUi) parts.viewport.setViewMode(prefs.view);
    labels.displayName();
    labels.badges();
    parts.refreshTouchMode();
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

  // Asks the host to show the current display in `link`, one switch at a time. Resolves to
  // false when the switch failed and a new session is needed, true otherwise (switched, or
  // overtaken by a newer choice).
  async function switchInPlace(link, ticket) {
    const overtaken = () => !view.ticketHolds(ticket) || live.session !== link;
    try {
      while (link.switching) {
        await link.switching;
        if (overtaken()) return true;
      }
      const { fps, maxBitrateMbps } = view.profile();
      const request = hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/display`, 'POST', {
        displayId: view.display.id,
        fps,
        maxBitrateMbps,
        updateBitrate: true,
        showCursor: touchUi && view.prefs.touch === 'touch',
      });
      link.switching = request.catch(() => {});
      try {
        await request;
      } finally {
        if (link.switching) link.switching = null;
      }
      if (overtaken()) return true;
      parts.transport.claimDisplay(view.display.id);
      link.playback.reapplyAudio();
      link.sendText('request-keyframe');
      return true;
    } catch {
      return !view.ticketHolds(ticket);
    }
  }

  /**
   * Shows `next`. `push` adds a history entry; `matchViewer` lets a virtual display take
   * this screen's resolution first.
   */
  async function select(next, push, ticket = view.newTicket(), matchViewer = true) {
    if (!view.ticketHolds(ticket)) return;
    await parts.screenHzKnown;
    if (!view.ticketHolds(ticket)) return;
    let display = next;
    if (matchViewer && wantsViewerMode(next)) display = await withViewerMode(next);
    if (!view.ticketHolds(ticket)) return;
    const running = live.session;
    const previousCodec = view.prefs?.codec;
    adopt(display, push);
    if (canSwitchInPlace(running, previousCodec) && await switchInPlace(running, ticket)) return;
    parts.transport.stop();
    await parts.transport.connect();
  }

  // Picks the display for a freshly read status and shows it.
  async function open(status, ticket) {
    const wanted = routedDisplayId();
    const remembered = wanted ?? localStorage.getItem(LAST_DISPLAY_KEY);
    const match = status.displays.find((display) => display.id === remembered);
    const next = match ?? firstChoice(status.displays);
    if (!status.screenRecording && status.platform === 'macos') throw new Error(t('start.needCapture'));
    if (!next) {
      showNothingToView(status);
      return;
    }
    // An address that names a display the host no longer has moves on to the one shown instead.
    if (wanted && !match) history.replaceState(null, '', displayPath(next));
    await select(next, false, ticket);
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
        overlay.showConnection(t('start.sameDevice'), true);
        byId('reconnect-button').hidden = true;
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

  /**
   * Returns the handler for the host's 'display-configuration-changed' message on `link`:
   * re-reads the status and stays on the current display, or moves to the first choice when
   * that display is gone.
   */
  function watchDisplays(link) {
    return async () => {
      if (live.session !== link) return;
      const ticket = view.latestTicket();
      const overtaken = () => live.session !== link || !view.ticketHolds(ticket);
      try {
        const status = await hostRequest('/api/status');
        if (overtaken()) return;
        view.host = status;
        const current = view.display && status.displays.find((display) => display.id === view.display.id);
        const next = current || firstChoice(status.displays);
        if (!next) {
          clearView();
          showNothingToView(status);
          return;
        }
        if (!current) history.replaceState(null, '', displayPath(next));
        await select(next, false, view.newTicket(), false);
      } catch (failure) {
        if (!overtaken()) reportFailure('Display refresh', failure);
      }
    };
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

  return { load, select, watchDisplays, useLighterStream, addVirtualDisplay };
}
