// Sending photos from the phone: quoting, the host's answer, waiting for the session and the
// picker, with a fake upload and a fake clock.
import assert from 'node:assert/strict';
import test from 'node:test';

const { absolutePathOf, attachPhotoPicker, createPhotoSender, shellQuote } = await import('../src/transfer/photo-send.js');
const { t } = await import('../src/i18n/translate.js');

test('paths are quoted for a POSIX shell', () => {
  assert.equal(shellQuote('/Users/me/Downloads/IMG_0001.jpg'), '/Users/me/Downloads/IMG_0001.jpg');
  assert.equal(shellQuote('/Users/me/Downloads/IMG 0001 (1).jpg'), "'/Users/me/Downloads/IMG 0001 (1).jpg'");
  assert.equal(shellQuote("/Users/me/Downloads/it's.jpg"), "'/Users/me/Downloads/it'\\''s.jpg'");
  assert.equal(shellQuote('/Users/me/Downloads/ảnh đẹp.jpg'), "'/Users/me/Downloads/ảnh đẹp.jpg'");
  assert.equal(shellQuote('/Users/me/Downloads/ảnh.jpg'), "'/Users/me/Downloads/ảnh.jpg'", 'non-ASCII is quoted');
  // Characters a shell would expand or act on stay literal inside single quotes.
  for (const name of ['$(rm -rf ~).jpg', '`id`.jpg', 'a;b.jpg', 'a&b|c.jpg', '*.jpg', '!x.jpg', 'a"b.jpg', '~x.jpg', 'a\\b.jpg']) {
    assert.equal(shellQuote(`/d/${name}`), `'/d/${name}'`, name);
  }
  // A line break or other control character would run the line: never typed.
  assert.equal(shellQuote('/d/a\nb.jpg'), null);
  assert.equal(shellQuote('/d/a\rb.jpg'), null);
  assert.equal(shellQuote('/d/a\u0000b.jpg'), null);
  assert.equal(shellQuote('/d/a\u009bb.jpg'), null);
  assert.equal(shellQuote(''), null);
  assert.equal(shellQuote(undefined), null);
  // Windows hosts: double quotes when needed.
  assert.equal(shellQuote('C:\\Users\\me\\Downloads\\IMG 1.jpg', 'windows'), '"C:\\Users\\me\\Downloads\\IMG 1.jpg"');
  assert.equal(shellQuote('C:\\Users\\me\\Downloads\\IMG_1.jpg', 'windows'), 'C:\\Users\\me\\Downloads\\IMG_1.jpg');
});

test('only an absolute path from the host is used', () => {
  assert.equal(absolutePathOf({ path: 'IMG.jpg', absolutePath: '/Users/me/Downloads/IMG.jpg' }), '/Users/me/Downloads/IMG.jpg');
  assert.equal(absolutePathOf({ path: '/Users/me/Downloads/IMG.jpg' }), '/Users/me/Downloads/IMG.jpg');
  assert.equal(absolutePathOf({ name: 'IMG.jpg', path: 'IMG.jpg' }), null, 'an older host');
  assert.equal(absolutePathOf({ absolutePath: '../IMG.jpg', path: 'xfer-1/IMG.jpg' }), null);
  assert.equal(absolutePathOf({ absolutePath: 'C:\\Users\\me\\Downloads\\IMG.jpg' }), 'C:\\Users\\me\\Downloads\\IMG.jpg');
  assert.equal(absolutePathOf(null), null);
});

/** A sender with a scriptable host, session and clock. */
function harness({ answers = {}, failing = new Set(), ready = true } = {}) {
  const log = [];
  const toasts = [];
  const uploads = [];
  const state = { ready, shown: { displayId: '1', windowId: '77' }, elapsed: 0 };
  const sender = createPhotoSender({
    flushTyping: () => log.push('flush'),
    typeText: (text) => log.push(['type', text]),
    currentTarget: () => ({ ...state.shown }),
    stillShows: (target) => target.windowId === state.shown.windowId && target.displayId === state.shown.displayId,
    inputReady: () => (typeof state.ready === 'function' ? state.ready(state.elapsed) : state.ready),
    showToast: (text, options) => toasts.push([text, options?.autoHideMs ?? null]),
    async upload(entry) {
      uploads.push(entry);
      entry.onProgress?.(entry.file.size / 2);
      await Promise.resolve();
      if (failing.has(entry.file.name)) throw new Error('The disk is full.');
      return answers[entry.file.name] ?? { name: entry.file.name, path: entry.file.name, absolutePath: `/Users/me/Downloads/${entry.file.name}` };
    },
    async wait(ms) {
      state.elapsed += ms;
    },
  });
  return { sender, log, toasts, uploads, state };
}

const photo = (name, size = 1000) => ({ name, size, type: 'image/jpeg' });

test('a photo goes to Downloads and its quoted path is typed with a space, no Enter', async () => {
  const h = harness();
  const target = h.sender.prepare();
  assert.deepEqual(h.log, ['flush'], 'the word being typed goes out before the picker opens');
  const result = await h.sender.send([photo('IMG 1.jpg')], target);
  assert.equal(result.typed, true);
  assert.equal(h.uploads[0].destination, 'downloads');
  assert.deepEqual(h.log.at(-1), ['type', "'/Users/me/Downloads/IMG 1.jpg' "]);
  assert.ok(!h.log.at(-1)[1].includes('\n'));
  assert.equal(h.toasts[0][0], t('photo.sending', { n: 1, count: 1, percent: 0 }));
  assert.ok(h.toasts.some(([text]) => text === t('photo.sending', { n: 1, count: 1, percent: 50 })), 'progress shown');
  assert.deepEqual(h.toasts.at(-1), [t('photo.typed', { count: 1 }), 3000]);
});

