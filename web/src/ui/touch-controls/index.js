// Controls for touch screens: the trackpad/direct switch, the on-screen mouse and the
// keyboard with its special-key strip.
import { byId } from '../../core/dom.js';
import { mountKeyStrip } from './key-strip.js';
import { mountMousePad } from './mouse-pad.js';

class TouchControls {
  pad = byId('mouse-pad');
  padKeyboard = byId('pad-keyboard-button');
  pointerSwitch = byId('mouse-button');
  strip = byId('key-strip');

  constructor({ touchUi, input, getPrefs, save, closePanel }) {
    Object.assign(this, { touchUi, input, getPrefs, save, closePanel });
  }

  #showPad(shown) {
    this.pad.hidden = !shown;
    if (this.padKeyboard) this.padKeyboard.hidden = !shown;
  }

  /** Trackpad mode shows the mouse pad while the keyboard is put away; direct mode hides it. */
  refresh() {
    if (!this.touchUi) {
      this.#showPad(false);
      return;
    }
    const settings = this.getPrefs();
    if (settings) this.#usePointerMode(settings.touch !== 'direct');
  }

  #usePointerMode(trackpad) {
    this.#showPad(trackpad && this.strip.hidden);
    this.pointerSwitch.setAttribute('aria-pressed', String(trackpad));
    if (trackpad) this.input.showPointer();
    else this.input.syncPointer();
  }

  flipPointerMode() {
    const settings = this.getPrefs();
    if (!settings) return;
    const wasTrackpad = settings.touch !== 'direct';
    settings.touch = wasTrackpad ? 'direct' : 'trackpad';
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
  const controls = new TouchControls(deps);
  const refreshTouchMode = () => controls.refresh();
  controls.pointerSwitch.onclick = () => controls.flipPointerMode();
  byId('keyboard-button').onclick = () => controls.toggleKeyboard();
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
