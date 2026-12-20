// Controls for touch screens: the on-screen mouse with its switch, the keyboard button, the
// window switcher, the trackpad/direct switch, the refresh button and the two text size
// buttons in the bottom right
// corner with the button that folds them away, and the keyboard with its special-key strip.
import { byId } from '../../core/dom.js';
import { usesCtrlShortcuts } from '../../input/command-keys.js';
import { t } from '../../i18n/translate.js';
import { mountKeyStrip } from './key-strip.js';
import { mountMousePad } from './mouse-pad.js';
import { mountWindowStack } from './window-stack.js';

class TouchControls {
  pad = byId('mouse-pad');
  padKeyboard = byId('pad-keyboard-button');
  padTouch = byId('pad-touch-button');
  padRefresh = byId('pad-refresh-button');
  padSmaller = byId('pad-smaller-button');
  padLarger = byId('pad-larger-button');
  padMore = byId('pad-more-button');
  pointerSwitch = byId('mouse-button');
  strip = byId('key-strip');

  constructor({ touchUi, input, getPrefs, getHost, save, closePanel, windowStack, refreshView }) {
    Object.assign(this, { touchUi, input, getPrefs, getHost, save, closePanel, windowStack, refreshView });
  }

  /**
   * The buttons that fold away: the touch switch, the refresh button, the text size buttons
   * and, on hosts that share windows, the window switcher.
   */
  #showSideButtons(shown) {
    if (this.padTouch) this.padTouch.hidden = !shown;
    if (this.padRefresh) this.padRefresh.hidden = !(shown && this.refreshView);
    if (this.padSmaller) this.padSmaller.hidden = !shown;
    if (this.padLarger) this.padLarger.hidden = !shown;
    this.windowStack?.refresh(shown);
  }

  /**
   * While the keyboard is put away, the corner buttons show unless they were folded away
   * (the button that folds them and the keyboard button, the one used most, always show),
   * and the mouse pad shows in trackpad mode
   * unless it was turned off. Direct mode has no pointer to click
   * with, so no pad either.
   */
  refresh() {
    if (!this.touchUi) {
      this.pad.hidden = true;
      this.#showSideButtons(false);
      if (this.padKeyboard) this.padKeyboard.hidden = true;
      if (this.padMore) this.padMore.hidden = true;
      return;
    }
    const settings = this.getPrefs();
    if (!settings) return;
    const trackpad = settings.touch !== 'direct';
    const padWanted = settings.pad !== false;
    const keyboardAway = this.strip.hidden;
    this.pad.hidden = !(trackpad && padWanted && keyboardAway);
    const unfolded = settings.corner !== false;
    this.#showSideButtons(keyboardAway && unfolded);
    if (this.padKeyboard) this.padKeyboard.hidden = !keyboardAway;
    if (this.padMore) {
      this.padMore.hidden = !keyboardAway;
      this.padMore.setAttribute('aria-expanded', String(unfolded));
    }
    this.pointerSwitch.setAttribute('aria-pressed', String(trackpad && padWanted));
    this.#markTouchMode(trackpad ? 'trackpad' : 'direct');
    if (trackpad) this.input.showPointer();
    else this.input.syncPointer();
  }

  // The touch switch shows and names the way a finger steers now.
  #markTouchMode(mode) {
    if (!this.padTouch) return;
    this.padTouch.dataset.touch = mode;
    this.padTouch.setAttribute('aria-label', `${t('stream.touch')}: ${t(`stream.${mode}`)}`);
  }

  /** The fold button: puts the other corner buttons away or brings them back. */
  flipCorner() {
    const settings = this.getPrefs();
    if (!settings) return;
    settings.corner = settings.corner === false;
    this.save();
    this.refresh();
  }

  /** The touch switch: a finger steers the drawn pointer (trackpad) or is the pointer (direct). */
  flipTouchMode() {
    const settings = this.getPrefs();
    if (!settings) return;
    settings.touch = settings.touch === 'direct' ? 'trackpad' : 'direct';
    this.save();
    this.refresh();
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

  /**
   * The refresh button: asks the host to show the shared window (or the display) afresh. One
   * request at a time; the arrow turns until the host has answered.
   */
  async refreshPicture() {
    const button = this.padRefresh;
    if (!this.refreshView || button?.classList.contains('busy')) return;
    button?.classList.add('busy');
    try {
      await this.refreshView();
    } finally {
      button?.classList.remove('busy');
    }
  }

  /**
   * The text size buttons: the shortcut most apps take for larger and smaller text, Command
   * (Ctrl on Windows and Linux) with = or -, pressed in the app in front.
   */
  resizeText(larger) {
    const modifier = usesCtrlShortcuts(this.getHost?.()?.platform) ? 'ControlLeft' : 'MetaLeft';
    this.input.pressCombo(modifier, larger ? 'Equal' : 'Minus');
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
        pickWindow: deps.pickWindow,
        isPickingWindow: deps.isPickingWindow,
        input: deps.input,
        stage: deps.stage,
      })
    : null;
  const controls = new TouchControls({ ...deps, windowStack });
  const refreshTouchMode = () => controls.refresh();
  controls.pointerSwitch.onclick = () => controls.flipMousePad();
  if (controls.padKeyboard) {
    controls.padKeyboard.onclick = (event) => {
      event.stopPropagation();
      windowStack?.close();
      controls.toggleKeyboard();
    };
  }
  if (controls.padTouch) {
    controls.padTouch.onclick = (event) => {
      event.stopPropagation();
      controls.flipTouchMode();
    };
  }
  if (controls.padRefresh) {
    controls.padRefresh.onclick = (event) => {
      event.stopPropagation();
      windowStack?.close();
      controls.refreshPicture();
    };
  }
  for (const [button, larger] of [[controls.padSmaller, false], [controls.padLarger, true]]) {
    if (!button) continue;
    button.onclick = (event) => {
      event.stopPropagation();
      controls.resizeText(larger);
    };
  }
  if (controls.padMore) {
    controls.padMore.onclick = (event) => {
      event.stopPropagation();
      controls.flipCorner();
    };
  }
  mountMousePad(deps.input);
  mountKeyStrip({ ...deps, onHidden: refreshTouchMode });
  // After the strip has shown itself: the corner buttons give way to the open keyboard.
  byId('text-sink')?.addEventListener('focus', refreshTouchMode);
  return { refreshTouchMode };
}
