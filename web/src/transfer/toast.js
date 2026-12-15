// The single notice toast in the bottom corner, with an optional action button.
import { byId } from '../core/dom.js';

/** Length of the toast's fade-out transition. */
const HIDE_TRANSITION_MS = 230;

export function createToast() {
  let autoHideTimer = null;
  let hideTimer = null;

  function hide() {
    clearTimeout(autoHideTimer);
    clearTimeout(hideTimer);
    const toast = byId('toast');
    if (toast.hidden) return;
    toast.classList.remove('visible');
    hideTimer = setTimeout(() => {
      toast.hidden = true;
      byId('toast-action').hidden = true;
      byId('toast-action').onclick = null;
    }, HIDE_TRANSITION_MS);
  }

  /** Shows `text`; options: actionLabel + onAction for a button, autoHideMs to hide later. */
  function show(text, { actionLabel, onAction, autoHideMs } = {}) {
    clearTimeout(autoHideTimer);
    clearTimeout(hideTimer);
    byId('toast-text').textContent = text;
    const action = byId('toast-action');
    if (actionLabel && onAction) {
      action.textContent = actionLabel;
      action.hidden = false;
      action.onclick = () => {
        onAction();
      };
    } else {
      action.hidden = true;
      action.onclick = null;
    }
    const toast = byId('toast');
    if (toast.hidden) {
      toast.hidden = false;
      void toast.offsetWidth;
    }
    toast.classList.add('visible');
    if (autoHideMs) {
      autoHideTimer = setTimeout(hide, autoHideMs);
    }
  }

  byId('toast-close').onclick = () => hide();

  return {
    show,
    hide,
    /** True while a toast with an action button is on screen. */
    hasAction: () => !byId('toast').hidden && !byId('toast-action').hidden,
  };
}
