// Controls for touch screens: the trackpad/direct switch, the on-screen mouse and the
// keyboard with its special-key strip.
import { byId } from '../../core/dom.js';
import { attachKeyStrip } from './key-strip.js';
import { attachMousePad } from './mouse-pad.js';

export function installTouchControls({ touchUi, viewport, input, getHost, getPrefs, save, closePanel }) {
  const mousePad = byId('mouse-pad');
  const padKeyboardButton = byId('pad-keyboard-button');
  const mouseButton = byId('mouse-button');
  const strip = byId('key-strip');

  /** Shows the mouse pad in trackpad mode while the keyboard is closed. */
  function refreshTouchMode() {
    if (!touchUi) {
      mousePad.hidden = true;
      if (padKeyboardButton) padKeyboardButton.hidden = true;
      return;
    }
    const prefs = getPrefs();
    if (!prefs) return;
    const trackpad = prefs.touch !== 'direct';
    const keyboardOpen = !strip.hidden;
    mousePad.hidden = !trackpad || keyboardOpen;
    if (padKeyboardButton) padKeyboardButton.hidden = !trackpad || keyboardOpen;
    mouseButton.setAttribute('aria-pressed', String(trackpad));
    if (trackpad) input.showPointer();
    else input.syncPointer();
  }

  mouseButton.onclick = () => {
    const prefs = getPrefs();
    if (!prefs) return;
    prefs.touch = prefs.touch === 'direct' ? 'trackpad' : 'direct';
    save();
    refreshTouchMode();
  };

  attachMousePad({ input });
  attachKeyStrip({ touchUi, viewport, input, getHost, refreshTouchMode });

  const toggleKeyboard = () => {
    closePanel();
    if (input.isTextInputOpen()) {
      input.closeTextInput();
    } else {
      input.openTextInput();
    }
  };
  byId('keyboard-button').onclick = toggleKeyboard;
  if (padKeyboardButton) {
    padKeyboardButton.onclick = (event) => {
      event.stopPropagation();
      toggleKeyboard();
    };
  }

  return { refreshTouchMode };
}
