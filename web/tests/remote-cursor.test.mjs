// The host cursor on the viewer: CSS names, the host's own pictures and the cursor in the video.
import assert from 'node:assert/strict';
import test from 'node:test';

import { createControlRouter } from '../src/transport/host-messages.js';
import { createCursorPictures } from '../src/ui/remote-cursor.js';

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

test('malformed cursor pictures are refused', () => {
  const pictures = createCursorPictures();
  assert.equal(pictures.css({ id: 'xyz', png: PNG, x: 0, y: 0 }), null);
  assert.equal(pictures.css({ id: ID, png: 'a"); background: red', x: 0, y: 0 }), null);
  assert.equal(pictures.css({ id: ID, png: PNG, x: -1, y: 0 }), null);
  assert.equal(pictures.css({ id: ID, png: PNG, x: 1.5, y: 0 }), null);
  assert.equal(pictures.css({ id: ID }), null);
});

test('the oldest cursor pictures are dropped first', () => {
  const pictures = createCursorPictures(2);
  const id = (n) => n.toString(16).padStart(16, '0');
  pictures.css({ id: id(1), png: PNG, x: 0, y: 0 });
  pictures.css({ id: id(2), png: PNG, x: 0, y: 0 });
  assert.ok(pictures.css({ id: id(1) }));
  pictures.css({ id: id(3), png: PNG, x: 0, y: 0 });
  assert.ok(pictures.css({ id: id(1) }));
  assert.equal(pictures.css({ id: id(2) }), null);
});
