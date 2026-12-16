// Turns what is typed into the hidden text sink (the field behind the on-screen keyboard)
// into remote input.
//
// Input methods that rewrite the word being typed (Vietnamese Telex/VNI, autocorrect) edit
// the field in place. The field's text is therefore kept, a copy of what the host already
// received is held beside it, and each change is sent as a difference: Backspaces for the
// part that was replaced, then the new ending.
import { isClipboardChord } from './keycodes.js';

/** Zero-width space kept at the start of the field so Backspace still fires when it is "empty". */
const SENTINEL = '​';
/** Longest text message, in UTF-16 code units. */
const TEXT_CHUNK_LIMIT = 1024;
/** A field at least this long is emptied once it ends at a word boundary. */
const MIRROR_RESET_LENGTH = 48;
/** A field this long is emptied regardless (scripts written without spaces). */
const MIRROR_HARD_LIMIT = 96;

/** Keys that stand for the editing input types of a beforeinput event. */
const EDIT_KEYS = {
  deleteContentBackward: 'Backspace',
  deleteContentForward: 'Delete',
  insertLineBreak: 'Enter',
  insertParagraph: 'Enter',
};
const COMPOSITION_INPUT_TYPES = new Set(['insertFromComposition', 'insertCompositionText']);

const isLeadSurrogate = (unit) => unit >= 0xd800 && unit <= 0xdbff;
const isTrailSurrogate = (unit) => unit >= 0xdc00 && unit <= 0xdfff;

/** Splits text into pieces of at most TEXT_CHUNK_LIMIT code units without cutting a surrogate pair. */
export function* textChunks(text) {
  let from = 0;
  while (text.length - from > TEXT_CHUNK_LIMIT) {
    let to = from + TEXT_CHUNK_LIMIT;
    if (isLeadSurrogate(text.charCodeAt(to - 1)) && isTrailSurrogate(text.charCodeAt(to))) to -= 1;
    yield text.slice(from, to);
    from = to;
  }
  if (from < text.length) yield text.slice(from);
}

/**
 * Wires the text sink. Plain text goes out as { type: 'text' } messages through `queue`. A
 * single letter or digit typed while sticky modifiers are latched in `keys` becomes a key tap
 * instead, which is how shortcuts such as Cmd+C work from the on-screen keyboard.
 * Answers { open(), close(), isOpen(), cancel() }.
 */
export function attachTextSink({ stage, textSink, keys, queue, beforePaste, onRemoteCopy }) {
  /** Field text (without the sentinel) that the host has already received. */
  let mirrored = '';
  /** Set by cancel(): the composition in progress must not be sent when it ends. */
  let abandoned = false;
  let commitTimer = 0;

  function emptyField() {
    mirrored = '';
    textSink.value = SENTINEL;
    if (typeof textSink.setSelectionRange === 'function') textSink.setSelectionRange(1, 1);
  }

  function cancel() {
    abandoned = true;
    if (commitTimer) {
      clearTimeout(commitTimer);
      commitTimer = 0;
    }
    emptyField();
  }

  function typeText(text) {
    for (const chunk of textChunks(text)) queue.post({ type: 'text', text: chunk });
    if (keys.sticky.size) keys.releaseSticky();
  }

  // A letter or digit typed with sticky modifiers latched: tapped as a key so the host sees
  // the shortcut. Paste first syncs the clipboard; copy and cut are announced.
  function typeShortcut(character) {
    const code = /[a-z]/i.test(character) ? `Key${character.toUpperCase()}` : `Digit${character}`;
    const flags = keys.flagsWith();
    const clipboardChord = isClipboardChord(flags);
    if (clipboardChord && beforePaste && code === 'KeyV') {
      const taken = keys.takeSticky();
      const write = (action, keyCode, keyFlags) => keys.write(action, keyCode, keyFlags);
      const settle = () => keys.settleTaken(taken, write);
      const paste = () => {
        write('down', code, flags);
        write('up', code, flags);
        settle();
      };
      queue.runAfterSync(beforePaste, paste, undefined, settle);
      return;
    }
    if (clipboardChord && onRemoteCopy && (code === 'KeyC' || code === 'KeyX')) queue.run(() => onRemoteCopy());
    keys.tap(code);
  }

  // Sends the host whatever separates the field's text from the mirrored copy.
  function sendDifference(typed) {
    const before = Array.from(mirrored);
    const after = Array.from(typed);
    const firstChange = before.findIndex((character, index) => character !== after[index]);
    const kept = firstChange < 0 ? before.length : firstChange;
    for (let stale = before.length - kept; stale > 0; stale -= 1) keys.tap('Backspace');
    const ending = after.slice(kept).join('');
    if (ending) typeText(ending);
    mirrored = typed;
  }

  function syncField() {
    const content = textSink.value;
    const hasSentinel = content.startsWith(SENTINEL);
    const typed = hasSentinel ? content.slice(SENTINEL.length) : content;
    if (!mirrored && keys.sticky.size && /^[a-z\d]$/i.test(typed)) {
      typeShortcut(typed);
      emptyField();
      return;
    }
    sendDifference(typed);
    // An emptied field needs its sentinel back, or the next Backspace would not fire. A long
    // field is emptied when a word has just ended, since no input method will rewrite it now.
    const wordEnded = typed.length >= MIRROR_RESET_LENGTH && /\s$/.test(typed);
    if (!typed || !hasSentinel || wordEnded || typed.length >= MIRROR_HARD_LIMIT) emptyField();
  }

  const resume = () => {
    abandoned = false;
  };

  const listeners = {
    focus: resume,
    compositionstart: resume,
    blur: cancel,

    beforeinput(event) {
      if (event.isComposing) return;
      const key = EDIT_KEYS[event.inputType];
      if (!key) return;
      // With mirrored text in the field, Backspace edits the field and the input event sends
      // the difference. Only when there is nothing to edit is the key itself tapped.
      if (key === 'Backspace' && mirrored) return;
      if (!event.cancelable) return;
      event.preventDefault();
      if (key === 'Enter') emptyField();
      keys.tap(key);
    },

    input(event) {
      if (event.isComposing) return;
      if (abandoned) {
        if (COMPOSITION_INPUT_TYPES.has(event.inputType)) {
          emptyField();
          return;
        }
        abandoned = false;
      }
      syncField();
    },

    // The field is read one task later, when the browser has written the committed text.
    compositionend() {
      if (abandoned) {
        emptyField();
        return;
      }
      if (commitTimer) clearTimeout(commitTimer);
      commitTimer = setTimeout(() => {
        commitTimer = 0;
        if (abandoned) emptyField();
        else syncField();
      }, 0);
    },
  };
  for (const [type, listener] of Object.entries(listeners)) textSink.addEventListener(type, listener);

  return {
    cancel,
    open() {
      abandoned = false;
      emptyField();
      textSink.focus({ preventScroll: true });
    },
    close() {
      if (document.activeElement === textSink) stage.focus({ preventScroll: true });
    },
    isOpen: () => document.activeElement === textSink,
  };
}
