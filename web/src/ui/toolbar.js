// The control bar: full screen button, pinning, and hiding behind the reveal handle.
import { byId, setButtonLabel } from '../core/dom.js';
import { PINNED_BAR_KEY } from '../core/storage-keys.js';
import { t } from '../i18n/translate.js';

/** The bar hides after this long without use. */
const IDLE_HIDE_MS = 2400;
/** After the first frame the bar stays visible for this long. */
const FIRST_REVEAL_MS = 2800;

const displayModeQuery = (...modes) => modes.map((mode) => `(display-mode: ${mode})`).join(', ');
const APP_WINDOW_QUERY = displayModeQuery('standalone', 'minimal-ui', 'window-controls-overlay');
/** The window counts as filling the screen when it is within this many pixels of its size. */
const SCREEN_SLACK_PX = 2;

const agent = () => navigator.userAgent;
const onMacDesktop = () => /Mac/i.test(navigator.platform || agent()) && !/iPhone|iPad|iPod/i.test(agent());
const inPageFullscreen = () => Boolean(document.fullscreenElement);
// The OS already shows the window full screen (green button, F11, installed app).
const windowFillsScreen = () =>
  window.matchMedia(displayModeQuery('fullscreen')).matches ||
  (window.innerWidth >= screen.width - SCREEN_SLACK_PX && window.innerHeight >= screen.availHeight - SCREEN_SLACK_PX);

/**
 * Wires the full screen button. The button is hidden where it would not work: without the
 * Fullscreen API, in macOS standalone app windows, and while the OS window is already full screen.
 */
export function attachFullscreenButton({ refreshBadges }) {
  const button = byId('fullscreen-button');
  const macDesktop = onMacDesktop();
  const inMacAppWindow = () => macDesktop && window.matchMedia(APP_WINDOW_QUERY).matches;

  const refreshLabel = () => {
    setButtonLabel('fullscreen-button', t(inPageFullscreen() ? 'bar.leaveFullscreen' : 'bar.fullscreen'));
  };

  function refreshButton() {
    const entered = inPageFullscreen();
    const useless = !document.fullscreenEnabled || inMacAppWindow() || (!entered && windowFillsScreen());
    refreshLabel();
    button.dataset.fullscreen = String(entered);
    button.hidden = useless;
    const divider = button.previousElementSibling;
    if (divider?.classList.contains('dock-sep')) divider.hidden = useless;
  }

  // Full screen pages may keep Escape for the remote side.
  function claimEscapeKey(claim) {
    if (claim) navigator.keyboard?.lock?.(['Escape']).catch(() => {});
    else navigator.keyboard?.unlock?.();
  }

  document.addEventListener('fullscreenchange', () => {
    refreshButton();
    refreshBadges();
    claimEscapeKey(inPageFullscreen());
  });
  window.addEventListener('resize', () => {
    refreshButton();
    refreshBadges();
  });
  refreshButton();

  button.onclick = async () => {
    if (inPageFullscreen()) await document.exitFullscreen();
    else if (!(inMacAppWindow() || windowFillsScreen())) await byId('app-shell').requestFullscreen();
    byId('remote-stage').focus({ preventScroll: true });
  };

  return { refreshLabel };
}

/**
 * Hiding of the control bar. It never hides before the first frame, while pinned, while a
 * popover or the connection screen is open, or while it has focus.
 */
export function createToolbarVisibility({ toolbar, panel }) {
  const handle = () => byId('reveal-handle');
  const pinButton = byId('pin-button');
  let pinned = localStorage.getItem(PINNED_BAR_KEY) === '1';
  let idleTimer = null;
  let sawFirstFrame = false;
  let keepShownUntil = 0;

  const stopIdleTimer = () => clearTimeout(idleTimer);
  const hidingAllowed = () => sawFirstFrame && !pinned && !panel.open && byId('connect-overlay').hidden;

  function setCollapsed(collapsed) {
    toolbar.classList.toggle('collapsed', collapsed);
    handle().classList.toggle('visible', collapsed);
  }

  function collapse() {
    stopIdleTimer();
    if (hidingAllowed()) setCollapsed(true);
  }

  // Collapses the bar once it has been idle for `delay` (and the first reveal is over).
  function hideLater(delay) {
    stopIdleTimer();
    if (!hidingAllowed()) return;
    const idleMs = typeof delay === 'number' ? delay : IDLE_HIDE_MS;
    idleTimer = setTimeout(() => {
      const inUse = pinned || toolbar.matches(':focus-within') || panel.open;
      if (!inUse) collapse();
    }, Math.max(idleMs, keepShownUntil - performance.now()));
  }

  function reveal(delay = IDLE_HIDE_MS) {
    setCollapsed(false);
    hideLater(delay);
  }

  function refreshPin() {
    pinButton.setAttribute('aria-pressed', String(pinned));
    pinButton.title = t(pinned ? 'bar.unpinHint' : 'bar.pinHint');
    if (!pinned) {
      hideLater();
      return;
    }
    stopIdleTimer();
    setCollapsed(false);
  }

  pinButton.onclick = () => {
    pinned = !pinned;
    localStorage.setItem(PINNED_BAR_KEY, pinned ? '1' : '0');
    refreshPin();
  };
  refreshPin();

  /** The first frame shows the bar for a while; later frames only restart the hide timer. */
  function noteFirstFrame() {
    if (sawFirstFrame) {
      hideLater();
      return;
    }
    sawFirstFrame = true;
    keepShownUntil = performance.now() + FIRST_REVEAL_MS;
    reveal(FIRST_REVEAL_MS);
  }

  return { reveal, collapse, scheduleHide: hideLater, refreshPin, clearHideTimer: stopIdleTimer, noteFirstFrame };
}

/** Hover, Escape and stage clicks hide or keep the bar. */
export function attachToolbarAutoHide({ toolbar, panel, stage, visibility }) {
  toolbar.onpointerenter = () => visibility.clearHideTimer();
  toolbar.onpointerleave = () => visibility.scheduleHide();
  toolbar.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || panel.open) return;
    event.preventDefault();
    stage.focus({ preventScroll: true });
    visibility.collapse();
  });
  stage.addEventListener('pointerdown', () => {
    const shown = !toolbar.classList.contains('collapsed');
    if (shown && !panel.open) visibility.collapse();
  });
}
