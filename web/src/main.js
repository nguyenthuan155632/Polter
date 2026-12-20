// Polter web viewer: builds the parts of the page and connects them to each other.
import { createAudioToggle } from './app/audio-toggle.js';
import { detectDevice } from './app/device.js';
import { createDisplayPicker } from './app/display-picker.js';
import { onShellComputers, showShellComputers, startNativeShell } from './app/native-shell.js';
import { startNativeVideo } from './app/native-video.js';
import { createPrivacyScreen } from './app/privacy-screen.js';
import { createWakeLock } from './app/wake-lock.js';
import { createToolbarLabels } from './app/toolbar-labels.js';
import { createView } from './app/view.js';
import { sameChoice, storeWindowRoom, storeWindowText, takesInput } from './app/window-share.js';
import { byId } from './core/dom.js';
import { hostRequest } from './core/http.js';
import { actualSizeRatio, createDesktopViewport } from './display/desktop-viewport.js';
import { createLimitKeeper, wantedLimit } from './display/stage-limit.js';
import { lowerFrameRate, measureViewerRefreshRate } from './display/refresh-rate.js';
import { createTouchViewport } from './display/touch-viewport.js';
import { onLanguageChange, startLanguageTracking, t } from './i18n/translate.js';
import { createInputController } from './input/controller.js';
import { createTransferHub } from './transfer/index.js';
import { attachPhotoPicker, createPhotoSender } from './transfer/photo-send.js';
import { desktopLimit, normalizeCodecName, touchLimit } from './transport/local-offer.js';
import { rememberRtcStats, sampleRtcStats } from './transport/rtc-stats.js';
import { createSessionController } from './transport/session.js';
import { live } from './transport/session-store.js';
import { createOverlay } from './ui/overlay.js';
import { installPopovers } from './ui/panels/index.js';
import { attachFullscreenButton, attachToolbarAutoHide, createToolbarVisibility } from './ui/toolbar.js';
import { mountTabStrip } from './ui/tab-strip.js';
import { installTouchControls } from './ui/touch-controls/index.js';

startLanguageTracking();
document.body.classList.add('viewer');
byId('app-shell').hidden = false;
const device = detectDevice();
const { touchUi, phoneUi } = device;
document.body.classList.toggle('touch-layout', touchUi);

const video = byId('remote-video');
const stage = byId('remote-stage');
const toolbar = byId('control-bar');
const panel = byId('popover');

const view = createView(stage, device);
const labels = createToolbarLabels(view, device);
// Parts refer to each other in circles (the overlay starts a reload, a reload reports through
// the overlay), so each is registered here when built and looked up when first needed.
const parts = {};
const picker = createDisplayPicker({ view, device, labels, parts });

const viewed = (field) => () => view[field];
const part = (name) => () => parts[name];
const liveSession = () => live.session;

// A screen faster than the assumed 60 Hz allows a higher frame rate: take it, and tell a
// session that is already running.
function adoptMeasuredRate() {
  const { display, prefs } = view;
  if (!display || !prefs || prefs.dataSaver) return;
  const { fps } = view.profile(prefs);
  if (!(fps > prefs.fps)) return;
  prefs.fps = fps;
  labels.badges();
  const link = live.session;
  if (!link?.id || link.pc?.connectionState !== 'connected') return;
  hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/stream`, 'POST', {
    fps,
    updateBitrate: true,
    maxBitrateMbps: null,
  }).catch(() => {});
}
parts.screenHzKnown = measureViewerRefreshRate().then((hz) => {
  view.screenHz = hz;
  adoptMeasuredRate();
  return hz;
});

// The decoder of this touch device fell behind: one frame rate lower in the running session,
// for the rest of the page's life (never back up, so it cannot swing). The saved Best choice
// stays; desktop viewers and Data Saver are left alone.
function stepDownFrameRate(link) {
  const { prefs } = view;
  if (!touchUi || !prefs || prefs.dataSaver || !link?.id) return;
  const fps = lowerFrameRate(prefs.fps);
  if (!fps) return;
  view.fpsCeiling = fps;
  prefs.fps = fps;
  labels.badges();
  hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/stream`, 'POST', { fps }).catch(() => {});
}

