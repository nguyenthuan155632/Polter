// Local keyboard, mouse, wheel, gesture and paste handling for the remote stage.
//
// Events become protocol messages ({ type: 'pointer' | 'key' | 'wheel' | 'magnify' | 'sas' ... })
// handed to `deliver`. Messages are queued so that a paste waits for the clipboard to reach
// the host before Cmd/Ctrl+V is sent, and consecutive moves are merged while the queue waits.
import { onReliableChannelClosed } from './channel-sender.js';
import { readPastePayload } from './clipboard-capture.js';
import { BUTTON_BITS, CAPS_LOCK_FLAG, MODIFIER_BITS, clampUnit, eventModifierFlags } from './keycodes.js';
import { attachTouchInput } from './touch-gestures.js';

/** Clicks closer together than this (ms) and 5 px count as a multi-click. */
const MULTI_CLICK_MS = 480;
/** How long a Cmd/Ctrl+V waits for the browser's paste event. */
const PASTE_EVENT_WAIT_MS = 80;

/**
 * Installs the input handlers and returns the controller used by the touch controls,
 * popovers and session code.
 *
 * Options: stage element, viewport (touch or desktop view), touchUi flag, pointerEl (synthetic
 * pointer), textSink (hidden textarea), deliver(message) -> false when not sent, dropPending(),
 * touchMode() -> 'trackpad' | 'direct', getHost(), beforePaste(payloadPromise) -> allow paste,
 * onRemoteCopy() for Cmd/Ctrl+C and X.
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
}) {
  const transmitRaw = deliver;
  let buttonsOnWire = 0;

  // Sends immediately and tracks which buttons the host believes are down.
  function transmitNow(message) {
    const ok = transmitRaw(message);
    if (message?.type === 'pointer') {
      if (ok === false) {
        if (message.action === 'down' || message.action === 'up') buttonsOnWire = 0;
      } else if (message.action === 'down') {
        buttonsOnWire |= BUTTON_BITS[message.button] || 0;
      } else if (message.action === 'up') {
        buttonsOnWire &= ~(BUTTON_BITS[message.button] || 0);
      }
    }
    return ok;
  }

  let pending = null;
  let generation = 0;
  let mergeableMove = null;

  // Runs a command now, or after the commands already waiting. Commands queued before a
  // releaseAll() are skipped.
  function queueInput(command) {
    if (!pending) {
      const result = command();
      if (!result?.then) return result;
      pending = result;
    } else {
      const queuedIn = generation;
      pending = pending.then(() => {
        if (queuedIn === generation) return command();
      });
    }
    const tail = pending;
    tail.finally(() => {
      if (pending === tail) pending = null;
    });
  }

  const send = (message) => {
    if (pending && message.type === 'pointer' && message.action === 'move') {
      if (
        mergeableMove &&
        mergeableMove.message.buttons === message.buttons &&
        mergeableMove.message.modifiers === message.modifiers
      ) {
        mergeableMove.message = message;
      } else {
        const slot = { message };
        mergeableMove = slot;
        queueInput(() => {
          if (mergeableMove === slot) mergeableMove = null;
          transmitNow(slot.message);
        });
      }
      return;
    }
    mergeableMove = null;
    queueInput(() => transmitNow(message));
  };

  // Queues a paste: waits for earlier input and the paste payload, lets beforePaste push the
  // local clipboard to the host, then runs `command` (or `onCancel` when the sync declined).
  function queuePaste(command, payloadPromise, onCancel) {
    const queuedIn = generation;
    const previous = pending;
    const ready = (async () => {
      if (previous) await previous;
      const payload = payloadPromise ? await payloadPromise : undefined;
      if (queuedIn !== generation) return { cancelled: true };
      return payload;
    })();
    let synced;
    try {
      synced = Promise.resolve(beforePaste(ready)).catch(() => false);
    } catch {
      synced = Promise.resolve(false);
    }
    queueInput(async () => {
      await ready;
      let proceed;
      try {
        proceed = await synced;
      } catch {
        proceed = false;
      }
      if (queuedIn === generation && proceed !== false) command();
      else if (queuedIn === generation) onCancel?.();
    });
  }

  let waitingPaste = null;
  function abandonWaitingPaste() {
    if (!waitingPaste) return;
    const entry = waitingPaste;
    waitingPaste = null;
    clearTimeout(entry.timer);
    entry.resolve(undefined);
  }

  const state = {
    pos: { x: 0.5, y: 0.5 },
    buttons: 0,
    sticky: new Set(),
  };
  const { sticky } = state;
  let lastClick = { button: -1, count: 0 };
  const physicallyHeld = new Set();
  const keysOnWire = new Set();
  const stickyReleasesOwed = new Map();
  let onStickyChange = null;

  function wireModifierMask() {
    let mask = 0;
    for (const code of keysOnWire) mask |= MODIFIER_BITS[code] || 0;
    return mask;
  }

  // Sends a key message now. The modifier byte reflects the modifier keys the host holds;
  // for a non-modifier key the event's own modifier flags are added.
  function writeKeyEvent(action, code, flags = 0, repeat = false) {
    if (!code || code === 'Unidentified') return false;
    const bit = MODIFIER_BITS[code] || 0;
    const capsLock = flags & CAPS_LOCK_FLAG;
    if (action === 'up') {
      if (!keysOnWire.has(code)) return false;
      keysOnWire.delete(code);
      const modifiers = wireModifierMask() | capsLock;
      const ok = transmitNow({ type: 'key', action: 'up', code, modifiers, repeat: false });
      if (ok === false) {
        keysOnWire.clear();
        return false;
      }
      return true;
    }
    const modifiers = (bit ? (wireModifierMask() | bit) : (wireModifierMask() | (flags & 0x0f))) | capsLock;
    const ok = transmitNow({ type: 'key', action: 'down', code, modifiers, repeat: Boolean(repeat) });
    if (ok === false) {
      keysOnWire.clear();
      return false;
    }
    keysOnWire.add(code);
    return true;
  }

  // Event modifier flags plus the sticky modifiers toggled from the key strip.
  function modifierFlags(event) {
    let flags = eventModifierFlags(event);
    for (const code of sticky) flags |= MODIFIER_BITS[code];
    return flags;
  }

  function queueKey(action, code, flags = 0, repeat = false) {
    mergeableMove = null;
    queueInput(() => writeKeyEvent(action, code, flags, repeat));
  }

  // Clears the sticky modifiers and remembers that their key-up is still owed to the host.
  function takeStickyModifiers() {
    if (!sticky.size) return [];
    const codes = [...sticky];
    sticky.clear();
    for (const code of codes) stickyReleasesOwed.set(code, (stickyReleasesOwed.get(code) || 0) + 1);
    onStickyChange?.();
    return codes;
  }

  // Sends the owed key-ups for taken sticky modifiers that are not physically held.
  function releaseTakenModifiers(codes, emit) {
    const release = [];
    for (const code of codes) {
      const owed = stickyReleasesOwed.get(code) || 0;
      if (!owed) continue;
      if (owed === 1) stickyReleasesOwed.delete(code);
      else stickyReleasesOwed.set(code, owed - 1);
      if (!physicallyHeld.has(code)) release.push(code);
    }
    for (const code of release) {
      emit('up', code, 0);
    }
  }

  function releaseStickyModifiers() {
    const codes = takeStickyModifiers();
    if (!codes.length) return;
    releaseTakenModifiers(codes, (action, code, flags) => queueKey(action, code, flags));
  }

  function tapKey(code) {
    queueKey('down', code, 0);
    queueKey('up', code, 0);
    if (sticky.size && !MODIFIER_BITS[code]) releaseStickyModifiers();
  }

  function toggleModifier(code) {
    if (!MODIFIER_BITS[code]) return;
    if (sticky.has(code)) {
      sticky.delete(code);
      if (!physicallyHeld.has(code)) queueKey('up', code, 0);
    } else {
      sticky.add(code);
      queueKey('down', code, 0);
    }
    onStickyChange?.();
  }

  // Maps a client point to 0..1 remote coordinates; null outside the frame unless `clamp`.
  function locate(clientX, clientY, clamp = false) {
    const frame = viewport.frame;
    if (!frame) return null;
    const view = viewport.viewport;
    if (!clamp && (clientX < view.left || clientX >= view.left + view.width ||
                   clientY < view.top || clientY >= view.top + view.height)) return null;
    const x = (clientX - frame.left) / frame.width;
    const y = (clientY - frame.top) / frame.height;
    if (!clamp && (x < 0 || x > 1 || y < 0 || y > 1)) return null;
    return { x: clampUnit(x), y: clampUnit(y) };
  }

  function emitPointer(action, button, flags = 0, detail = 0) {
    if (action === 'down') {
      const now = performance.now();
      const frame = viewport.frame;
      const sameSpot =
        frame &&
        Math.abs(lastClick.x - state.pos.x) * frame.width < 5 &&
        Math.abs(lastClick.y - state.pos.y) * frame.height < 5;
      const count =
        detail ||
        (lastClick.button === button && now - lastClick.at < MULTI_CLICK_MS && sameSpot
          ? Math.min(3, lastClick.count + 1)
          : 1);
      lastClick = { ...state.pos, button, count, at: now };
      state.buttons |= BUTTON_BITS[button];
    } else if (action === 'up') {
      state.buttons &= ~BUTTON_BITS[button];
    }
    send({
      type: 'pointer',
      action,
      ...state.pos,
      button,
      buttons: state.buttons,
      clickCount: detail || lastClick.count || 1,
      modifiers: flags,
    });
    touch.renderPointer();
  }

  // Mouse: the browser supplies the multi-click count; a drag keeps going past the video edges.
  stage.addEventListener('mousedown', (event) => {
    if (event.button === 3 || event.button === 4) event.preventDefault();
    const point = locate(event.clientX, event.clientY);
    if (!point || !BUTTON_BITS[event.button]) return;
    event.preventDefault();
    stage.focus({ preventScroll: true });
    state.pos = point;
    emitPointer('down', event.button, modifierFlags(event), event.detail);
  });
  window.addEventListener('mousemove', (event) => {
    touch.avoidBadge(event.clientX, event.clientY);
    if (!state.buttons && !stage.contains(event.target)) return;
    const point = locate(event.clientX, event.clientY, Boolean(state.buttons));
    if (!point) return;
    state.pos = point;
    emitPointer('move', 0, modifierFlags(event));
  });
  document.addEventListener('mouseleave', () => touch.clearBadgeAvoidance());
  window.addEventListener('mouseup', (event) => {
    const bit = BUTTON_BITS[event.button];
    if (!bit || !(state.buttons & bit)) {
      if ((event.button === 3 || event.button === 4) && (event.target === stage || stage.contains(event.target))) {
        event.preventDefault();
      }
      return;
    }
    event.preventDefault();
    state.pos = locate(event.clientX, event.clientY, true) || state.pos;
    emitPointer('up', event.button, modifierFlags(event), event.detail);
  });
  stage.addEventListener('auxclick', (event) => {
    if (event.button === 3 || event.button === 4) event.preventDefault();
  });
  stage.addEventListener('contextmenu', (event) => event.preventDefault());

  // Magnify gestures (Safari gesture events, Ctrl+wheel pinch) are forwarded as
  // begin / change / end messages with incremental amounts.
  let pinchPoint;
  let pinchTimer;
  function updatePinch(point, amount) {
    if (!pinchPoint) send({ type: 'magnify', phase: 'begin', ...point, amount: 0 });
    pinchPoint = point;
    if (amount && Number.isFinite(amount)) send({ type: 'magnify', phase: 'change', ...point, amount });
  }
  function endPinch() {
    if (pinchPoint) send({ type: 'magnify', phase: 'end', ...pinchPoint, amount: 0 });
    pinchPoint = null;
    clearTimeout(pinchTimer);
  }

  let gestureScale = 1;
  stage.addEventListener('gesturestart', (event) => {
    event.preventDefault();
    if (touch.isGestureActive()) return;
    const point = locate(event.clientX, event.clientY);
    if (!point) return;
    gestureScale = 1;
    updatePinch(point, 0);
  });
  stage.addEventListener('gesturechange', (event) => {
    event.preventDefault();
    if (touch.isGestureActive() || !pinchPoint) return;
    updatePinch(locate(event.clientX, event.clientY, true) || pinchPoint, event.scale / gestureScale - 1);
    gestureScale = event.scale;
  });
  stage.addEventListener('gestureend', (event) => {
    event.preventDefault();
    if (!pinchPoint) return;
    endPinch();
  });

  stage.addEventListener(
    'wheel',
    (event) => {
      if (event.defaultPrevented) return;
      if (event.ctrlKey) event.preventDefault();
      const point = locate(event.clientX, event.clientY);
      if (!point) return;
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? stage.clientHeight : 1;
      if (event.ctrlKey) {
        const rawExponent = (-event.deltaY * unit) / 100;
        const exponent = Number.isFinite(rawExponent) ? Math.max(-4, Math.min(4, rawExponent)) : 0;
        updatePinch(point, Math.expm1(exponent));
        clearTimeout(pinchTimer);
        pinchTimer = setTimeout(endPinch, 120);
        return;
      }
      send({
        type: 'wheel',
        ...point,
        dx: event.deltaX * unit,
        dy: event.deltaY * unit,
        modifiers: modifierFlags(event),
      });
    },
    { passive: false },
  );

  const isClipboardChord = (event) => ((event.metaKey && !event.shiftKey) || event.ctrlKey) && !event.altKey;

  function onHardwareKey(event) {
    if (!event.code || event.code === 'Unidentified') return;
    const down = event.type === 'keydown';
    // Ctrl+Alt+End and Ctrl+Alt+Del on a Windows host send the secure attention sequence.
    if (down && getHost?.()?.platform === 'windows' &&
        event.ctrlKey && event.altKey && !event.metaKey &&
        (event.code === 'End' || event.code === 'Delete')) {
      event.preventDefault();
      if (!event.repeat) sendSecureAttention();
      return;
    }
    // Cmd/Ctrl+V: let the browser's paste event deliver the local clipboard first.
    if (down && !event.repeat && beforePaste && event.code === 'KeyV' && isClipboardChord(event)) {
      const flags = eventModifierFlags(event);
      physicallyHeld.add(event.code);
      abandonWaitingPaste();
      let resolvePayload;
      const payload = new Promise((resolve) => {
        resolvePayload = resolve;
      });
      const entry = {
        resolve(value) {
          if (waitingPaste === entry) waitingPaste = null;
          clearTimeout(entry.timer);
          resolvePayload(value);
        },
        timer: setTimeout(() => entry.resolve(undefined), PASTE_EVENT_WAIT_MS),
      };
      waitingPaste = entry;
      queuePaste(
        () => writeKeyEvent('down', 'KeyV', flags, false),
        payload,
        () => {
          physicallyHeld.delete('KeyV');
        },
      );
      return;
    }
    if (down && !event.repeat && onRemoteCopy &&
        (event.code === 'KeyC' || event.code === 'KeyX') && isClipboardChord(event)) {
      queueInput(() => onRemoteCopy());
    }
    event.preventDefault();
    if (down) {
      physicallyHeld.add(event.code);
    } else {
      physicallyHeld.delete(event.code);
      if (sticky.delete(event.code)) onStickyChange?.();
    }
    queueKey(down ? 'down' : 'up', event.code, eventModifierFlags(event), event.repeat);
  }
  stage.addEventListener('keydown', onHardwareKey);
  stage.addEventListener('keyup', onHardwareKey);
  window.addEventListener('paste', (event) => {
    if (!beforePaste || !waitingPaste) return;
    if (document.activeElement !== stage && !stage.contains(document.activeElement)) return;
    event.preventDefault();
    waitingPaste.resolve(readPastePayload(event.clipboardData));
  });

  const touch = attachTouchInput({
    stage,
    viewport,
    touchUi,
    pointerEl,
    textSink,
    touchMode,
    state,
    modifierFlags,
    locate,
    emitPointer,
    deliver: send,
    transmitNow,
    writeKeyEvent,
    queueInput,
    queuePaste,
    tapKey,
    releaseStickyModifiers,
    takeStickyModifiers,
    releaseTakenModifiers,
    beforePaste,
    onRemoteCopy,
  });

  // Forgets every queued command and modifier; `sendReleases` sends key-ups and button-ups
  // for whatever the host still holds.
  function resetInputState(sendReleases) {
    dropPending?.();
    transmitRaw.cancelPending?.();
    touch.cancelTextInput();
    generation++;
    abandonWaitingPaste();
    pending = null;
    mergeableMove = null;
    endPinch();
    const hadSticky = sticky.size > 0;
    if (sendReleases) {
      for (const code of [...keysOnWire]) writeKeyEvent('up', code, 0);
    }
    physicallyHeld.clear();
    keysOnWire.clear();
    sticky.clear();
    stickyReleasesOwed.clear();
    if (hadSticky) onStickyChange?.();
    if (sendReleases) {
      const heldButtons = buttonsOnWire | state.buttons;
      for (let button = 0; button < BUTTON_BITS.length; button++) {
        if (heldButtons & BUTTON_BITS[button]) emitPointer('up', button);
      }
    }
    state.buttons = 0;
    buttonsOnWire = 0;
    touch.cancelGesture();
  }

  function releaseAll() {
    resetInputState(true);
  }

  function sendSecureAttention() {
    releaseAll();
    return transmitNow({ type: 'sas' });
  }

  onReliableChannelClosed(() => resetInputState(false));
  // Nothing stays pressed on the host when this page loses focus or is hidden.
  window.addEventListener('blur', () => releaseAll({ cancelPaste: true }));
  stage.addEventListener('blur', () => releaseAll({ cancelPaste: true }));
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) releaseAll({ cancelPaste: true });
  });

  return {
    releaseAll,
    sendSecureAttention,
    openTextInput: touch.openTextInput,
    closeTextInput: touch.closeTextInput,
    isTextInputOpen: touch.isTextInputOpen,
    /** Client Y of the remote pointer, used to keep it visible above the soft keyboard. */
    pointerClientY() {
      const { frame } = viewport;
      return frame ? frame.top + state.pos.y * frame.height : null;
    },
    tapKey,
    /** Presses modCode+keyCode (e.g. MetaLeft+KeyC), consuming the sticky modifiers. */
    pressCombo(modCode, keyCode) {
      const bit = MODIFIER_BITS[modCode] || 0;
      const taken = takeStickyModifiers();
      const combo = () => {
        const pressModifier = !keysOnWire.has(modCode);
        if (pressModifier) writeKeyEvent('down', modCode, 0);
        writeKeyEvent('down', keyCode, 0);
        writeKeyEvent('up', keyCode, 0);
        if (pressModifier) writeKeyEvent('up', modCode, 0);
        if (taken.length) releaseTakenModifiers(taken, writeKeyEvent);
      };
      if (beforePaste && keyCode === 'KeyV' && (bit === 2 || bit === 8)) {
        queuePaste(combo, undefined, () => {
          if (taken.length) releaseTakenModifiers(taken, writeKeyEvent);
        });
      } else if (onRemoteCopy && (keyCode === 'KeyC' || keyCode === 'KeyX') && (bit === 2 || bit === 8)) {
        queueInput(() => {
          onRemoteCopy();
          combo();
        });
      } else {
        queueInput(combo);
      }
    },
    toggleModifier,
    releaseStickyModifiers,
    hasStickyModifier: (code) => sticky.has(code),
    set onStickyChange(listener) {
      onStickyChange = listener;
    },
    showPointer() {
      if (viewport.frame) {
        touch.movePointerBy(0, 0);
        emitPointer('move', 0, modifierFlags());
      } else {
        touch.renderPointer();
      }
    },
    syncPointer() {
      touch.renderPointer();
    },
    padButtonDown(button) {
      if (!viewport.frame || !BUTTON_BITS[button]) return;
      touch.movePointerBy(0, 0);
      if (!(state.buttons & BUTTON_BITS[button])) emitPointer('down', button, modifierFlags());
    },
    padButtonUp(button) {
      if (state.buttons & BUTTON_BITS[button]) emitPointer('up', button, modifierFlags());
    },
    padDrag(dx, dy) {
      if (!viewport.frame) return;
      touch.movePointerBy(dx, dy);
      emitPointer('move', 0, modifierFlags());
    },
    scroll(dx, dy) {
      if (!viewport.frame) return;
      send({ type: 'wheel', ...state.pos, dx, dy, modifiers: modifierFlags() });
    },
  };
}
