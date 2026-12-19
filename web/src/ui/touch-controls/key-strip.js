// The row of special keys above the on-screen keyboard: Esc, Tab, arrows, Delete, sticky
// modifiers, copy and paste, a button that sends a photo and one that puts the keyboard away.
import { onShellKeyboardCover, shellKeyboardCover } from '../../app/native-shell.js';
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

/**
 * Line drawings (16 x 16) for the symbols on the buttons. Phone fonts place these characters
 * off centre and at different sizes, so they are drawn instead of written.
 */
const DRAWINGS = {
  '▲': 'M8 13V3M3.75 7.25 8 3l4.25 4.25',
  '▼': 'M8 3v10M3.75 8.75 8 13l4.25-4.25',
  '◀': 'M13 8H3M7.25 3.75 3 8l4.25 4.25',
  '▶': 'M3 8h10M8.75 3.75 13 8l-4.25 4.25',
  '⌥': 'M2 4h3.5l5 8H14M9.5 4H14',
  '⌘': 'M6 6V4.25A1.75 1.75 0 1 0 4.25 6H6Zm0 0h4v4H6Zm4 0h1.75A1.75 1.75 0 1 0 10 4.25V6Zm0 4v1.75A1.75 1.75 0 1 0 11.75 10H10Zm-4 0H4.25A1.75 1.75 0 1 0 6 11.75V10Z',
  '⇧': 'M8 2.5 2.75 8H5.5v5h5V8h2.75Z',
  // A camera: send a photo.
  photo: 'M2.75 5.25A1.5 1.5 0 0 1 4.25 3.75h1.5l1-1.5h2.5l1 1.5h1.5a1.5 1.5 0 0 1 1.5 1.5v6a1.5 1.5 0 0 1-1.5 1.5h-7.5a1.5 1.5 0 0 1-1.5-1.5ZM10.25 8.25a2.25 2.25 0 1 1-4.5 0 2.25 2.25 0 0 1 4.5 0Z',
  // A keyboard with an arrow below it: put the keyboard away.
  '⌄': 'M3 2h10a1.5 1.5 0 0 1 1.5 1.5v4A1.5 1.5 0 0 1 13 9H3a1.5 1.5 0 0 1-1.5-1.5v-4A1.5 1.5 0 0 1 3 2ZM4.5 4.6h.01M6.85 4.6h.01M9.15 4.6h.01M11.5 4.6h.01M5.75 6.8h4.5M5.75 12 8 14.25 10.25 12',
};
const SVG = 'http://www.w3.org/2000/svg';

function drawing(path) {
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('class', 'strip-icon');
  svg.setAttribute('aria-hidden', 'true');
  const line = document.createElementNS(SVG, 'path');
  line.setAttribute('d', path);
  svg.append(line);
  return svg;
}

/** Modifier keys in the order they sit on each kind of host keyboard. */
export const MODIFIERS = {
  windows: [['ControlLeft', 'Ctrl'], ['MetaLeft', 'Win'], ['AltLeft', 'Alt'], ['ShiftLeft', 'Shift']],
  linux: [['ControlLeft', 'Ctrl'], ['MetaLeft', 'Super'], ['AltLeft', 'Alt'], ['ShiftLeft', 'Shift']],
  macos: [['ControlLeft', 'Ctrl'], ['AltLeft', '⌥'], ['MetaLeft', '⌘'], ['ShiftLeft', '⇧']],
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
  const path = DRAWINGS[label];
  const button = make('button', path ? null : label, className);
  button.type = 'button';
  if (path) button.append(drawing(path));
  button.addEventListener('pointerdown', (event) => event.preventDefault());
  button.addEventListener('mousedown', (event) => event.preventDefault());
  button.onclick = onPress;
  return button;
}

export function mountKeyStrip({ touchUi, viewport, input, getHost, onHidden, sendPhoto }) {
  const strip = byId('key-strip');
  const sink = byId('text-sink');
  // The corner's keyboard button shows whether the keyboard is up.
  const keyboardButton = () => byId('pad-keyboard-button');
  const stickies = new Map();

  // Keeps the strip on top of the on-screen keyboard and reserves room for both in the view.
  function place() {
    if (window.scrollX !== 0 || window.scrollY !== 0) window.scrollTo(0, 0);
    const visual = window.visualViewport;
    const hidden = visual ? Math.max(0, window.innerHeight - visual.height - visual.offsetTop) : 0;
    const covered = Math.max(hidden, shellKeyboardCover());
    strip.style.setProperty('--kb-offset', `${covered}px`);
    const inset = strip.hidden ? 0 : covered + (strip.offsetHeight || UNMEASURED_HEIGHT_PX);
    viewport?.setKeyboardInset?.(inset, input.pointerClientY?.(), input.pointerShare?.());
  }
  window.visualViewport?.addEventListener('resize', place);
  window.visualViewport?.addEventListener('scroll', place);
  onShellKeyboardCover(place);

  input.onStickyChange = () => {
    for (const [code, button] of stickies) button.setAttribute('aria-pressed', String(input.hasStickyModifier(code)));
  };

  function hide() {
    strip.hidden = true;
    keyboardButton()?.setAttribute('aria-pressed', 'false');
    viewport?.setKeyboardInset?.(0);
    onHidden();
  }

  function fill() {
    const platform = getHost()?.platform;
    stickies.clear();
    const tap = (code, label) => {
      const button = stripButton(label, () => input.tapKey(code));
      if (DRAWINGS[label]) button.setAttribute('aria-label', code);
      return button;
    };

    const arrows = make('div', null, 'strip-arrows');
    arrows.append(...ARROWS.map(([code, label]) => tap(code, label)));
    const keys = make('div', null, 'strip-row');
    keys.append(tap('Escape', 'Esc'), tap('Tab', 'Tab'), arrows, tap('Delete', 'Del'));
    if (sendPhoto) {
      // Not a key: set apart like the button that puts the keyboard away.
      const photo = stripButton('photo', () => sendPhoto(), 'strip-photo');
      photo.setAttribute('aria-label', t('photo.label'));
      keys.append(photo);
    }

    const chords = make('div', null, 'strip-row');
    for (const [code, label] of MODIFIERS[platform] ?? MODIFIERS.macos) {
      const sticky = stripButton(label, () => input.toggleModifier(code));
      if (DRAWINGS[label]) sticky.setAttribute('aria-label', code.replace('Left', ''));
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
    keyboardButton()?.setAttribute('aria-pressed', 'true');
    place();
    setTimeout(place, SETTLE_RECHECK_MS);
  });
  sink.addEventListener('blur', hide);
}