// A desktop viewer showing a whole display fitted to the stage asks for a picture no larger
// than the stage; see stage-limit.js.
const limitKeeper = touchUi ? null : createLimitKeeper({
  read() {
    const full = desktopLimit();
    const limit = wantedLimit({
      touchUi,
      windowShared: Boolean(view.window),
      mode: parts.viewport?.viewMode,
      stage: { width: stage.clientWidth, height: stage.clientHeight },
      density: window.devicePixelRatio,
      full,
    });
    return limit && { limit, source: view.window ? null : view.display, full };
  },
  send(limit) {
    const link = live.session;
    if (!link?.id) return Promise.reject(new Error('no session'));
    return hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/stream`, 'POST', limit);
  },
});

parts.sound = createAudioToggle({ video, getPrefs: viewed('prefs'), save: view.save, getHost: viewed('host') });
const fullscreen = attachFullscreenButton({ refreshBadges: labels.badges });
const bar = createToolbarVisibility({ toolbar, panel });

function cancelConnectNotice() {
  parts.transport.cancelNotice();
}
const linkStates = () => ({ ice: live.iceState, conn: live.connState });

const overlay = createOverlay({
  getHost: viewed('host'),
  getPrefs: viewed('prefs'),
  getPanels: part('panels'),
  getTransfer: part('transfer'),
  getSession: liveSession,
  getConnStates: linkStates,
  getRtcSummary: () => live.rtcSummary,
  refreshRtcSummary: () => sampleRtcStats(),
  rememberRtcStats,
  clearConnectOverlay: cancelConnectNotice,
  reveal: bar.reveal,
  load: picker.load,
});
parts.overlay = overlay;

// Hiding the host's screen follows each display's preference into every new session.
const privacy = createPrivacyScreen({
  getHost: viewed('host'),
  getPrefs: viewed('prefs'),
  getSession: liveSession,
  save: view.save,
  showToast: (message) => parts.transfer?.showToast(message),
});

// The screen stays awake while a session shows.
const wakeLock = createWakeLock({ hasSession: () => Boolean(live.session) });
// Inside the Android app: a live session is kept running in the background.
startNativeShell({ hasSession: () => Boolean(live.session) });
// The way back to the app's list of computers, where the app keeps one.
const computersButton = byId('computers-button');
if (computersButton) {
  onShellComputers((listed) => (computersButton.hidden = !listed));
  computersButton.onclick = showShellComputers;
}

const transport = createSessionController({
  touchUi,
  getHost: viewed('host'),
  getDisplay: viewed('display'),
  getPrefs: viewed('prefs'),
  refreshSound: parts.sound.refresh,
  scheduleHide: bar.scheduleHide,
  onFirstFrame: bar.noteFirstFrame,
  // The tab strip hears of its terminal's tabs, and looks again after each window change.
  onWindowChange: (link) => {
    const follow = picker.followWindow(link);
    return (message) => {
      if (message.state === 'tabs') {
        if (live.session === link) parts.tabStrip?.receive(message);
        return;
      }
      follow(message);
      parts.tabStrip?.refresh();
    };
  },
  getWindowFields: view.windowFields,
  onWindowAnswer: picker.adoptWindowAnswer,
  onWindowGone: picker.windowGone,
  onDecoderBehind: stepDownFrameRate,
  onSessionStart: (id) => {
    limitKeeper?.start(desktopLimit());
    privacy.sessionStarted(id);
    wakeLock.sync();
  },
  getInput: part('input'),
  getTransfer: part('transfer'),
  overlay,
});
parts.transport = transport;

const clicks = {
  'reveal-handle': () => bar.reveal(),
  'take-over-button': () => transport.connect(true),
  'keep-direction-button': () => overlay.showConnection(t('start.kept'), true),
  'reconnect-button': picker.load,
  'h264-fallback-button': picker.useLighterStream,
  'add-virtual-button': picker.addVirtualDisplay,
};
for (const [id, run] of Object.entries(clicks)) byId(id).onclick = run;
attachToolbarAutoHide({ toolbar, panel, stage, visibility: bar });

// CSS pixels per video pixel at actual size: one host point per CSS pixel, from the size in
// points of the display or shared window, so a stream sent smaller keeps its size on screen.
function actualRatio(videoWidth, videoHeight) {
  const { display } = view;
  return actualSizeRatio({
    shown: view.window ?? display,
    pixelsPerPoint: display && display.width > 0 ? display.pixelWidth / display.width : devicePixelRatio,
    videoWidth,
    videoHeight,
  });
}
const viewport = touchUi
  ? createTouchViewport(stage, video)
  : createDesktopViewport(stage, video, byId('scroll-extent'), actualRatio, () => limitKeeper?.poke());
parts.viewport = viewport;
// Inside the Android app the picture may be drawn by the app, under the page, at this place.
startNativeVideo({ getFrame: () => viewport.frame });
if (touchUi) {
  view.closedStage = () => viewport.closedStage();
}

function hostName() {
  return view.host?.name || 'host';
}
const transfer = createTransferHub({
  stage,
  viewport,
  getSession: liveSession,
  getDisplay: viewed('display'),
  getWindow: viewed('window'),
  getHostName: hostName,
  getHost: viewed('host'),
});
parts.transfer = transfer;

const input = createInputController({
  viewport,
  touchUi,
  stage,
  pointerEl: byId('touch-pointer'),
  textSink: byId('text-sink'),
  touchMode: () => view.prefs?.touch || 'trackpad',
  getHost: viewed('host'),
  // A window shared view only takes no input: none is sent for it.
  deliver: (message) => (takesInput(view.window) ? live.session?.sendInput(message) ?? false : false),
  dropPending: () => live.session?.sendInput.cancelPending?.(),
  beforePaste: transfer.syncBeforePaste,
  onRemoteCopy: transfer.noteRemoteCopy,
  // A flick switches the tabs of a shared window's app; a whole display has no one app, and
  // neither has the lock screen shown in a window's place.
  tabFlicks: () => Boolean(view.window) && !view.windowLocked,
});
parts.input = input;

function replaceHost(next) {
  view.host = next;
}
function toast(message, ms) {
  transfer.showToast(message, ms);
}
const panels = installPopovers({
  panel,
  toolbar,
  stage,
  viewport,
  touchUi,
  phoneUi,
  input,
  getHost: viewed('host'),
  setHost: replaceHost,
  getDisplay: viewed('display'),
  setDisplay: view.setDisplay,
  getPrefs: viewed('prefs'),
  getSession: liveSession,
  save: view.save,
  streamProfile: view.profile,
  // Data Saver has its own largest picture, and no extra room for a shared window: the
  // running session is told the new limit, and the window is fitted again.
  dataSaverChanged: () => {
    const link = live.session;
    if (!touchUi || !link?.id || !view.display) return;
    const limit = touchLimit(view.display, view.prefs?.dataSaver);
    hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/stream`, 'POST', limit).catch(() => {});
    picker.windowTextChanged();
  },
  getFpsCeiling: () => view.fpsCeiling,
  normalizeCodecName,
  selectDisplay: picker.selectDisplay,
  getWindow: viewed('window'),
  selectWindow: picker.selectWindow,
  pickWindow: picker.pickWindow,
  isPickingWindow: picker.isPickingWindow,
  refreshTouchMode: () => parts.refreshTouchMode?.(),
  getWindowText: () => view.windowText,
  getWindowRoom: () => (view.host?.windowRoom === true ? view.windowRoom : null),
  setWindowRoom: (on) => {
    if (on === view.windowRoom) return;
    view.windowRoom = on;
    storeWindowRoom(on);
    picker.windowTextChanged();
  },
  // Off, and asked of the host again whatever was sent before: the way out of a room the
  // window stayed in.
  bringWindowBack: () => {
    view.windowRoom = false;
    storeWindowRoom(false);
    picker.bringWindowBack();
  },
  setWindowText: (choice) => {
    if (choice === view.windowText) return;
    view.windowText = choice;
    storeWindowText(choice);
    picker.windowTextChanged();
  },
  beginSelection: view.newTicket,
  getSelectionGeneration: view.latestTicket,
  isSelectionCurrent: view.ticketHolds,
  connect: () => transport.connect(),
  load: picker.load,
  refreshBadges: labels.badges,
  refreshHud: overlay.refreshHud,
  scheduleHide: bar.scheduleHide,
  clearHideTimer: bar.clearHideTimer,
  onHostUpdate: overlay.receiveHostUpdate,
  onCodecChange: transport.allowHevcAgain,
  onColourChange: transport.allowColourAgain,
  privacy,
  showToast: toast,
});
parts.panels = panels;

