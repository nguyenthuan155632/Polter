// The control bar: full screen button, pinning, and hiding behind the reveal handle.
import { byId, setButtonLabel } from '../core/dom.js';
import { PINNED_BAR_KEY } from '../core/storage-keys.js';
import { t } from '../i18n/translate.js';

/** The bar hides after this long without use. */
const HIDE_DELAY_MS = 2400;
/** After the first frame the bar stays visible for this long. */
export const FIRST_REVEAL_MS = 2800;

/**
 * Wires the full screen button. The button is hidden where it would not work: without the
 * Fullscreen API, in macOS standalone app windows, and while the OS window is already full screen.
 */
export function attachFullscreenButton({ refreshBadges }) {
  const button = byId('fullscreen-button');
  const isMacClient = /Mac/i.test(navigator.platform || navigator.userAgent) && !/iPhone|iPad|iPod/i.test(navigator.userAgent);
  const isMacStandalone = () =>
    isMacClient &&
    window.matchMedia('(display-mode: standalone), (display-mode: minimal-ui), (display-mode: window-controls-overlay)').matches;
  const isOsFullscreen = () =>
    !document.fullscreenElement &&
    (window.matchMedia('(display-mode: fullscreen)').matches ||
      (window.innerWidth >= screen.width - 2 && window.innerHeight >= screen.availHeight - 2));
  const sync = () => {
    const active = Boolean(document.fullscreenElement);
    const hide = !document.fullscreenEnabled || isMacStandalone() || (!active && isOsFullscreen());
    setButtonLabel('fullscreen-button', active ? t('toolbar.exitFullscreen') : t('toolbar.fullscreen'));
    button.dataset.fullscreen = String(active);
    button.hidden = hide;
    const previous = button.previousElementSibling;
    if (previous?.classList.contains('bar-divider')) previous.hidden = hide;
  };
  document.addEventListener('fullscreenchange', () => {
    const active = Boolean(document.fullscreenElement);
    sync();
    refreshBadges();
    if (active) navigator.keyboard?.lock?.(['Escape']).catch(() => {});
    else navigator.keyboard?.unlock?.();
  });
  window.addEventListener('resize', () => {
    sync();
    refreshBadges();
  });
  sync();
  button.onclick = async () => {
    if (document.fullscreenElement) await document.exitFullscreen();
    else if (!isMacStandalone() && !isOsFullscreen()) await byId('app-shell').requestFullscreen();
    byId('remote-stage').focus({ preventScroll: true });
  };

  return {
    refreshLabel() {
      const active = Boolean(document.fullscreenElement);
      setButtonLabel('fullscreen-button', active ? t('toolbar.exitFullscreen') : t('toolbar.fullscreen'));
    },
  };
}

/**
 * Hiding of the control bar. It never hides before the first frame, while pinned, while a
 * popover or the connection screen is open, or while it has focus.
 */
export function createToolbarVisibility({ toolbar, panel }) {
  let hideTimer;
  let hasPlayedFirstFrame = false;
  let initialHideUntil = 0;
  let pinned = localStorage.getItem(PINNED_BAR_KEY) === '1';

  const mayHide = () => hasPlayedFirstFrame && !pinned && !panel.open && byId('connect-overlay').hidden;

  function refreshPin() {
    const button = byId('pin-button');
    button.setAttribute('aria-pressed', String(pinned));
    button.title = pinned ? t('toolbar.unpinTitle') : t('toolbar.pinTitle');
    if (pinned) {
      clearTimeout(hideTimer);
      toolbar.classList.remove('collapsed');
      byId('reveal-handle').classList.remove('visible');
    } else {
      scheduleHide();
    }
  }

  function reveal(delay = HIDE_DELAY_MS) {
    toolbar.classList.remove('collapsed');
    byId('reveal-handle').classList.remove('visible');
    scheduleHide(delay);
  }

  function collapse() {
    clearTimeout(hideTimer);
    if (!mayHide()) return;
    toolbar.classList.add('collapsed');
    byId('reveal-handle').classList.add('visible');
  }

  function scheduleHide(delay = HIDE_DELAY_MS) {
    clearTimeout(hideTimer);
    if (!mayHide()) return;
    const baseMs = typeof delay === 'number' ? delay : HIDE_DELAY_MS;
    const waitMs = Math.max(baseMs, initialHideUntil - performance.now());
    hideTimer = setTimeout(() => {
      if (pinned || toolbar.matches(':focus-within') || panel.open) return;
      collapse();
    }, waitMs);
  }

  byId('pin-button').onclick = () => {
    pinned = !pinned;
    localStorage.setItem(PINNED_BAR_KEY, pinned ? '1' : '0');
    refreshPin();
  };
  refreshPin();

  return {
    reveal,
    collapse,
    scheduleHide,
    refreshPin,
    clearHideTimer: () => clearTimeout(hideTimer),
    /** The first frame shows the bar for a while; later frames only restart the hide timer. */
    noteFirstFrame() {
      if (!hasPlayedFirstFrame) {
        hasPlayedFirstFrame = true;
        initialHideUntil = performance.now() + FIRST_REVEAL_MS;
        reveal(FIRST_REVEAL_MS);
      } else {
        scheduleHide();
      }
    },
  };
}

/** Hover, Escape and stage clicks hide or keep the bar. */
export function attachToolbarAutoHide({ toolbar, panel, stage, visibility }) {
  toolbar.onpointerenter = () => visibility.clearHideTimer();
  toolbar.onpointerleave = () => visibility.scheduleHide();
  toolbar.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !panel.open) {
      event.preventDefault();
      stage.focus({ preventScroll: true });
      visibility.collapse();
    }
  });
  stage.addEventListener('pointerdown', () => {
    if (!toolbar.classList.contains('collapsed') && !panel.open) visibility.collapse();
  });
}
