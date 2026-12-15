// Turns text typed into the hidden text sink (the on-screen keyboard) into remote input.

/** Zero-width space kept in the field so that Backspace on an "empty" field still fires. */
const SENTINEL = '\u200b';
/** Longest text message, in UTF-16 code units. */
const TEXT_CHUNK_LIMIT = 1024;
/** The field is emptied at a word boundary once it holds at least this many code units. */
const MIRROR_RESET_LENGTH = 48;
/** The field is emptied at this length even without a word boundary (scripts without spaces). */
const MIRROR_HARD_LIMIT = 96;

const isClipboardShortcut = (flags) => (((flags & 8) && !(flags & 1)) || (flags & 2)) && !(flags & 4);

/**
 * Wires the text sink's input events. Plain text is sent as { type: 'text' } chunks; a single
 * letter or digit typed while sticky modifiers are on becomes a key tap instead, so that
 * shortcuts like Cmd+C work from the on-screen keyboard.
 */
export function attachTextSink({
  stage,
  textSink,
  state,
  modifierFlags,
  deliver,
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
}) {
  const { sticky } = state;
  let compositionTimer = 0;
  let compositionCancelled = false;
  // Text of the field that the remote side already has. Input methods that rewrite the word
  // being typed (Vietnamese Telex/VNI, autocorrect) change the field in place, so the field is
  // kept and only the difference is sent: Backspaces for what was replaced, then the new tail.
  let mirrored = '';

  function resetField() {
    mirrored = '';
    textSink.value = SENTINEL;
    if (typeof textSink.setSelectionRange === 'function') {
      textSink.setSelectionRange(1, 1);
    }
  }

  function cancel() {
    compositionCancelled = true;
    if (compositionTimer) {
      clearTimeout(compositionTimer);
      compositionTimer = 0;
    }
    if (textSink) resetField();
  }

  function sendTyped(value) {
    let chunk = '';
    for (const character of value) {
      if (chunk.length + character.length > TEXT_CHUNK_LIMIT) {
        deliver({ type: 'text', text: chunk });
        chunk = '';
      }
      chunk += character;
    }
    if (chunk) deliver({ type: 'text', text: chunk });
    if (sticky.size) releaseStickyModifiers?.();
  }

  function sendShortcut(character) {
    const code = /[a-z]/i.test(character) ? 'Key' + character.toUpperCase() : 'Digit' + character;
    const flags = modifierFlags();
    if (beforePaste && code === 'KeyV' && isClipboardShortcut(flags)) {
      const taken = takeStickyModifiers ? takeStickyModifiers() : [];
      const emit = writeKeyEvent ||
        ((action, keyCode, keyFlags) => transmitNow({ type: 'key', action, code: keyCode, modifiers: keyFlags, repeat: false }));
      queuePaste(
        () => {
          emit('down', code, flags);
          emit('up', code, flags);
          if (taken.length) releaseTakenModifiers?.(taken, emit);
        },
        undefined,
        () => {
          if (taken.length) releaseTakenModifiers?.(taken, emit);
        },
      );
      return;
    }
    if (onRemoteCopy && (code === 'KeyC' || code === 'KeyX') && isClipboardShortcut(flags)) {
      queueInput(() => onRemoteCopy());
    }
    tapKey(code);
  }

  function flushField() {
    const value = textSink.value.replace(/^\u200b/, '');
    if (!mirrored && sticky.size && /^[a-z\d]$/i.test(value)) {
      sendShortcut(value);
      resetField();
      return;
    }
    const before = Array.from(mirrored);
    const after = Array.from(value);
    let same = 0;
    while (same < before.length && same < after.length && before[same] === after[same]) same += 1;
    for (let i = before.length; i > same; i -= 1) tapKey('Backspace');
    const tail = after.slice(same).join('');
    if (tail) sendTyped(tail);
    mirrored = value;
    // Without the sentinel a Backspace on the emptied field would not fire; and a long field is
    // emptied once a word is finished, when no input method still wants to rewrite it.
    if (!value || !textSink.value.startsWith(SENTINEL) ||
        (value.length >= MIRROR_RESET_LENGTH && /\s$/.test(value)) ||
        value.length >= MIRROR_HARD_LIMIT) {
      resetField();
    }
  }

  textSink.addEventListener('beforeinput', (event) => {
    if (event.isComposing) return;
    const special = {
      deleteContentBackward: 'Backspace',
      deleteContentForward: 'Delete',
      insertLineBreak: 'Enter',
      insertParagraph: 'Enter',
    }[event.inputType];
    // While mirrored text is in the field, a Backspace edits the field and the input handler
    // sends the difference; the key is tapped directly only when there is nothing to edit.
    if (special === 'Backspace' && mirrored) return;
    if (special && event.cancelable) {
      event.preventDefault();
      if (special === 'Enter') resetField();
      tapKey(special);
    }
  });
  textSink.addEventListener('focus', () => {
    compositionCancelled = false;
  });
  textSink.addEventListener('compositionstart', () => {
    compositionCancelled = false;
  });
  textSink.addEventListener('input', (event) => {
    if (event.isComposing) return;
    if (compositionCancelled) {
      if (event.inputType === 'insertFromComposition' || event.inputType === 'insertCompositionText') {
        resetField();
        return;
      }
      compositionCancelled = false;
    }
    flushField();
  });
  textSink.addEventListener('compositionend', () => {
    if (compositionCancelled) {
      resetField();
      return;
    }
    if (compositionTimer) clearTimeout(compositionTimer);
    compositionTimer = setTimeout(() => {
      compositionTimer = 0;
      if (compositionCancelled) resetField();
      else flushField();
    }, 0);
  });
  textSink.addEventListener('blur', cancel);

  return {
    cancel,
    open() {
      compositionCancelled = false;
      resetField();
      textSink.focus({ preventScroll: true });
    },
    close() {
      if (document.activeElement === textSink) stage.focus({ preventScroll: true });
    },
    isOpen: () => document.activeElement === textSink,
  };
}
