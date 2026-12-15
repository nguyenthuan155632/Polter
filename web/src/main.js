// Polter web viewer: wires the modules together and chooses the display to show.
import { createAudioToggle } from './app/audio-toggle.js';
import { readStoredPrefs, resolvePrefs, storePrefs } from './app/preferences.js';
import { byId, setButtonLabel } from './core/dom.js';
import { hostRequest } from './core/http.js';
import { LAST_DISPLAY_KEY } from './core/storage-keys.js';
import { createDesktopViewport } from './display/desktop-viewport.js';
import { frameRateChoices, measureViewerRefreshRate, streamProfile as profileFor } from './display/refresh-rate.js';
import { matchTargetFor } from './display/resolution.js';
import { createTouchViewport } from './display/touch-viewport.js';
import { onLanguageChange, startLanguageTracking, t } from './i18n/translate.js';
import { createInputController } from './input/controller.js';
import { createTransferHub } from './transfer/index.js';
import { normalizeCodecName } from './transport/codec-offer.js';
import { rememberRtcStats, sampleRtcStats } from './transport/rtc-stats.js';
import { createSessionController } from './transport/session.js';
import { live } from './transport/session-store.js';
import { hostUpdate } from './ui/host-update.js';
import { createOverlay } from './ui/overlay.js';
import { installPopovers } from './ui/panels/index.js';
import { attachFullscreenButton, attachToolbarAutoHide, createToolbarVisibility } from './ui/toolbar.js';
import { installTouchControls } from './ui/touch-controls/index.js';

startViewer();

