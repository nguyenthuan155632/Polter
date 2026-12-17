// Bit masks of the protocol's modifier byte and of the mouse `buttons` field.

export const SHIFT = 1;
export const CONTROL = 2;
const ALT = 4;
export const META = 8;

/** Caps Lock state travels in the modifier byte next to the four modifier keys. */
export const CAPS_LOCK_MASK = 16;

/** Modifier-byte mask of each modifier key code; the left and right key share one mask. */
export const MODIFIER_MASKS = Object.freeze({
  ShiftLeft: SHIFT,
  ShiftRight: SHIFT,
  ControlLeft: CONTROL,
  ControlRight: CONTROL,
  AltLeft: ALT,
  AltRight: ALT,
  MetaLeft: META,
  MetaRight: META,
});

/** `buttons` mask indexed by DOM button number: left, middle, right, back, forward. */
export const BUTTON_MASKS = Object.freeze([1, 4, 2, 8, 16]);

/** Modifier byte describing a DOM keyboard or mouse event; 0 when there is no event. */
export function eventModifierFlags(event) {
  if (!event) return 0;
  let flags = 0;
  if (event.shiftKey) flags |= SHIFT;
  if (event.ctrlKey) flags |= CONTROL;
  if (event.altKey) flags |= ALT;
  if (event.metaKey) flags |= META;
  if (event.getModifierState?.('CapsLock')) flags |= CAPS_LOCK_MASK;
  return flags;
}

/**
 * Whether a modifier byte is one of the clipboard chords: Control (with anything but Alt),
 * or Meta without Shift and without Alt.
 */
export function isClipboardChord(flags) {
  if (flags & ALT) return false;
  return Boolean(flags & CONTROL) || (flags & (META | SHIFT)) === META;
}

/** Limits a number to 0..1. */
export function clampUnit(value) {
  return Math.min(1, Math.max(0, value));
}
