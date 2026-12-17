// Input for the remote stage: wires the browser's mouse, wheel, keyboard, gesture and paste
// events to the pieces that turn them into protocol messages, and exposes the controller
// that the touch controls, popovers and session code drive.
import { onOrderedChannelClosed } from './channel-sender.js';
import { readPastePayload } from './clipboard-capture.js';
import { CommandKeys, usesCtrlShortcuts } from './command-keys.js';
import { InputQueue, PasteWait } from './command-queue.js';
import { KeyLedger } from './key-ledger.js';
import { BUTTON_MASKS, CONTROL, META, MODIFIER_MASKS, eventModifierFlags, isClipboardChord } from './keycodes.js';
import { MagnifyRelay } from './magnify.js';
import { RemotePointer } from './remote-pointer.js';
import { attachTextSink } from './soft-keyboard.js';
import { attachTouchGestures } from './touch-gestures.js';
import { SyntheticPointer } from './touch-pointer.js';

/** How long a paste shortcut waits for the browser's paste event. */
const PASTE_EVENT_WAIT_MS = 80;
/** Wheel deltaMode 1 counts lines; one line is taken as this many pixels. */
const WHEEL_LINE_PX = 16;

// Back and forward mouse buttons, which browsers would otherwise use for history navigation.
const isNavigationButton = (button) => button === 3 || button === 4;
const isCopyOrCut = (code) => code === 'KeyC' || code === 'KeyX';
// A Mac, iPad or iPhone keyboard, whose Command key does what Ctrl does elsewhere.
const appleKeyboard = () => /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent || '');

/**
 * Installs the input handlers on the stage and returns the input controller.
 *
 * Options: `stage` element; `viewport` (touch or desktop view); `touchUi` flag; `pointerEl`
 * (the drawn pointer of trackpad mode); `textSink` (hidden textarea behind the on-screen
 * keyboard); `deliver(message)`, answering false when the message was not sent;
 * `dropPending()`; `touchMode()` giving 'trackpad' or 'direct'; `getHost()`;
 * `beforePaste(payloadPromise)`, answering whether the paste may go ahead; `onRemoteCopy()`,
 * run for copy and cut shortcuts; `tabFlicks()`, whether a two-finger flick switches the
 * app's tab now.
 */