function startViewer() {
  startLanguageTracking();
  document.body.classList.add('viewer-page');
  byId('app-shell').hidden = false;
  const video = byId('remote-video');
  const touchUi =
    matchMedia('(pointer: coarse)').matches ||
    (navigator.maxTouchPoints > 0 && matchMedia('(max-width: 1024px)').matches && !matchMedia('(pointer: fine)').matches);
  const phoneUi = touchUi && Math.min(screen.width, screen.height) < 600;
  document.body.classList.toggle('touch-ui', touchUi);
  const stage = byId('remote-stage');
  const toolbar = byId('control-bar');
  const panel = byId('popover');
  let host;
  let display;
  let prefs;
  let input;
  let panels;
  let transfer;
  let viewerHz = 60;
  let selectionGeneration = 0;

  const getHost = () => host;
  const getDisplay = () => display;
  const syncHostCursorBaked = () => {
    stage.classList.toggle('host-cursor-baked', !touchUi && Boolean(display?.cursorBaked));
  };
  const setDisplay = (next) => {
    display = next;
    syncHostCursorBaked();
  };
  const getPrefs = () => prefs;
  const getSession = () => live.session;
  const beginSelection = () => ++selectionGeneration;
  const getSelectionGeneration = () => selectionGeneration;
  const isSelectionCurrent = (generation) => generation === selectionGeneration;

  const streamProfile = (p = prefs) => profileFor(p, frameRateChoices(display?.refreshRate, viewerHz));

  const viewerHzReady = measureViewerRefreshRate().then((hz) => {
    viewerHz = hz;
    if (display && prefs && !prefs.dataSaver) {
      const nextFps = streamProfile(prefs).fps;
      if (nextFps > prefs.fps) {
        prefs.fps = nextFps;
        refreshBadges();
        const session = live.session;
        if (session?.id && session.pc?.connectionState === 'connected') {
          hostRequest('/api/sessions/' + encodeURIComponent(session.id) + '/stream', 'POST', {
            fps: nextFps,
            updateBitrate: true,
            maxBitrateMbps: null,
          }).catch(() => {});
        }
      }
    }
    return hz;
  });

  function save() {
    if (!display || !prefs) return;
    storePrefs(display.id, prefs);
  }

  // The red dot on the display button marks a resolution that differs from this screen.
  function refreshBadges() {
    if (!display || !prefs) return;
    const isWindows = host?.platform === 'windows';
    const target = matchTargetFor(host?.platform);
    const currentWidth = isWindows ? (display.pixelWidth || display.width) : display.width;
    const currentHeight = isWindows ? (display.pixelHeight || display.height) : display.height;
    const mismatch = !phoneUi && (currentWidth !== target.width || currentHeight !== target.height);
    byId('display-mismatch-dot').hidden = !mismatch;
    setButtonLabel('stream-button', prefs.dataSaver ? t('panel.dataSaver') : prefs.fps + ' fps');
    byId('stream-button').title = t('toolbar.streamTitle');
  }

  const audio = createAudioToggle({ video, getPrefs, save });
  const refreshSound = audio.refresh;
  const fullscreen = attachFullscreenButton({ refreshBadges });
  const bar = createToolbarVisibility({ toolbar, panel });
  const { reveal, scheduleHide } = bar;

  let overlay;
  let session;

  async function load() {
    const generation = beginSelection();
    panels?.closePanel();
    session.stop();
    display = null;
    syncHostCursorBaked();
    prefs = null;
    session.setSuppressAutoReconnect(true);
    try {
      const status = await hostRequest('/api/status');
      if (!isSelectionCurrent(generation)) return;
      host = status;
      if (hostUpdate.completedVersion && status.update?.current !== hostUpdate.completedVersion) {
        hostUpdate.completedVersion = null;
      }
      overlay.receiveHostUpdate(host.update);
      if (hostUpdate.updating) return;
      if (host.sameDevice) {
        overlay.showConnection(t('conn.sameDevice'), true);
        byId('reconnect-button').hidden = true;
        return;
      }
      const routeId =
        location.pathname.split('/')[1] === 'display'
          ? decodeURIComponent(location.pathname.split('/')[2] || '')
          : null;
      const id = routeId ?? localStorage.getItem(LAST_DISPLAY_KEY);
      let next = host.displays.find((item) => item.id === id);
      const fellBackFromRoute = Boolean(routeId && !next);
      next ??= host.displays.find((item) => item.primary) || host.displays[0];
      if (!host.screenRecording && host.platform === 'macos') {
        throw new Error(t('conn.needScreenPerm'));
      }
      if (!next) {
        overlay.showConnection(t('conn.noDisplay'), true);
        byId('add-virtual-button').hidden = host.virtualDisplays === false;
        return;
      }
      if (fellBackFromRoute) {
        history.replaceState(null, '', '/display/' + encodeURIComponent(next.id));
      }
      await selectDisplay(next, false, generation);
    } catch (error) {
      if (!isSelectionCurrent(generation)) return;
      if (error.status === 401 || error.authRequired) {
        overlay.showAuth();
        return;
      }
      const isPrerequisite = error.message === t('conn.needScreenPerm') || error.message === t('conn.displayGone');
      if (isPrerequisite) overlay.showConnection(error.message, true);
      else overlay.showConnection(t('conn.failed'), true, { context: 'Web Viewer status', error: error.message || String(error) });
    }
  }

  // Shows `next`: a virtual display first takes this screen's resolution; a connected session
  // switches display in place when possible, otherwise a new session is started.
  async function selectDisplay(next, push, generation = beginSelection(), matchViewer = true) {
    if (!isSelectionCurrent(generation)) return;
    await viewerHzReady;
    if (!isSelectionCurrent(generation)) return;
    if (next.isVirtual && matchViewer && !phoneUi) {
      const isWindows = host.platform === 'windows';
      const target = matchTargetFor(host.platform);
      const currentWidth = isWindows ? (next.pixelWidth || next.width) : next.width;
      const currentHeight = isWindows ? (next.pixelHeight || next.height) : next.height;
      const currentHiDPI = !isWindows && (next.pixelWidth || next.width) > next.width;
      if (currentWidth !== target.width || currentHeight !== target.height || currentHiDPI !== target.hiDPI) {
        try {
          next = await hostRequest('/api/displays/' + encodeURIComponent(next.id) + '/mode', 'POST', target);
        } catch {
          // The virtual display keeps its mode when the host cannot apply this one.
        }
      }
    }
    if (!isSelectionCurrent(generation)) return;
    const previousSession = live.session;
    const previousCodec = prefs?.codec;
    display = next;
    syncHostCursorBaked();
    prefs = resolvePrefs(readStoredPrefs(display.id));
    prefs.fps = streamProfile(prefs).fps;
    const hostCodecs = Array.isArray(host.codecs) ? host.codecs : [];
    if (prefs.codec !== 'auto' && !hostCodecs.includes(prefs.codec)) prefs.codec = 'auto';
    localStorage.setItem(LAST_DISPLAY_KEY, display.id);
    const path = '/display/' + encodeURIComponent(display.id);
    if (push) history.pushState(null, '', path);
    else if (location.pathname !== path) history.replaceState(null, '', path);
    document.title =
      host.displays.length > 1
        ? host.name + ' · ' + display.name + ' · Polter'
        : host.name + ' · Polter';
    if (!touchUi) viewport.setViewMode(prefs.view);
    setButtonLabel('display-button', display.name);
    byId('display-button').title = t('toolbar.displayTitle');
    refreshBadges();
    refreshTouchMode();
    refreshSound();
    overlay.resetWeakNetworkDetector();
    overlay.refreshHud();
    if (
      previousSession?.id &&
      live.session === previousSession &&
      previousSession.pc?.connectionState === 'connected' &&
      !hostUpdate.updating &&
      previousCodec === prefs.codec &&
      !(prefs.audio && !previousSession.audio)
    ) {
      try {
        while (previousSession.switching) {
          await previousSession.switching;
          if (!isSelectionCurrent(generation) || live.session !== previousSession) return;
        }
        const profile = streamProfile(prefs);
        const switchRequest = hostRequest('/api/sessions/' + encodeURIComponent(previousSession.id) + '/display', 'POST', {
          displayId: display.id,
          fps: profile.fps,
          maxBitrateMbps: profile.maxBitrateMbps,
          updateBitrate: true,
          showCursor: touchUi && prefs.touch === 'touch',
        });
        previousSession.switching = switchRequest.catch(() => {});
        try {
          await switchRequest;
        } finally {
          if (previousSession.switching) previousSession.switching = null;
        }
        if (!isSelectionCurrent(generation) || live.session !== previousSession) return;
        session.claimTab(display.id);
        previousSession.applyAudio?.();
        previousSession.sendRaw?.('request-keyframe');
        return;
      } catch {
        if (!isSelectionCurrent(generation)) return;
      }
    }
    session.stop();
    await session.connect();
  }

  // Handler for the host's 'display-configuration-changed' message.
  function createDisplayConfigHandler(owner) {
    return async () => {
      if (live.session !== owner) return;
      const generation = selectionGeneration;
      try {
        const status = await hostRequest('/api/status');
        if (live.session !== owner || !isSelectionCurrent(generation)) return;
        host = status;
        const next = display ? status.displays.find((item) => item.id === display.id) : null;
        if (next) {
          await selectDisplay(next, false, beginSelection(), false);
        } else {
          const fallback = status.displays.find((item) => item.primary) || status.displays[0];
          if (fallback) {
            history.replaceState(null, '', '/display/' + encodeURIComponent(fallback.id));
            await selectDisplay(fallback, false, beginSelection(), false);
          } else {
            panels?.closePanel();
            session.stop();
            display = null;
            syncHostCursorBaked();
            prefs = null;
            session.setSuppressAutoReconnect(true);
            overlay.showConnection(t('conn.noDisplay'), true);
            byId('add-virtual-button').hidden = status.virtualDisplays === false;
          }
        }
      } catch (error) {
        if (live.session === owner && isSelectionCurrent(generation)) {
          overlay.showConnection(t('conn.failed'), true, { context: 'Display refresh', error: error.message || String(error) });
        }
      }
    };
  }

  overlay = createOverlay({
    getHost,
    getPrefs,
    getPanels: () => panels,
    getTransfer: () => transfer,
    getSession,
    getConnStates: () => ({ ice: live.iceState, conn: live.connState }),
    getRtcSummary: () => live.rtcSummary,
    refreshRtcSummary: () => sampleRtcStats(),
    rememberRtcStats,
    clearConnectOverlay: () => session.clearConnectOverlay(),
    reveal,
    load,
  });
  session = createSessionController({
    touchUi,
    getHost,
    getDisplay,
    getPrefs,
    refreshSound,
    scheduleHide,
    onFirstFrame: bar.noteFirstFrame,
    onDisplayChange: createDisplayConfigHandler,
    getInput: () => input,
    getTransfer: () => transfer,
    overlay,
  });

  byId('reveal-handle').onclick = () => reveal();
  byId('take-over-button').onclick = () => session.connect(true);
  byId('keep-direction-button').onclick = () => overlay.showConnection(t('conn.kept'), true);
  byId('reconnect-button').onclick = load;
  byId('h264-fallback-button').onclick = () => {
    if (hostUpdate.updating || !display || !prefs) return;
    session.resetStartupRecovery();
    session.resetHevcFallback();
    prefs.codec = 'H264';
    prefs.dataSaver = true;
    prefs.fps = streamProfile(prefs).fps;
    save();
    refreshBadges();
    session.connect();
  };
  byId('add-virtual-button').onclick = async () => {
    const button = byId('add-virtual-button');
    button.disabled = true;
    const generation = beginSelection();
    try {
      const created = await hostRequest('/api/displays', 'POST', matchTargetFor(host?.platform));
      await selectDisplay(created, true, generation);
    } catch (error) {
      if (!isSelectionCurrent(generation)) return;
      if (error.code === 'vdd-not-installed') overlay.showConnection(error.message, true);
      else overlay.showConnection(t('conn.failed'), true, { context: 'Add virtual display', error: error.message || String(error) });
      button.hidden = false;
    } finally {
      button.disabled = false;
    }
  };
  attachToolbarAutoHide({ toolbar, panel, stage, visibility: bar });

  const viewport = touchUi
    ? createTouchViewport(stage, video)
    : createDesktopViewport(stage, video, byId('scroll-extent'), () => (
      display && display.width > 0 ? display.pixelWidth / display.width : devicePixelRatio
    ));
  transfer = createTransferHub({
    stage,
    viewport,
    getSession,
    getDisplay,
    getHostName: () => host?.name || 'host',
  });
  input = createInputController({
    viewport,
    touchUi,
    stage,
    pointerEl: byId('touch-pointer'),
    textSink: byId('text-sink'),
    touchMode: () => prefs?.touch || 'trackpad',
    getHost,
    deliver: (message) => live.session?.sendInput(message) ?? false,
    dropPending: () => live.session?.sendInput.cancelPending?.(),
    beforePaste: transfer.syncBeforePaste,
    onRemoteCopy: transfer.noteRemoteCopy,
  });
  panels = installPopovers({
    panel,
    toolbar,
    stage,
    viewport,
    touchUi,
    phoneUi,
    input,
    getHost,
    setHost: (next) => {
      host = next;
    },
    getDisplay,
    setDisplay,
    getPrefs,
    getSession,
    save,
    streamProfile,
    normalizeCodecName,
    selectDisplay,
    beginSelection,
    getSelectionGeneration,
    isSelectionCurrent,
    connect: () => session.connect(),
    load,
    refreshBadges,
    refreshHud: overlay.refreshHud,
    scheduleHide,
    clearHideTimer: bar.clearHideTimer,
    onHostUpdate: overlay.receiveHostUpdate,
    onCodecChange: session.resetHevcFallback,
    showToast: (message, ms) => transfer.showToast(message, ms),
  });
  const { refreshTouchMode } = installTouchControls({
    touchUi,
    viewport,
    input,
    getHost,
    getPrefs,
    save,
    closePanel: panels.closePanel,
  });

  window.addEventListener('popstate', load);
  window.addEventListener('pagehide', () => {
    beginSelection();
    session.retireOnPageHide();
  });
  window.addEventListener('pageshow', (event) => {
    if (event.persisted) load();
  });
  onLanguageChange(() => {
    if (display) {
      setButtonLabel('display-button', display.name);
      byId('display-button').title = t('toolbar.displayTitle');
    }
    refreshBadges();
    if (prefs) refreshSound();
    bar.refreshPin();
    fullscreen.refreshLabel();
    if (panel.open) panels.closePanel();
  });
  load();
}