test('several photos type several paths in the order picked', async () => {
  const h = harness({ answers: { 'b.jpg': { absolutePath: '/Users/me/Downloads/b (1).jpg' } } });
  const target = h.sender.prepare();
  await h.sender.send([photo('a.jpg'), photo('b.jpg'), photo("c'.jpg")], target);
  assert.deepEqual(h.log.filter((entry) => entry[0] === 'type'), [
    ['type', "/Users/me/Downloads/a.jpg '/Users/me/Downloads/b (1).jpg' '/Users/me/Downloads/c'\\''.jpg' "],
  ]);
  assert.equal(h.uploads.length, 3);
});

test('the paths wait for the session to come back after the picker', async () => {
  // The picker hid the page; the session reconnects after 3 s.
  const h = harness({ ready: (elapsed) => elapsed >= 3000 });
  const target = h.sender.prepare();
  const result = await h.sender.send([photo('a.jpg')], target);
  assert.equal(result.typed, true);
  assert.ok(h.state.elapsed >= 3000);
  assert.deepEqual(h.log.at(-1), ['type', '/Users/me/Downloads/a.jpg ']);
});

test('nothing is typed when the view moved elsewhere or the session never returns', async () => {
  const moved = harness({ ready: false });
  const target = moved.sender.prepare();
  moved.state.shown = { displayId: '1', windowId: null };
  const result = await moved.sender.send([photo('a.jpg')], target);
  assert.equal(result.typed, false);
  assert.equal(moved.log.filter((entry) => entry[0] === 'type').length, 0);
  assert.deepEqual(moved.toasts.at(-1), [t('photo.notTyped'), 6000]);

  const lost = harness({ ready: false });
  const lostResult = await lost.sender.send([photo('a.jpg')], lost.sender.prepare());
  assert.equal(lostResult.typed, false);
  assert.ok(lost.state.elapsed >= 20_000, 'gave up after the wait');
  assert.equal(lost.log.filter((entry) => entry[0] === 'type').length, 0);
});

test('a host without the absolute path saves the photo but types nothing', async () => {
  const h = harness({ answers: { 'a.jpg': { name: 'a.jpg', path: 'a.jpg' } } });
  const result = await h.sender.send([photo('a.jpg')], h.sender.prepare());
  assert.equal(result.typed, false);
  assert.equal(h.log.filter((entry) => entry[0] === 'type').length, 0, 'a relative path is never typed');
  assert.deepEqual(h.toasts.at(-1), [t('photo.noPath'), 6000]);
});

test('a failed upload is reported; the others are still typed', async () => {
  const h = harness({ failing: new Set(['b.jpg']) });
  const result = await h.sender.send([photo('a.jpg'), photo('b.jpg')], h.sender.prepare());
  assert.deepEqual(result.saved, ['/Users/me/Downloads/a.jpg']);
  assert.deepEqual(h.log.at(-1), ['type', '/Users/me/Downloads/a.jpg ']);
  assert.deepEqual(h.toasts.at(-1), [t('photo.failed', { error: 'The disk is full.' }), 6000]);
});

test('a path with a control character is not typed', async () => {
  const h = harness({ answers: { 'a.jpg': { absolutePath: '/Users/me/Downloads/a\n.jpg' } } });
  const result = await h.sender.send([photo('a.jpg')], h.sender.prepare());
  assert.equal(result.typed, false);
  assert.deepEqual(h.toasts.at(-1), [t('photo.noPath'), 6000]);
});

test('batches picked one after the other are typed in that order', async () => {
  const h = harness();
  const target = h.sender.prepare();
  const first = h.sender.send([photo('a.jpg')], target);
  const second = h.sender.send([photo('b.jpg')], target);
  await Promise.all([first, second]);
  assert.deepEqual(h.log.filter((entry) => entry[0] === 'type').map((entry) => entry[1]), [
    '/Users/me/Downloads/a.jpg ',
    '/Users/me/Downloads/b.jpg ',
  ]);
});

test('the picker accepts images, offers the camera, and sends what was picked', async () => {
  const saved = globalThis.document;
  const appended = [];
  const listeners = {};
  globalThis.document = {
    body: { append: (node) => appended.push(node) },
    createElement: () => ({
      clicks: 0,
      addEventListener: (type, fn) => (listeners[type] = fn),
      click() {
        this.clicks += 1;
      },
    }),
  };
  try {
    const sent = [];
    const picker = attachPhotoPicker({
      prepare: () => ({ displayId: '1', windowId: '77' }),
      send: (files, target) => sent.push([files.map((file) => file.name), target]),
    });
    const [input] = appended;
    assert.equal(input.type, 'file');
    assert.equal(input.accept, 'image/*');
    assert.equal(input.multiple, true);
    assert.equal('capture' in input, false, 'capture would leave out the gallery');
    picker.open();
    assert.equal(input.clicks, 1);
    input.files = [photo('a.jpg'), photo('b.jpg')];
    input.value = 'C:\\fakepath\\a.jpg';
    listeners.change();
    assert.deepEqual(sent, [[['a.jpg', 'b.jpg'], { displayId: '1', windowId: '77' }]]);
    assert.equal(input.value, '', 'the same photo can be picked again');
  } finally {
    globalThis.document = saved;
  }
});
