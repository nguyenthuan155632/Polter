// Turns what is typed into the hidden text sink (the field behind the on-screen keyboard)
// into remote input.
//
// Input methods that rewrite the word being typed (Vietnamese Telex/VNI, autocorrect) edit
// the field in place. The field's text is therefore kept, a copy of what the host already
// received is held beside it, and each change is sent as a difference: Backspaces for the
// part that was replaced, then the new ending.
//
// A word being composed goes out letter by letter when it is written in a script the host
// may show as it is typed (Latin with diacritics: Vietnamese and other accented languages).
// Keyboards that turn Latin keys into another script (Japanese romaji, Chinese pinyin) or
// build syllables (Korean) keep their word until it is committed, as their intermediate text
// is not what the user means to type. The field is never emptied in mid-composition: the
// input method would put its word back and it would be typed twice.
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

/** Kana, Hangul, CJK ideographs, bopomofo and their half-width forms: composed out of sight. */
const HEAVY_SCRIPT = /[\u1100-\u11ff\u2e80-\u2fdf\u3040-\u30ff\u3100-\u318f\u31a0-\u31ff\u3400-\u4dbf\u4e00-\u9fff\ua960-\ua97f\uac00-\ud7ff\uf900-\ufaff\uff65-\uffdc]/;
/** Latin letters with diacritics (ü left out, pinyin keyboards write it) and combining marks. */
const ACCENTED_LATIN = /[\u00c0-\u00db\u00dd-\u00fb\u00fd-\u024f\u1e00-\u1eff\u0300-\u036f]/;

const graphemes =
  typeof Intl?.Segmenter === 'function' ? new Intl.Segmenter(undefined, { granularity: 'grapheme' }) : null;

/**
 * Text split into the characters a user sees (a letter with its marks, an emoji sequence),
 * or into code points where the browser cannot tell clusters apart. Differences are taken at
 * these boundaries so that a character is never sent or erased in halves.
 */
export const userCharacters = (text) =>
  graphemes ? Array.from(graphemes.segment(text), ({ segment }) => segment) : Array.from(text);

/**
 * What to send to turn the host's `before` into `after`: the number of characters to erase
 * from the end and the text to type then. Both are compared in NFC, the form the host gets,
 * so that a keyboard writing a letter and its accent apart does not count as a change.
 */
export function textDifference(before, after) {
  const was = userCharacters(before.normalize('NFC'));
  const now = userCharacters(after.normalize('NFC'));
  let kept = 0;
  while (kept < was.length && kept < now.length && was[kept] === now[kept]) kept += 1;
  return { erase: was.length - kept, type: now.slice(kept).join('') };
}

/**
 * Whether the composing word goes out as it is typed. `remembered` is the last decision: a
 * word in a heavy script turns it off, a word with an accented Latin letter turns it on, and
 * any other word (plain ASCII, which romaji and pinyin start as) keeps it.
 */
export function composesLive(word, remembered) {
  if (HEAVY_SCRIPT.test(word)) return false;
  if (ACCENTED_LATIN.test(word)) return true;
  return remembered;
}

/**
 * Words go out letter by letter from the first one, except for a user of Japanese, Chinese
 * or Korean, whose keyboard composes plain letters into another script.
 */
const LIVE_FROM_THE_START = () =>
  !Array.from(globalThis.navigator?.languages ?? []).some((tag) => /^(ja|zh|ko)(-|$)/i.test(String(tag)));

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

// Signs that make shortcuts, by the key that carries them on a US keyboard. A sign from a
// key's upper row stands for its key (Command with + is Command with =, as apps expect).
const SIGN_KEYS = {
  '=': 'Equal', '+': 'Equal', '-': 'Minus', '_': 'Minus', ',': 'Comma', '.': 'Period', '/': 'Slash',
  ';': 'Semicolon', "'": 'Quote', '[': 'BracketLeft', ']': 'BracketRight', '\\': 'Backslash',
  '`': 'Backquote', ' ': 'Space',
};

/**
 * The key code a single typed character stands for in a shortcut (a letter, a digit or one
 * of the signs above), or null for anything else, which is typed as text.
 */
export function shortcutCode(character) {
  const typed = String(character ?? '');
  if (/^[a-z]$/i.test(typed)) return `Key${typed.toUpperCase()}`;
  if (/^\d$/.test(typed)) return `Digit${typed}`;
  return Object.hasOwn(SIGN_KEYS, typed) ? SIGN_KEYS[typed] : null;
}

/**
 * Wires the text sink. Plain text goes out as { type: 'text' } messages through `queue`. A
 * single letter, digit or sign typed while sticky modifiers are latched in `keys` becomes a key tap
 * instead, which is how shortcuts such as Cmd+C work from the on-screen keyboard.
 * Answers { open(), close(), isOpen(), cancel() }.
 */
