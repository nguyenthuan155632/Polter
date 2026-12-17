// The single notice toast in the bottom corner, with an optional action button.
import { byId } from '../core/dom.js';

/** Length of the toast's fade-out transition. */
const FADE_OUT_MS = 230;

export class NoticeToast {
  #box = byId('toast');
  #label = byId('toast-text');
  #button = byId('toast-action');
  #expiry = null;
  #fade = null;

  constructor() {
    byId('toast-close').onclick = () => this.dismiss();
  }

  /** True while a toast with an action button is on screen. */
  get offersAction() {
    return !(this.#box.hidden || this.#button.hidden);
  }

  #stopTimers() {
    clearTimeout(this.#expiry);
    clearTimeout(this.#fade);
  }

  #setAction(label, run) {
    const offered = Boolean(label && run);
    if (offered) this.#button.textContent = label;
    this.#button.hidden = !offered;
    this.#button.onclick = offered ? () => void run() : null;
  }

  /** Shows `text`; options: actionLabel + onAction for a button, autoHideMs to hide later. */
  present = (text, { actionLabel, onAction, autoHideMs } = {}) => {
    this.#stopTimers();
    this.#label.textContent = text;
    this.#setAction(actionLabel, onAction);
    if (this.#box.hidden) {
      this.#box.hidden = false;
      // Reading the width starts the fade-in from the hidden state.
      void this.#box.offsetWidth;
    }
    this.#box.classList.add('visible');
    if (autoHideMs) this.#expiry = setTimeout(this.dismiss, autoHideMs);
  };

  /** Fades the toast out; its action button is cleared once the fade has ended. */
  dismiss = () => {
    this.#stopTimers();
    if (this.#box.hidden) return;
    this.#box.classList.remove('visible');
    this.#fade = setTimeout(() => {
      this.#box.hidden = true;
      this.#setAction(null, null);
    }, FADE_OUT_MS);
  };
}
