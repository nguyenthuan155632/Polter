// Controls for touch screens: the on-screen mouse with its switch, the keyboard button and
// the window switcher in the bottom right corner, and the keyboard with its special-key strip.
import { byId } from '../../core/dom.js';
import { mountKeyStrip } from './key-strip.js';
import { mountMousePad } from './mouse-pad.js';
import { mountWindowStack } from './window-stack.js';

class TouchControls {
  pad = byId('mouse-pad');
  padKeyboard = byId('pad-keyboard-button');
  pointerSwitch = byId('mouse-button');
  strip = byId('key-strip');

  constructor({ touchUi, input, getPrefs, save, closePanel, windowStack }) {
    Object.assign(this, { touchUi, input, getPrefs, save, closePanel, windowStack });
  }

  /** The keyboard button and, on hosts that share windows, the window switcher. */
  #showSideButtons(shown) {
    if (this.padKeyboard) this.padKeyboard.hidden = !shown;
    this.windowStack?.refresh(shown);
  }

  /**
   * While the keyboard is put away, the keyboard and window buttons show, and the mouse pad
   * shows in trackpad mode unless it was turned off. Direct mode has no pointer to click
   * with, so no pad either.
   */
  refresh() {
    if (!this.touchUi) {
      this.pad.hidden = true;
      this.#showSideButtons(false);
      return;
    }
    const settings = this.getPrefs();
    if (!settings) return;
    const trackpad = settings.touch !== 'direct';
    const padWanted = settings.pad !== false;
    const keyboardAway = this.strip.hidden;
    this.pad.hidden = !(trackpad && padWanted && keyboardAway);
    this.#showSideButtons(keyboardAway);
    this.pointerSwitch.setAttribute('aria-pressed', String(trackpad && padWanted));
    if (trackpad) this.input.showPointer();
    else this.input.syncPointer();
  }

  /** The mouse switch: shows or hides the mouse pad; from direct mode it brings the pointer back. */
  flipMousePad() {
    const settings = this.getPrefs();
    if (!settings) return;
    const shown = settings.touch !== 'direct' && settings.pad !== false;
    settings.touch = 'trackpad';
    settings.pad = !shown;
    this.save();
    this.refresh();
  }

  toggleKeyboard() {
    this.closePanel();
    const { input } = this;
    if (input.isTextInputOpen()) input.closeTextInput();
    else input.openTextInput();
  }
}

export function installTouchControls(deps) {
  const windowStack = deps.touchUi && deps.selectWindow
    ? mountWindowStack({
        getHost: deps.getHost,
        getWindow: deps.getWindow,
        getDisplay: deps.getDisplay,
        selectWindow: deps.selectWindow,
        selectDisplay: deps.selectDisplay,
        input: deps.input,
        stage: deps.stage,
      })
    : null;
  const controls = new TouchControls({ ...deps, windowStack });
  const refreshTouchMode = () => controls.refresh();
  controls.pointerSwitch.onclick = () => controls.flipMousePad();
  byId('keyboard-button').onclick = () => {
    windowStack?.close();
    controls.toggleKeyboard();
  };
  if (controls.padKeyboard) {
    controls.padKeyboard.onclick = (event) => {
      event.stopPropagation();
      controls.toggleKeyboard();
    };
  }
  mountMousePad(deps.input);
  mountKeyStrip({ ...deps, onHidden: refreshTouchMode });
  return { refreshTouchMode };
}