export function createInputController({
  stage,
  viewport,
  touchUi,
  pointerEl,
  textSink,
  deliver,
  dropPending,
  touchMode,
  getHost,
  beforePaste,
  onRemoteCopy,
  tabFlicks = () => false,
}) {
  // Every message leaves through here, so the pointer can follow the host's button state.
  const transmit = (message) => {
    const outcome = deliver(message);
    if (message?.type === 'pointer') pointer.noteOutcome(message, outcome);
    return outcome;
  };
  const queue = new InputQueue(transmit);
  const keys = new KeyLedger(queue, transmit);
  // Command shortcuts from an Apple keyboard become Ctrl shortcuts on a Linux or Windows host.
  const commandKeys = new CommandKeys(() => usesCtrlShortcuts(getHost?.()?.platform) && appleKeyboard());
  const post = (message) => queue.post(message);
  const pointer = new RemotePointer(viewport, post, () => cursor.draw());
  const magnify = new MagnifyRelay(post);
  const pasteWait = new PasteWait(PASTE_EVENT_WAIT_MS);
  const cursor = new SyntheticPointer({ viewport, touchUi, pointerEl, touchMode, pointer });
  const gestures = attachTouchGestures({
    stage,
    viewport,
    touchUi,
    textSink,
    touchMode,
    pointer,
    cursor,
    keys,
    queue,
    flicks: tabFlicks,
    onFlick: (step) => switchTab(step),
  });
  const typing = attachTextSink({ stage, textSink, keys, queue, beforePaste, onRemoteCopy });

  const isOnStage = (node) => node === stage || stage.contains(node);
  const wheelMessage = (at, dx, dy, modifiers) => ({ type: 'wheel', x: at.x, y: at.y, dx, dy, modifiers });

  // ----- mouse. The browser counts multi-clicks; a drag carries on beyond the picture.

  stage.addEventListener('mousedown', (event) => {
    const { button } = event;
    if (isNavigationButton(button)) event.preventDefault();
    const at = pointer.locate(event.clientX, event.clientY);
    if (!at || !BUTTON_MASKS[button]) return;
    event.preventDefault();
    stage.focus({ preventScroll: true });
    pointer.pos = at;
    pointer.emit('down', button, keys.flagsWith(event), event.detail);
  });

  window.addEventListener('mousemove', (event) => {
    const { clientX, clientY } = event;
    cursor.avoidBadge(clientX, clientY);
    const dragging = pointer.buttons !== 0;
    if (!dragging && !stage.contains(event.target)) return;
    const at = pointer.locate(clientX, clientY, dragging);
    if (!at) return;
    pointer.pos = at;
    pointer.emit('move', 0, keys.flagsWith(event));
  });

  window.addEventListener('mouseup', (event) => {
    const { button } = event;
    if (!(pointer.buttons & BUTTON_MASKS[button])) {
      if (isNavigationButton(button) && isOnStage(event.target)) event.preventDefault();
      return;
    }
    event.preventDefault();
    const at = pointer.locate(event.clientX, event.clientY, true);
    if (at) pointer.pos = at;
    pointer.emit('up', button, keys.flagsWith(event), event.detail);
  });

  document.addEventListener('mouseleave', () => cursor.clearBadgeAvoidance());
  stage.addEventListener('contextmenu', (event) => event.preventDefault());
  stage.addEventListener('auxclick', (event) => {
    if (isNavigationButton(event.button)) event.preventDefault();
  });

  // ----- magnify and wheel

  stage.addEventListener('gesturestart', (event) => {
    event.preventDefault();
    if (gestures.isActive()) return;
    const at = pointer.locate(event.clientX, event.clientY);
    if (at) magnify.gestureBegan(at);
  });
  stage.addEventListener('gesturechange', (event) => {
    event.preventDefault();
    if (!magnify.active || gestures.isActive()) return;
    magnify.gestureScaled(pointer.locate(event.clientX, event.clientY, true), event.scale);
  });
  stage.addEventListener('gestureend', (event) => {
    event.preventDefault();
    magnify.end();
  });

  function wheelUnitPx(deltaMode) {
    if (deltaMode === 1) return WHEEL_LINE_PX;
    return deltaMode === 2 ? stage.clientHeight : 1;
  }

  function onWheel(event) {
    if (event.defaultPrevented) return;
    const pinching = event.ctrlKey;
    if (pinching) event.preventDefault();
    const at = pointer.locate(event.clientX, event.clientY);
    if (!at) return;
    event.preventDefault();
    const unit = wheelUnitPx(event.deltaMode);
    if (pinching) magnify.wheelPinched(at, event.deltaY * unit);
    else post(wheelMessage(at, event.deltaX * unit, event.deltaY * unit, keys.flagsWith(event)));
  }
  stage.addEventListener('wheel', onWheel, { passive: false });

  // ----- hardware keyboard

  // Ctrl+Alt+End and Ctrl+Alt+Del stand for the secure attention sequence of a Windows host.
  function isSecureAttentionChord(event) {
    if (event.code !== 'End' && event.code !== 'Delete') return false;
    if (!event.ctrlKey || !event.altKey || event.metaKey) return false;
    return getHost?.()?.platform === 'windows';
  }

  // The key-down of a paste shortcut is held back until the browser's paste event has handed
  // over the local clipboard and it has been synced to the host.
  function pasteFromHardware(flags) {
    keys.noteHardware('KeyV', true);
    queue.runAfterSync(
      beforePaste,
      () => keys.write('down', 'KeyV', flags, false),
      pasteWait.begin(),
      () => keys.forgetHardware('KeyV'),
    );
  }

  function onKey(event) {
    const { code } = event;
    if (!code || code === 'Unidentified') return;
    const down = event.type === 'keydown';
    const firstPress = down && !event.repeat;
    if (down && isSecureAttentionChord(event)) {
      event.preventDefault();
      if (firstPress) sendSecureAttention();
      return;
    }
    const flags = eventModifierFlags(event);
    const sends = commandKeys.translate(down ? 'down' : 'up', code, flags);
    if (firstPress && isClipboardChord(flags)) {
      if (beforePaste && code === 'KeyV') {
        // The V itself waits for the paste; a Ctrl standing in for Command goes first.
        const paste = sends.pop();
        for (const [action, key, keyFlags] of sends) keys.enqueue(action, key, keyFlags, false);
        // Not prevented: the browser must go on to fire the paste event.
        pasteFromHardware(paste ? paste[2] : flags);
        return;
      }
      if (onRemoteCopy && isCopyOrCut(code)) queue.run(() => onRemoteCopy());
    }
    event.preventDefault();
    keys.noteHardware(code, down);
    for (const [action, key, keyFlags] of sends) {
      keys.enqueue(action, key, keyFlags, key === code && event.repeat);
    }
  }
  stage.addEventListener('keydown', onKey);
  stage.addEventListener('keyup', onKey);

  window.addEventListener('paste', (event) => {
    if (!beforePaste || !pasteWait.pending || !isOnStage(document.activeElement)) return;
    event.preventDefault();
    pasteWait.settle(readPastePayload(event.clipboardData));
  });

  // ----- release and reset

  // Drops everything queued and every key, button and gesture in progress. With `tellHost`
  // the host is sent a release for each key and button it still holds.
  function reset(tellHost) {
    dropPending?.();
    deliver.cancelPending?.();
    typing.cancel();
    queue.clear();
    pasteWait.settle(undefined);
    magnify.end();
    keys.reset(tellHost);
    commandKeys.reset();
    pointer.releaseButtons(tellHost);
    gestures.cancel();
  }

  const releaseEverything = () => reset(true);

  function sendSecureAttention() {
    releaseEverything();
    return transmit({ type: 'sas' });
  }

  onOrderedChannelClosed(() => reset(false));
  // Nothing may stay pressed on the host once this page is out of focus or out of sight.
  window.addEventListener('blur', releaseEverything);
  stage.addEventListener('blur', releaseEverything);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) releaseEverything();
  });

  // ----- controller

  const hasPicture = () => Boolean(viewport.frame);
  const emitWithSticky = (action, button) => pointer.emit(action, button, keys.flagsWith());
  const settle = (taken) => keys.settleTaken(taken, (action, code) => keys.write(action, code));

  // Types modifier+key as one shortcut. A modifier the host already holds is left alone.
  function typeCombo(modifierCode, keyCode, taken) {
    const ownModifier = !keys.isOnWire(modifierCode);
    if (ownModifier) keys.write('down', modifierCode);
    keys.write('down', keyCode);
    keys.write('up', keyCode);
    if (ownModifier) keys.write('up', modifierCode);
    settle(taken);
  }

  // Presses the modifiers, taps the key and lets the modifiers go again; a modifier the host
  // already holds is left alone.
  function typeChord(modifierCodes, keyCode) {
    const own = modifierCodes.filter((code) => !keys.isOnWire(code));
    for (const code of own) keys.write('down', code);
    keys.write('down', keyCode);
    keys.write('up', keyCode);
    for (const code of own.reverse()) keys.write('up', code);
  }

  /** Next tab (step 1, Ctrl+Tab) or previous tab (step -1, Ctrl+Shift+Tab) of the app. */
  function switchTab(step) {
    typing.flush();
    // A latched modifier would change the chord (Shift turns next into previous).
    keys.releaseSticky();
    const modifiers = step < 0 ? ['ControlLeft', 'ShiftLeft'] : ['ControlLeft'];
    queue.run(() => typeChord(modifiers, 'Tab'));
  }

  return {
    releaseAll: releaseEverything,
    switchTab,
    /** Sends the word being composed now, before something from elsewhere is typed. */
    flushTyping: () => typing.flush(),
    /** Types `text` at the cursor the way the on-screen keyboard does, after any pending word. */
    typeText: (text) => typing.type(text),
    sendSecureAttention,
    openTextInput: typing.open,
    closeTextInput: typing.close,
    isTextInputOpen: typing.isOpen,
    /** Client Y of the remote pointer, used to keep it visible above the on-screen keyboard. */
    pointerClientY: () => pointer.clientY(),
    /** Height share (0..1) of the picture at the remote pointer: where the user last tapped. */
    pointerShare: () => (viewport.frame ? pointer.pos.y : null),
    tapKey(code) {
      typing.flush();
      keys.tap(code);
    },
    /**
     * Presses modCode+keyCode (for example MetaLeft+KeyC) and uses up the sticky modifiers.
     * Paste waits for the clipboard sync; copy and cut announce themselves to onRemoteCopy.
     */
    pressCombo(modCode, keyCode) {
      typing.flush();
      const modifier = MODIFIER_MASKS[modCode];
      const clipboardChord = modifier === CONTROL || modifier === META;
      const taken = keys.takeSticky();
      const combo = () => typeCombo(modCode, keyCode, taken);
      if (clipboardChord && beforePaste && keyCode === 'KeyV') {
        queue.runAfterSync(beforePaste, combo, undefined, () => settle(taken));
      } else if (clipboardChord && onRemoteCopy && isCopyOrCut(keyCode)) {
        queue.run(() => {
          onRemoteCopy();
          combo();
        });
      } else {
        queue.run(combo);
      }
    },
    toggleModifier(code) {
      typing.flush();
      keys.toggle(code);
    },
    releaseStickyModifiers: () => keys.releaseSticky(),
    hasStickyModifier: (code) => keys.sticky.has(code),
    set onStickyChange(listener) {
      keys.onStickyChange = listener;
    },
    showPointer() {
      if (!hasPicture()) {
        cursor.draw();
        return;
      }
      cursor.nudge(0, 0);
      emitWithSticky('move', 0);
    },
    syncPointer: () => cursor.draw(),
    padButtonDown(button) {
      const mask = BUTTON_MASKS[button];
      if (!mask || !hasPicture()) return;
      cursor.nudge(0, 0);
      if (!(pointer.buttons & mask)) emitWithSticky('down', button);
    },
    padButtonUp(button) {
      if (pointer.buttons & BUTTON_MASKS[button]) emitWithSticky('up', button);
    },
    padDrag(dx, dy) {
      if (!hasPicture()) return;
      cursor.nudge(dx, dy);
      emitWithSticky('move', 0);
    },
    scroll(dx, dy) {
      if (hasPicture()) post(wheelMessage(pointer.pos, dx, dy, keys.flagsWith()));
    },
  };
}
