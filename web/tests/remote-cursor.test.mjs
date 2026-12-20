// The host cursor on the viewer: CSS names, the host's own pictures and the cursor in the video.
import assert from 'node:assert/strict';
import test from 'node:test';

import { createControlRouter } from '../src/transport/host-messages.js';
import { createCursorPictures, cursorSize, pngSize } from '../src/ui/remote-cursor.js';

const PNG = 'iVBORw0KGgo=';
const ID = '00000000000000ab';

function harness() {
  const classes = new Set();
  const stage = {
    style: { cursor: '' },
    classList: { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) },
  };
  const touch = [];
  const route = createControlRouter({
    isCurrent: () => true,
    stage,
    overlay: { setTouchCursorShape: (name) => touch.push(name) },
    getTransfer: () => ({ handleRemoteMessage() {} }),
    onSwitched() {},
  });
  const send = (message) => route({ data: JSON.stringify(message) });
  return { stage, inVideo: () => classes.has('cursor-in-video'), touch, send };
}

test('a cursor picture becomes the stage cursor and is named by id afterwards', async () => {
  const { stage, touch, send } = harness();
  await send({ type: 'cursor-image', id: ID, x: 3, y: 4, png: PNG });
  const picture = `url("data:image/png;base64,${PNG}") 3 4, default`;
  assert.equal(stage.style.cursor, picture);
  assert.deepEqual(touch, ['default']);
  await send({ type: 'cursor-shape', cursor: 'text' });
  assert.equal(stage.style.cursor, 'text');
  await send({ type: 'cursor-image', id: ID });
  assert.equal(stage.style.cursor, picture);
  // A picture never sent falls back to the default cursor.
  await send({ type: 'cursor-image', id: '00000000000000cd' });
  assert.equal(stage.style.cursor, '');
});

