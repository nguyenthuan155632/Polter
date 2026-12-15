// The single popover dialog shared by the control bar buttons.
import { byId } from '../../core/dom.js';

/**
 * Wraps the popover <dialog>. `slots` holds per-popover state that is cleared whenever the
 * popover closes or is reused: disposeModes (detaches the mode controls), syncDataSaver and
 * syncDisplay (refresh an open stream or display popover), and statTimer.
 */
export function createPopover({ panel, toolbar, stage, input, canOpen, scheduleHide, clearHideTimer }) {
  const content = byId('popover-body');
  let activeTrigger = null;
  const slots = {
    disposeModes: () => {},
    syncDataSaver: null,
    syncDisplay: null,
    statTimer: null,
  };

  function close() {
    if (!panel.open) return;
    slots.disposeModes();
    panel.close();
  }

  /**
   * Opens the popover for `trigger`, or closes it when it is already open for that trigger.
   * Answers true when the caller should fill the (emptied) content.
   */
  function open(title, trigger) {
    if (!canOpen()) return false;
    if (panel.open && activeTrigger === trigger) {
      close();
      return false;
    }
    if (activeTrigger) activeTrigger.setAttribute('aria-expanded', 'false');
    clearInterval(slots.statTimer);
    input.releaseAll();
    slots.disposeModes();
    slots.syncDataSaver = null;
    slots.syncDisplay = null;
    content.replaceChildren();
    panel.setAttribute('aria-label', title);
    activeTrigger = trigger || null;
    if (activeTrigger) activeTrigger.setAttribute('aria-expanded', 'true');
    if (!panel.open) panel.show();
    clearHideTimer();
    return true;
  }

  panel.addEventListener('close', () => {
    if (panel.open) return;
    slots.disposeModes();
    slots.syncDataSaver = null;
    slots.syncDisplay = null;
    clearInterval(slots.statTimer);
    if (activeTrigger) {
      activeTrigger.setAttribute('aria-expanded', 'false');
      activeTrigger = null;
    }
    stage.focus({ preventScroll: true });
    scheduleHide();
  });
  document.addEventListener('pointerdown', (event) => {
    if (!panel.open) return;
    if (panel.contains(event.target) || toolbar.contains(event.target)) return;
    close();
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && panel.open) {
      event.preventDefault();
      close();
    }
  });

  return {
    panel,
    content,
    slots,
    open,
    close,
    isOpen: () => panel.open,
    trigger: () => activeTrigger,
  };
}
