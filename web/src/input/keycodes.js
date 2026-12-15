// Modifier and mouse button bit masks shared by the input modules and the host protocol.

/** Modifier bit of each modifier key code: Shift 1, Control 2, Alt 4, Meta 8. */
export const MODIFIER_BITS = {
  ShiftLeft: 1,
  ShiftRight: 1,
  ControlLeft: 2,
  ControlRight: 2,
  AltLeft: 4,
  AltRight: 4,
  MetaLeft: 8,
  MetaRight: 8,
};

/** Caps Lock flag in the modifier byte. */
export const CAPS_LOCK_FLAG = 16;

/** `buttons` bit of each DOM mouse button index (0 left, 1 middle, 2 right, 3 back, 4 forward). */
export const BUTTON_BITS = [1, 4, 2, 8, 16];

/** Modifier byte of a DOM keyboard or mouse event: Shift 1, Control 2, Alt 4, Meta 8, Caps Lock 16. */
export function eventModifierFlags(event) {
  return (
    (event?.shiftKey ? 1 : 0) |
    (event?.ctrlKey ? 2 : 0) |
    (event?.altKey ? 4 : 0) |
    (event?.metaKey ? 8 : 0) |
    (event?.getModifierState?.('CapsLock') ? CAPS_LOCK_FLAG : 0)
  );
}

/** Clamps a number to the unit interval. */
export const clampUnit = (n) => Math.max(0, Math.min(1, n));
