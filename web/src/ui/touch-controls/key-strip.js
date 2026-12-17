// The row of special keys above the on-screen keyboard: Esc, Tab, arrows, Delete, sticky
// modifiers, copy and paste, and a button that puts the keyboard away.
import { byId, make } from '../../core/dom.js';
import { t } from '../../i18n/translate.js';
import { usesCtrlShortcuts } from '../../input/command-keys.js';

/** Height assumed for the strip before it has been laid out. */
const UNMEASURED_HEIGHT_PX = 44;
/** A second placement once the on-screen keyboard has settled. */
const SETTLE_RECHECK_MS = 120;

const ARROWS = [
  ['ArrowUp', '▲'],
  ['ArrowDown', '▼'],
  ['ArrowLeft', '◀'],
  ['ArrowRight', '▶'],
];

/** Modifier keys in the order they sit on each kind of host keyboard. */
export const MODIFIERS = {
  windows: [['ControlLeft', 'Ctrl'], ['MetaLeft', 'Win'], ['AltLeft', 'Alt'], ['ShiftLeft', 'Shift']],
  linux: [['ControlLeft', 'Ctrl'], ['MetaLeft', 'Super'], ['AltLeft', 'Alt'], ['ShiftLeft', 'Shift']],
  macos: [['ControlLeft', '⌃'], ['AltLeft', '⌥'], ['MetaLeft', '⌘'], ['ShiftLeft', '⇧']],
};

/** The copy and paste chords: [modifier code, key code, label]. */
export function clipboardChords(platform) {
  const [modifier, mark] = usesCtrlShortcuts(platform) ? ['ControlLeft', '^'] : ['MetaLeft', '⌘'];
  return [
    [modifier, 'KeyC', `${mark}C`],
    [modifier, 'KeyV', `${mark}V`],
  ];
}

// A strip button never takes the focus, which would close the on-screen keyboard.
function stripButton(label, onPress, className) {
  const button = make('button', label, className);
  button.type = 'button';
  button.addEventListener('pointerdown', (event) => event.preventDefault());
  button.addEventListener('mousedown', (event) => event.preventDefault());
  button.onclick = onPress;
  return button;
}

export function mountKeyStrip({ touchUi, viewport, input, getHost, onHidden }) {
  const strip = byId('key-strip');
  const sink = byId('text-sink');
  const keyboardButton = () => byId('keyboard-button');
  const stickies = new Map();

  // Keeps the strip on top of the on-screen keyboard and reserves room for both in the view.
  function place() {
    if (window.scrollX !== 0 || window.scrollY !== 0) window.scrollTo(0, 0);
    const visual = window.visualViewport;
    const covered = visual ? Math.max(0, window.innerHeight - visual.height - visual.offsetTop) : 0;
    strip.style.setProperty('--kb-offset', `${covered}px`);
    const inset = strip.hidden ? 0 : covered + (strip.offsetHeight || UNMEASURED_HEIGHT_PX);
    viewport?.setKeyboardInset?.(inset, input.pointerClientY?.());
  }
  window.visualViewport?.addEventListener('resize', place);
  window.visualViewport?.addEventListener('scroll', place);

  input.onStickyChange = () => {
    for (const [code, button] of stickies) button.setAttribute('aria-pressed', String(input.hasStickyModifier(code)));
  };

  function hide() {
    strip.hidden = true;
    keyboardButton().setAttribute('aria-pressed', 'false');
    viewport?.setKeyboardInset?.(0);
    onHidden();
  }

  function fill() {
    const platform = getHost()?.platform;
    stickies.clear();
    const tap = (code, label) => stripButton(label, () => input.tapKey(code));

    const arrows = make('div', null, 'strip-arrows');
    arrows.append(...ARROWS.map(([code, label]) => tap(code, label)));
    const keys = make('div', null, 'strip-row');
    keys.append(tap('Escape', 'Esc'), tap('Tab', 'Tab'), arrows, tap('Delete', 'Del'));

    const chords = make('div', null, 'strip-row');
    for (const [code, label] of MODIFIERS[platform] ?? MODIFIERS.macos) {
      const sticky = stripButton(label, () => input.toggleModifier(code));
      sticky.setAttribute('aria-pressed', String(input.hasStickyModifier(code)));
      stickies.set(code, sticky);
      chords.append(sticky);
    }
    for (const [modifier, key, label] of clipboardChords(platform)) {
      chords.append(stripButton(label, () => input.pressCombo(modifier, key)));
    }
    const away = stripButton(
      '⌄',
      () => {
        input.closeTextInput();
        hide();
      },
      'strip-away',
    );
    away.setAttribute('aria-label', t('strip.hide'));
    chords.append(away);
    strip.replaceChildren(keys, chords);
  }

  sink.addEventListener('focus', () => {
    if (!touchUi) return;
    fill();
    strip.hidden = false;
    byId('mouse-pad').hidden = true;
    const padKeyboard = byId('pad-keyboard-button');
    if (padKeyboard) padKeyboard.hidden = true;
    keyboardButton().setAttribute('aria-pressed', 'true');
    place();
    setTimeout(place, SETTLE_RECHECK_MS);
  });
  sink.addEventListener('blur', hide);
}