export function attachTextSink({ stage, textSink, keys, queue, beforePaste, onRemoteCopy }) {
  /** Field text (without the sentinel) that the host has already received. */
  let mirrored = '';
  /** Set by cancel(): the composition in progress must not be sent when it ends. */
  let abandoned = false;
  let commitTimer = 0;
  /** True between compositionstart and compositionend. */
  let composing = false;
  /** Whether composed words are sent as they are typed (see composesLive). */
  let live = LIVE_FROM_THE_START();
  /** A composed change waiting for the end of the task, so a burst of events sends one difference. */
  let liveTimer = 0;

  const fieldText = () => {
    const content = textSink.value;
    return content.startsWith(SENTINEL) ? content.slice(SENTINEL.length) : content;
  };

  function dropLiveSend() {
    if (!liveTimer) return;
    clearTimeout(liveTimer);
    liveTimer = 0;
  }

  // The composing word goes out now, unless it is held: abandoned, a shortcut being typed
  // with sticky modifiers, or a script composed out of sight.
  function sendComposed() {
    if (abandoned || keys.sticky.size) return;
    const typed = fieldText();
    live = composesLive(typed.slice(typed.search(/\S*$/)), live);
    if (live) sendDifference(typed);
  }

  function emptyField() {
    dropLiveSend();
    mirrored = '';
    textSink.value = SENTINEL;
    if (typeof textSink.setSelectionRange === 'function') textSink.setSelectionRange(1, 1);
  }

  function cancel() {
    abandoned = true;
    // A composition cut short by the keyboard going away never ends by itself.
    composing = false;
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

  // A letter, digit or sign typed with sticky modifiers latched: tapped as a key so the host
  // sees the shortcut. Paste first syncs the clipboard; copy and cut are announced.
  function typeShortcut(character) {
    const code = shortcutCode(character);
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
    const { erase, type } = textDifference(mirrored, typed);
    for (let stale = erase; stale > 0; stale -= 1) keys.tap('Backspace');
    if (type) typeText(type);
    mirrored = typed.normalize('NFC');
  }

  function syncField() {
    dropLiveSend();
    const content = textSink.value;
    const hasSentinel = content.startsWith(SENTINEL);
    const typed = hasSentinel ? content.slice(SENTINEL.length) : content;
    // The one character added to what was typed before, while a modifier is latched, is a
    // shortcut's key; words typed earlier may still be in the field.
    if (!composing && keys.sticky.size) {
      const { erase, type } = textDifference(mirrored, typed);
      if (erase === 0 && shortcutCode(type)) {
        typeShortcut(type);
        emptyField();
        return;
      }
    }
    sendDifference(typed);
    if (composing) return;
    // An emptied field needs its sentinel back, or the next Backspace would not fire. A long
    // field is emptied when a word has just ended, since no input method will rewrite it now.
    const wordEnded = typed.length >= MIRROR_RESET_LENGTH && /\s$/.test(typed);
    if (!typed || !hasSentinel || wordEnded || typed.length >= MIRROR_HARD_LIMIT) emptyField();
  }

  // What is about to be sent goes out now, before a key that must follow it. The field is
  // left as it is: the browser may still be writing a committed word into it, and the
  // pending commit reads it again afterwards.
  function flush() {
    if (abandoned) {
      dropLiveSend();
      return;
    }
    if (liveTimer) {
      dropLiveSend();
      sendComposed();
    }
    if (commitTimer && !(keys.sticky.size && !mirrored)) sendDifference(fieldText());
  }

  function close() {
    if (document.activeElement === textSink) stage.focus({ preventScroll: true });
  }

  const resume = () => {
    abandoned = false;
  };

  const listeners = {
    focus: resume,
    compositionstart() {
      composing = true;
      resume();
    },
    blur: cancel,

    beforeinput(event) {
      if (event.isComposing) return;
      const key = EDIT_KEYS[event.inputType];
      if (!key) return;
      flush();
      // With mirrored text in the field, Backspace edits the field and the input event sends
      // the difference. Only when there is nothing to edit is the key itself tapped.
      if (key === 'Backspace' && mirrored) return;
      if (!event.cancelable) return;
      event.preventDefault();
      // Enter ends the line being typed, so the keyboard is put away to show the result.
      // With a modifier latched (Shift+Enter for a new line) typing goes on.
      const done = key === 'Enter' && !keys.sticky.size;
      if (key === 'Enter') emptyField();
      keys.tap(key);
      if (done) close();
    },

    input(event) {
      if (event.isComposing) {
        liveTimer ||= setTimeout(() => {
          liveTimer = 0;
          sendComposed();
        }, 0);
        return;
      }
      // Plain input outside a composition: one left open (its end never came) is over.
      if (!COMPOSITION_INPUT_TYPES.has(event.inputType)) composing = false;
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
      composing = false;
      dropLiveSend();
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
    /** Sends what is still waiting in the field; called before a key from elsewhere goes out. */
    flush,
    /** Types `text` from elsewhere (not the field) after what the field still holds. */
    type(text) {
      flush();
      typeText(text);
    },
    open() {
      abandoned = false;
      emptyField();
      textSink.focus({ preventScroll: true });
    },
    close,
    isOpen: () => document.activeElement === textSink,
  };
}
