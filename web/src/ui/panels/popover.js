// The single popover dialog shared by the control bar buttons.
import { byId } from '../../core/dom.js';

export class Popover {
  /** The element a control bar button fills after a successful open(). */
  body = byId('popover-body');
  #dialog;
  #deps;
  #trigger = null;
  #retirers = [];

  /**
   * `panel` is the <dialog>. canOpen() gates every opening; the other callbacks let the
   * control bar and the input layer know that the popover took or gave back the focus.
   */
  constructor({ panel, toolbar, stage, input, canOpen, scheduleHide, clearHideTimer }) {
    this.#dialog = panel;
    this.#deps = { toolbar, stage, input, canOpen, scheduleHide, clearHideTimer };
    panel.addEventListener('close', () => this.#closed());
    document.addEventListener('pointerdown', ({ target }) => {
      const inside = panel.contains(target) || toolbar.contains(target);
      if (panel.open && !inside) this.close();
    });
    document.addEventListener('keydown', (event) => {
      if (event.key !== 'Escape' || !panel.open) return;
      event.preventDefault();
      this.close();
    });
  }

  get isOpen() {
    return this.#dialog.open;
  }

  /** True while the popover is open for the button `trigger`. */
  isShowing(trigger) {
    return this.#dialog.open && this.#trigger === trigger;
  }

  /**
   * Registers work to undo when the content shown now goes away, be it because the popover
   * closes or because another button reuses it. Each callback runs once.
   */
  untilRetired(undo) {
    this.#retirers.push(undo);
  }

  #retire() {
    const due = this.#retirers;
    this.#retirers = [];
    for (const undo of due) undo();
  }

  #mark(expanded) {
    this.#trigger?.setAttribute('aria-expanded', String(expanded));
  }

  /**
   * Opens the popover for `trigger`, or closes it when it is already open for that trigger.
   * Answers true when the caller should fill the (emptied) body.
   */
  open(title, trigger) {
    const { canOpen, input, clearHideTimer } = this.#deps;
    if (!canOpen()) return false;
    if (this.isShowing(trigger)) {
      this.close();
      return false;
    }
    this.#mark(false);
    this.#retire();
    input.releaseAll();
    this.body.replaceChildren();
    this.#dialog.setAttribute('aria-label', title);
    this.#trigger = trigger || null;
    this.#mark(true);
    if (!this.#dialog.open) this.#dialog.show();
    clearHideTimer();
    return true;
  }

  close = () => {
    if (!this.#dialog.open) return;
    this.#retire();
    this.#dialog.close();
  };

  // The dialog reports its closing a moment later; by then it may have been opened again.
  #closed() {
    if (this.#dialog.open) return;
    this.#retire();
    this.#mark(false);
    this.#trigger = null;
    this.#deps.stage.focus({ preventScroll: true });
    this.#deps.scheduleHide();
  }
}
