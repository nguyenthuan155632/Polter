// The special-key strip shown above the on-screen keyboard: Esc, Tab, arrows, Delete,
// sticky modifiers, copy and paste shortcuts, and a button that hides the keyboard.
import { byId, make } from '../../core/dom.js';
import { t } from '../../i18n/translate.js';

/** Height assumed for the strip before it has been laid out. */
const STRIP_FALLBACK_HEIGHT = 44;

// Modifier buttons in the host's physical keyboard order.
function modifierKeys(platform) {
  if (platform === 'windows') {
    return [
      ['ControlLeft', 'Ctrl'],
      ['MetaLeft', 'Win'],
      ['AltLeft', 'Alt'],
      ['ShiftLeft', 'Shift'],
    ];
  }
  if (platform === 'linux') {
    return [
      ['ControlLeft', 'Ctrl'],
      ['MetaLeft', 'Super'],
      ['AltLeft', 'Alt'],
      ['ShiftLeft', 'Shift'],
    ];
  }
  return [
    ['ControlLeft', '⌃'],
    ['AltLeft', '⌥'],
    ['MetaLeft', '⌘'],
    ['ShiftLeft', '⇧'],
  ];
}

function copyPasteKeys(platform) {
  return platform === 'windows' || platform === 'linux'
    ? [
        ['ControlLeft', 'KeyC', '^C'],
        ['ControlLeft', 'KeyV', '^V'],
      ]
    : [
        ['MetaLeft', 'KeyC', '⌘C'],
        ['MetaLeft', 'KeyV', '⌘V'],
      ];
}

export function attachKeyStrip({ touchUi, viewport, input, getHost, refreshTouchMode }) {
  const strip = byId('key-strip');
  const textSink = byId('text-sink');
  const mousePad = byId('mouse-pad');
  const padKeyboardButton = byId('pad-keyboard-button');

  // Keeps the strip on top of the on-screen keyboard and reserves room for both in the view.
  function syncPosition() {
    if (window.scrollY !== 0 || window.scrollX !== 0) window.scrollTo(0, 0);
    const visual = window.visualViewport;
    const keyboardOffset = visual ? Math.max(0, window.innerHeight - visual.height - visual.offsetTop) : 0;
    strip.style.setProperty('--kb-offset', keyboardOffset + 'px');
    const inset = strip.hidden ? 0 : keyboardOffset + (strip.offsetHeight || STRIP_FALLBACK_HEIGHT);
    viewport?.setKeyboardInset?.(inset, input.pointerClientY?.());
  }
  window.visualViewport?.addEventListener('resize', syncPosition);
  window.visualViewport?.addEventListener('scroll', syncPosition);

  const modifierButtons = new Map();
  input.onStickyChange = () => {
    for (const [code, button] of modifierButtons) {
      button.setAttribute('aria-pressed', String(input.hasStickyModifier(code)));
    }
  };

  function build() {
    strip.replaceChildren();
    modifierButtons.clear();
    const platform = getHost()?.platform;

    // Buttons must not take focus away from the text sink, or the keyboard would close.
    const keepFocus = (button) => {
      button.addEventListener('pointerdown', (event) => event.preventDefault());
      button.addEventListener('mousedown', (event) => event.preventDefault());
    };
    const addTap = (row, code, label) => {
      const button = make('button', label);
      button.type = 'button';
      keepFocus(button);
      button.onclick = () => input.tapKey(code);
      row.append(button);
    };
    const addModifier = (row, code, label) => {
      const button = make('button', label);
      button.type = 'button';
      button.setAttribute('aria-pressed', String(input.hasStickyModifier(code)));
      keepFocus(button);
      button.onclick = () => input.toggleModifier(code);
      modifierButtons.set(code, button);
      row.append(button);
    };

    // First row: single keys with the arrow cluster in the middle.
    const topRow = make('div', null, 'key-strip-row');
    addTap(topRow, 'Escape', 'Esc');
    addTap(topRow, 'Tab', 'Tab');
    const arrows = make('div', null, 'key-strip-arrows');
    for (const [code, label] of [
      ['ArrowUp', '▲'],
      ['ArrowDown', '▼'],
      ['ArrowLeft', '◀'],
      ['ArrowRight', '▶'],
    ]) {
      addTap(arrows, code, label);
    }
    topRow.append(arrows);
    addTap(topRow, 'Delete', 'Del');

    // Second row: sticky modifiers, copy and paste, and the hide button at the end.
    const bottomRow = make('div', null, 'key-strip-row');
    for (const [code, label] of modifierKeys(platform)) addModifier(bottomRow, code, label);
    for (const [modCode, keyCode, label] of copyPasteKeys(platform)) {
      const button = make('button', label);
      button.type = 'button';
      keepFocus(button);
      button.onclick = () => input.pressCombo(modCode, keyCode);
      bottomRow.append(button);
    }

    const hideButton = make('button', '⌄', 'key-strip-hide');
    hideButton.type = 'button';
    hideButton.setAttribute('aria-label', t('keys.hide'));
    keepFocus(hideButton);
    hideButton.onclick = () => {
      input.closeTextInput();
      strip.hidden = true;
      byId('keyboard-button').setAttribute('aria-pressed', 'false');
      viewport?.setKeyboardInset?.(0);
      refreshTouchMode();
    };
    bottomRow.append(hideButton);
    strip.append(topRow, bottomRow);
  }

  textSink.addEventListener('focus', () => {
    if (!touchUi) return;
    build();
    strip.hidden = false;
    mousePad.hidden = true;
    if (padKeyboardButton) padKeyboardButton.hidden = true;
    byId('keyboard-button').setAttribute('aria-pressed', 'true');
    syncPosition();
    setTimeout(syncPosition, 120);
  });
  textSink.addEventListener('blur', () => {
    strip.hidden = true;
    byId('keyboard-button').setAttribute('aria-pressed', 'false');
    viewport?.setKeyboardInset?.(0);
    refreshTouchMode();
  });
}
