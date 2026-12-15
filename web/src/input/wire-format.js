// Binary input messages sent over the 'input' and 'mouse' data channels.
// All multi-byte fields are little-endian. Coordinates are 0..65535 across the remote display.
//
//   move    (10 bytes): 0x01, modifiers, x u16, y u16, sequence u32
//   button  (11 bytes): 0x02 down | 0x03 up, modifiers, button, x u16, y u16, sequence u32
//   wheel   (15 bytes): 0x04, modifiers, flags (1 = pixel deltas, 2 = has position), x u16, y u16,
//                       dx f32, dy f32
//   key   (4 + n bytes): 0x05 down | 0x06 up, modifiers, repeat (0/1), n, UTF-8 KeyboardEvent.code
//
// Every other input event travels as JSON text on the 'input' channel.

export const OPCODE = {
  MOVE: 0x01,
  BUTTON_DOWN: 0x02,
  BUTTON_UP: 0x03,
  WHEEL: 0x04,
  KEY_DOWN: 0x05,
  KEY_UP: 0x06,
};

export const MOVE_SIZE = 10;
export const BUTTON_SIZE = 11;
export const WHEEL_SIZE = 15;
/** Key messages are written into a buffer of this size; codes are at most 255 bytes. */
export const KEY_BUFFER_SIZE = 260;

export const WHEEL_PIXEL_FLAG = 1;
export const WHEEL_POSITION_FLAG = 2;

/** Maps a 0..1 coordinate (clamped) to 0..65535. */
export const toWireCoordinate = (n) => Math.round(Math.max(0, Math.min(1, n)) * 65535);

export function writeMove(view, modifiers, x, y, sequence) {
  view.setUint8(0, OPCODE.MOVE);
  view.setUint8(1, modifiers);
  view.setUint16(2, x, true);
  view.setUint16(4, y, true);
  view.setUint32(6, sequence, true);
}

export function writeButton(view, isDown, modifiers, button, x, y, sequence) {
  view.setUint8(0, isDown ? OPCODE.BUTTON_DOWN : OPCODE.BUTTON_UP);
  view.setUint8(1, modifiers);
  view.setUint8(2, button & 0xff);
  view.setUint16(3, x, true);
  view.setUint16(5, y, true);
  view.setUint32(7, sequence, true);
}

export function writeWheel(view, modifiers, flags, x, y, dx, dy) {
  view.setUint8(0, OPCODE.WHEEL);
  view.setUint8(1, modifiers);
  view.setUint8(2, flags);
  view.setUint16(3, x, true);
  view.setUint16(5, y, true);
  view.setFloat32(7, dx, true);
  view.setFloat32(11, dy, true);
}

/**
 * Encodes a key message into `bytes` (a KEY_BUFFER_SIZE array) and returns its length,
 * or 0 when the code encodes to nothing (the header is then left untouched).
 */
export function writeKey(bytes, encoder, isDown, modifiers, repeat, code) {
  const { written } = encoder.encodeInto(code, bytes.subarray(4, 259));
  if (written === 0) return 0;
  bytes[0] = isDown ? OPCODE.KEY_DOWN : OPCODE.KEY_UP;
  bytes[1] = modifiers;
  bytes[2] = repeat ? 1 : 0;
  bytes[3] = written;
  return 4 + written;
}