// Photos picked on this phone are saved on the host and their paths typed into what is shown
// now: the same window (under a new id after a tab switch) or the same whole display.
const photos = attachPhotoPicker(createPhotoSender({
  flushTyping: input.flushTyping,
  typeText: input.typeText,
  currentTarget: () => ({ displayId: view.display?.id ?? null, windowId: view.window?.id ?? null }),
  stillShows: ({ displayId, windowId }) =>
    windowId ? sameChoice(view.window, windowId) : !view.window && view.display?.id === displayId,
  inputReady() {
    const link = live.session;
    return document.visibilityState === 'visible' &&
      link?.pc?.connectionState === 'connected' &&
      link.control?.readyState === 'open';
  },
  getPlatform: () => view.host?.platform,
  showToast: toast,
}));
byId('photo-button').onclick = () => photos.open();

// The tabs of a shared terminal window, in the top right corner.
const keyStrip = byId('key-strip');
const tabStrip = mountTabStrip({
  parent: byId('app-shell'),
  getWindow: viewed('window'),
  isLocked: () => Boolean(view.windowLocked),
  keyboardOpen: () => Boolean(keyStrip && !keyStrip.hidden),
  getSession: liveSession,
  showToast: toast,
});
parts.tabStrip = tabStrip;
if (keyStrip) new MutationObserver(tabStrip.refresh).observe(keyStrip, { attributes: true, attributeFilter: ['hidden'] });

const refreshTouchControls = installTouchControls({
  touchUi,
  viewport,
  input,
  getHost: viewed('host'),
  getPrefs: viewed('prefs'),
  save: view.save,
  closePanel: panels.closePanel,
  sendPhoto: () => photos.open(),
  stage,
  getWindow: viewed('window'),
  getDisplay: viewed('display'),
  selectWindow: picker.selectWindow,
  selectDisplay: picker.selectDisplay,
  pickWindow: picker.pickWindow,
  isPickingWindow: picker.isPickingWindow,
  refreshView: picker.refreshView,
}).refreshTouchMode;
// Called whenever what is shown changes: the tab strip follows.
parts.refreshTouchMode = () => {
  refreshTouchControls();
  tabStrip.refresh();
};

window.addEventListener('popstate', picker.load);
window.addEventListener('pagehide', () => {
  view.newTicket();
  transport.leavePage();
});
window.addEventListener('pageshow', (event) => {
  if (event.persisted) picker.load();
});
onLanguageChange(() => {
  labels.displayName();
  labels.badges();
  if (view.prefs) parts.sound.refresh();
  fullscreen.refreshLabel();
  if (panel.open) panels.closePanel();
  tabStrip.refresh();
});
picker.load();