test('the cursor moves into the video and out of it again mid-session', async () => {
  const { stage, inVideo, send } = harness();
  await send({ type: 'cursor-image', id: ID, x: 0, y: 0, png: PNG });
  await send({ type: 'cursor-embedded', embedded: true });
  assert.equal(inVideo(), true);
  await send({ type: 'cursor-embedded', embedded: false });
  await send({ type: 'cursor-image', id: ID });
  assert.equal(inVideo(), false);
  assert.match(stage.style.cursor, /^url\("data:image\/png;base64,/);
});

test('malformed cursor pictures are refused', async () => {
  const pictures = createCursorPictures();
  assert.equal(await pictures.css({ id: 'xyz', png: PNG, x: 0, y: 0 }), null);
  assert.equal(await pictures.css({ id: ID, png: 'a"); background: red', x: 0, y: 0 }), null);
  assert.equal(await pictures.css({ id: ID, png: PNG, x: -1, y: 0 }), null);
  assert.equal(await pictures.css({ id: ID, png: PNG, x: 1.5, y: 0 }), null);
  assert.equal(await pictures.css({ id: ID, png: PNG, x: 0, y: 0, scale: 0 }), null);
  assert.equal(await pictures.css({ id: ID, png: PNG, x: 0, y: 0, scale: '2' }), null);
  assert.equal(await pictures.css({ id: ID }), null);
});

test('the oldest cursor pictures are dropped first', async () => {
  const pictures = createCursorPictures(2);
  const id = (n) => n.toString(16).padStart(16, '0');
  await pictures.css({ id: id(1), png: PNG, x: 0, y: 0 });
  await pictures.css({ id: id(2), png: PNG, x: 0, y: 0 });
  assert.ok(await pictures.css({ id: id(1) }));
  await pictures.css({ id: id(3), png: PNG, x: 0, y: 0 });
  assert.ok(await pictures.css({ id: id(1) }));
  assert.equal(await pictures.css({ id: id(2) }), null);
});

/** The start of a `width` x `height` PNG: enough for its size. */
function pngOf(width, height) {
  const bytes = Buffer.alloc(33);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(bytes);
  bytes.writeUInt32BE(13, 8);
  bytes.write('IHDR', 12, 'latin1');
  bytes.writeUInt32BE(width, 16);
  bytes.writeUInt32BE(height, 20);
  return bytes.toString('base64');
}

/** Cursor pictures whose redraws are recorded and stand in as `data:image/png;base64,W_H`. */
function recordingPictures() {
  const redraws = [];
  const pictures = createCursorPictures(64, async (src, width, height) => {
    redraws.push({ src, width, height });
    return `data:image/png;base64,${width}_${height}`;
  });
  return { pictures, redraws };
}

test('a picture size is read from its PNG header', () => {
  assert.deepEqual(pngSize(pngOf(48, 32)), { width: 48, height: 32 });
  assert.equal(pngSize(PNG), null);
  assert.equal(pngSize('AAAA'), null);
});

test('cursor pictures are shown at their size in host points', async () => {
  // Scale 1: the host's picture as it is.
  const { pictures, redraws } = recordingPictures();
  const one = pngOf(24, 24);
  assert.equal(
    await pictures.css({ id: ID, png: one, x: 4, y: 2 }),
    `url("data:image/png;base64,${one}") 4 2, default`,
  );
  assert.equal(redraws.length, 0);
  // Scale 2: a 48-pixel picture of a 24-point cursor is drawn 24 CSS pixels wide, hot spot halved.
  const two = pngOf(48, 48);
  const twice = '00000000000000c2';
  assert.equal(
    await pictures.css({ id: twice, png: two, x: 9, y: 5, scale: 2 }),
    'url("data:image/png;base64,24_24") 5 3, default',
  );
  assert.deepEqual(redraws, [{ src: `data:image/png;base64,${two}`, width: 24, height: 24 }]);
  // Named again by id: the redrawn picture, without drawing it again.
  assert.equal(await pictures.css({ id: twice }), 'url("data:image/png;base64,24_24") 5 3, default');
  assert.equal(redraws.length, 1);
  // A fractional scale: 36 pixels at 1.5 are 24 points.
  const half = pngOf(36, 30);
  assert.equal(
    await pictures.css({ id: '00000000000000f1', png: half, x: 7, y: 29, scale: 1.5 }),
    'url("data:image/png;base64,24_20") 5 19, default',
  );
  // The picture at scale 1 is still the one the host first sent.
  assert.equal(await pictures.css({ id: ID }), `url("data:image/png;base64,${one}") 4 2, default`);
});

test('cursor pictures stay within what browsers accept', () => {
  assert.deepEqual(cursorSize(256, 128, 255, 127, 1), { width: 128, height: 64, x: 127, y: 63 });
  assert.deepEqual(cursorSize(96, 96, 0, 0, 0.5), { width: 128, height: 128, x: 0, y: 0 });
  assert.deepEqual(cursorSize(3, 3, 2, 2, 4), { width: 1, height: 1, x: 0, y: 0 });
});

test('a picture that cannot be redrawn is shown as the host sent it', async () => {
  const pictures = createCursorPictures(64, async () => null);
  const two = pngOf(48, 48);
  assert.equal(
    await pictures.css({ id: ID, png: two, x: 9, y: 5, scale: 2 }),
    `url("data:image/png;base64,${two}") 9 5, default`,
  );
});

test('a cursor change while a picture is redrawn wins', async () => {
  const { stage, send } = harness();
  // The redraw needs an Image, which Node lacks: it is still pending when the shape arrives.
  globalThis.Image = class {
    set src(_) { setTimeout(() => this.onerror(), 20); }
  };
  try {
    const sent = send({ type: 'cursor-image', id: ID, x: 2, y: 2, png: pngOf(48, 48), scale: 2 });
    await send({ type: 'cursor-shape', cursor: 'text' });
    await sent;
    assert.equal(stage.style.cursor, 'text');
  } finally {
    delete globalThis.Image;
  }
});
