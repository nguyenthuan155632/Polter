// The window switcher of touch screens and its previews, on a small fake page.
import assert from 'node:assert/strict';
import test from 'node:test';

// ---- A small page --------------------------------------------------------------------------

function fakeElement(tag = 'div') {
  const attributes = new Map();
  const classes = new Set();
  const listeners = new Map();
  const element = {
    tagName: tag.toUpperCase(),
    children: [],
    hidden: false,
    textContent: '',
    style: {},
    parent: null,
    set className(value) {
      classes.clear();
      for (const name of String(value).split(/\s+/).filter(Boolean)) classes.add(name);
    },
    get className() {
      return [...classes].join(' ');
    },
    classList: {
      add: (...names) => names.forEach((name) => classes.add(name)),
      remove: (...names) => names.forEach((name) => classes.delete(name)),
      contains: (name) => classes.has(name),
    },
    setAttribute: (name, value) => attributes.set(name, String(value)),
    getAttribute: (name) => attributes.get(name) ?? null,
    addEventListener(type, listener) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(listener);
    },
    dispatch(type, extra = {}) {
      const event = {
        type,
        cancelable: true,
        defaultPrevented: false,
        propagationStopped: false,
        preventDefault() {
          this.defaultPrevented = true;
        },
        stopPropagation() {
          this.propagationStopped = true;
        },
        ...extra,
      };
      for (const listener of listeners.get(type) ?? []) listener(event);
      return event;
    },
    append(...nodes) {
      for (const node of nodes) node.parent = element;
      element.children.push(...nodes);
    },
    replaceChildren(...nodes) {
      element.children = [];
      element.append(...nodes);
    },
    focus() {
      globalThis.document.activeElement = element;
    },
    all() {
      return element.children.flatMap((child) => [child, ...child.all()]);
    },
    querySelectorAll(selector) {
      return element.all().filter((node) => matches(node, selector));
    },
    querySelector(selector) {
      return element.querySelectorAll(selector)[0] ?? null;
    },
    text() {
      return [element.textContent, ...element.children.map((child) => child.text())].filter(Boolean).join(' ');
    },
  };
  return element;
}

function matches(node, selector) {
  if (selector.startsWith('.')) return node.classList.contains(selector.slice(1));
  return node.tagName === selector.toUpperCase();
}

const elements = new Map();
function installPage() {
  elements.clear();
  globalThis.document = {
    activeElement: null,
    documentElement: { lang: 'en' },
    createElement: (tag) => fakeElement(tag),
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, fakeElement(id === 'pad-windows-button' ? 'button' : 'div'));
      return elements.get(id);
    },
    addEventListener() {},
  };
  const listeners = {};
  globalThis.window = {
    devicePixelRatio: 3,
    addEventListener: (type, listener) => (listeners[type] = listener),
    fire: (type) => listeners[type]?.(),
  };
}
installPage();

const { mountWindowStack, previewShape, PREVIEW_BOX } = await import('../src/ui/touch-controls/window-stack.js');
const { ThumbnailLoader, thumbnailWidth, thumbnailPath, THUMBNAIL_PARALLEL } = await import('../src/ui/touch-controls/thumbnail-loader.js');
const { t } = await import('../src/i18n/translate.js');

const DISPLAYS = [
  { id: '1', name: 'Built-in', width: 1512, height: 982, pixelWidth: 3024, pixelHeight: 1964 },
  { id: '2', name: 'Studio', width: 2560, height: 1440, pixelWidth: 5120, pixelHeight: 2880 },
];
const GHOSTTY_FRONT = { id: '77', app: 'Ghostty', title: '~/work', width: 1200, height: 800, displayId: '1' };
const GHOSTTY_BACK = { id: '78', app: 'Ghostty', title: '~/notes', width: 800, height: 1200, displayId: '1' };
const SAFARI = { id: '90', app: 'Safari', title: 'Docs', width: 1400, height: 900, displayId: '2' };

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

/** A switcher with a scriptable host, page state and picker. */
function stackHarness({ windows = [GHOSTTY_FRONT, GHOSTTY_BACK, SAFARI], host = {}, shown = { window: GHOSTTY_FRONT, display: DISPLAYS[0] }, listWindows, newLoader, observe, pickWindow, isPickingWindow } = {}) {
  installPage();
  const state = { ...shown };
  const picked = [];
  const input = { released: 0, sent: [], releaseAll() { this.released += 1; } };
  const stage = fakeElement();
  let lists = 0;
  const stack = mountWindowStack({
    getHost: () => ({ windowSharing: true, displays: DISPLAYS, ...host }),
    getWindow: () => state.window,
    getDisplay: () => state.display,
    selectWindow: (row) => picked.push(['window', row.id]),
    selectDisplay: (display, push) => picked.push(['display', display.id, push]),
    pickWindow,
    isPickingWindow,
    input,
    stage,
    listWindows: listWindows ?? (async () => {
      lists += 1;
      return windows;
    }),
    newLoader,
    observe,
  });
  const button = document.getElementById('pad-windows-button');
  const shell = document.getElementById('app-shell');
  const [scrim, sheet] = shell.children;
  const cards = () => sheet.querySelectorAll('button');
  const names = () => cards().map((card) => card.text());
  return { stack, state, picked, input, stage, button, scrim, sheet, cards, names, lists: () => lists };
}

// ---- The button ----------------------------------------------------------------------------

test('the button shows beside a shown mouse pad on hosts that share windows', () => {
  const page = stackHarness();
  page.stack.refresh(true);
  assert.equal(page.button.hidden, false);
  assert.equal(page.button.getAttribute('aria-expanded'), 'false');
  assert.equal(page.button.getAttribute('aria-controls'), 'window-stack');
  page.stack.refresh(false);
  assert.equal(page.button.hidden, true, 'hidden with the pad');
  const without = stackHarness({ host: { windowSharing: false } });
  without.stack.refresh(true);
  assert.equal(without.button.hidden, true, 'hosts without window sharing');
});

// ---- Opening, order and marks ------------------------------------------------------------------

test('opening shows at once, then one card per window, front first, and the displays last', async () => {
  let answer;
  const page = stackHarness({ listWindows: () => new Promise((resolve) => (answer = resolve)) });
  page.stack.open();
  assert.equal(page.sheet.hidden, false);
  assert.equal(page.scrim.hidden, false);
  assert.equal(page.button.getAttribute('aria-expanded'), 'true');
  assert.equal(page.sheet.getAttribute('role'), 'dialog');
  assert.equal(page.sheet.getAttribute('aria-label'), t('stack.label'));
  assert.ok(page.sheet.text().includes(t('windows.loading')), 'a loading line at once');
  assert.equal(page.cards().length, 2, 'the display cards are there at once');
  assert.equal(page.input.released, 1, 'nothing stays held while the stack has the focus');

  answer([GHOSTTY_FRONT, GHOSTTY_BACK, SAFARI]);
  await settle();
  const names = page.names();
  assert.equal(names.length, 5);
  assert.ok(names[0].startsWith('Ghostty ~/work'), 'the front window first (drawn nearest the thumb)');
  assert.ok(names[1].startsWith('Ghostty ~/notes'), 'two windows of one app told apart by title');
  assert.ok(names[2].startsWith('Safari Docs'));
  assert.ok(names[3].startsWith(`${t('stack.wholeDisplay')} Built-in`));
  assert.ok(names[4].startsWith(`${t('stack.wholeDisplay')} Studio`));
  const [front] = page.cards();
  assert.equal(front.getAttribute('aria-current'), 'true', 'the shared window is marked');
  assert.ok(front.text().includes(t('stack.shown')));
  assert.equal(page.cards().filter((card) => card.getAttribute('aria-current')).length, 1);
  assert.equal(document.activeElement, front, 'the focus moves into the stack');
});

test('a window shared under an earlier tab id is still marked; with no window, the display is', async () => {
  const page = stackHarness({ shown: { window: { ...GHOSTTY_BACK, id: '79', previousIds: ['78'] }, display: DISPLAYS[0] }, windows: [GHOSTTY_FRONT, GHOSTTY_BACK] });
  await page.stack.open();
  assert.deepEqual(page.cards().map((card) => card.getAttribute('aria-current')), [null, 'true', null, null]);
  page.stack.close();
  page.state.window = null;
  page.state.display = DISPLAYS[1];
  await page.stack.open();
  assert.deepEqual(page.cards().map((card) => card.getAttribute('aria-current')), [null, null, null, 'true']);
});

// ---- Switching ---------------------------------------------------------------------------------

test('a tap on a card switches through the picker and closes the stack', async () => {
  const page = stackHarness();
  await page.stack.open();
  page.cards()[2].onclick();
  assert.deepEqual(page.picked, [['window', '90']]);
  assert.equal(page.stack.isOpen(), false);

  await page.stack.open();
  page.cards()[0].onclick();
  assert.deepEqual(page.picked, [['window', '90']], 'the shared window again: only closes');
  assert.equal(page.stack.isOpen(), false);

  await page.stack.open();
  page.cards()[4].onclick();
  assert.deepEqual(page.picked.at(-1), ['display', '2', true], 'selectDisplay, which forgets the remembered window');

  page.state.window = null;
  page.state.display = DISPLAYS[0];
  await page.stack.open();
  page.cards()[3].onclick();
  assert.equal(page.picked.length, 2, 'the display already shown: only closes');
  assert.equal(page.stack.isOpen(), false);
});

// ---- Closing, and nothing reaching the host --------------------------------------------------

test('a tap outside closes the stack and goes no further', async () => {
  const page = stackHarness();
  await page.stack.open();
  const start = page.scrim.dispatch('touchstart');
  assert.ok(start.defaultPrevented, 'no mouse events are made up from the touch');
  assert.equal(page.stack.isOpen(), true, 'still open while the finger is down');
  const end = page.scrim.dispatch('touchend');
  assert.ok(end.defaultPrevented && end.propagationStopped);
  assert.equal(page.stack.isOpen(), false);
  assert.equal(page.picked.length, 0);
  assert.deepEqual(page.input.sent, [], 'no input to the host');
  assert.equal(document.activeElement, page.stage, 'the focus goes back to the stage');
  assert.equal(page.scrim.hidden, true);

  await page.stack.open();
  assert.ok(page.scrim.dispatch('mousedown').defaultPrevented);
  assert.equal(page.stack.isOpen(), false, 'a mouse press outside too');

  await page.stack.open();
  page.button.onclick();
  assert.equal(page.stack.isOpen(), false, 'the button closes it');
  page.button.onclick();
  await settle();
  assert.equal(page.stack.isOpen(), true, 'and opens it');
  const escape = page.sheet.dispatch('keydown', { key: 'Escape' });
  assert.ok(escape.defaultPrevented);
  assert.equal(page.stack.isOpen(), false, 'Escape closes it');

  await page.stack.open();
  page.stack.refresh(false);
  assert.equal(page.stack.isOpen(), false, 'the pad going away closes it');

  await page.stack.open();
  window.fire('popstate');
  assert.equal(page.stack.isOpen(), false, 'going back closes it');
});

test('the focus stays in the stack while it is open', async () => {
  const page = stackHarness();
  await page.stack.open();
  const cards = page.cards();
  cards.at(-1).focus();
  page.sheet.dispatch('keydown', { key: 'Tab' });
  assert.equal(document.activeElement, cards[0]);
  page.sheet.dispatch('keydown', { key: 'Tab', shiftKey: true });
  assert.equal(document.activeElement, cards.at(-1));
});

// ---- Lists, errors, late answers ---------------------------------------------------------------

test('the list is read afresh at every opening; empty and failing lists still offer the displays', async () => {
  const page = stackHarness({ windows: [] });
  await page.stack.open();
  assert.ok(page.sheet.text().includes(t('windows.none')));
  assert.equal(page.cards().length, 2);
  page.stack.close();
  await page.stack.open();
  assert.equal(page.lists(), 2);

  const failing = stackHarness({ listWindows: async () => {
    throw new Error('The host is busy.');
  } });
  await failing.stack.open();
  assert.ok(failing.sheet.text().includes(t('stack.failed', { error: 'The host is busy.' })));
  assert.equal(failing.cards().length, 2, 'the whole display can still be chosen');
});

test('a list that arrives after the stack closed is dropped', async () => {
  let answer;
  const page = stackHarness({ listWindows: () => new Promise((resolve) => (answer = resolve)) });
  page.stack.open();
  page.stack.close();
  answer([GHOSTTY_FRONT]);
  await settle();
  assert.equal(page.stack.isOpen(), false);
  assert.equal(page.sheet.children[0].children.length, 0);
});

// ---- Previews --------------------------------------------------------------------------------

/** A host drawing previews: each request waits until settled with ok(path) or fail(path, status). */
function previewHost() {
  const asked = [];
  const urls = { made: [], revoked: [] };
  const fetchImage = (path, signal) =>
    new Promise((resolve, reject) => {
      const request = { path, signal, resolve, reject };
      asked.push(request);
      signal.addEventListener('abort', () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' })));
    });
  const newLoader = () =>
    new ThumbnailLoader({
      fetchImage,
      createUrl: (blob) => {
        const url = `blob:${blob}`;
        urls.made.push(url);
        return url;
      },
      revokeUrl: (url) => urls.revoked.push(url),
    });
  const running = () => asked.filter((request) => !request.done && !request.signal.aborted);
  const settleRequest = async (path, status) => {
    const request = asked.find((item) => item.path.startsWith(path) && !item.done);
    request.done = true;
    if (status) request.reject(Object.assign(new Error('no'), { status }));
    else request.resolve(request.path);
    await settle();
  };
  return { asked, urls, newLoader, running, settleRequest };
}

test('cards show a placeholder of the window\'s shape at once, the picture fades in, and failures stay text cards', async () => {
  const host = previewHost();
  let visible = null;
  const page = stackHarness({
    host: { windowThumbnails: true },
    newLoader: host.newLoader,
    observe: (cards, root, onVisible) => {
      visible = { cards, onVisible };
      return () => {};
    },
  });
  await page.stack.open();
  const cards = page.cards().slice(0, 3);
  const shapes = cards.map((card) => card.querySelector('.stack-shape'));
  assert.deepEqual(shapes.map((shape) => [shape.style.width, shape.style.height]), [['88px', '59px'], ['40px', '60px'], ['88px', '57px']], 'the window\'s shape');
  assert.ok(shapes.every((shape) => shape.parent.classList.contains('stack-preview')), 'all in boxes of one size');
  assert.equal(host.asked.length, 0, 'nothing asked before a card is in sight');

  visible.cards.forEach((card) => visible.onVisible(card));
  assert.equal(host.running().length, THUMBNAIL_PARALLEL, 'two at a time');
  assert.deepEqual(host.asked.map((request) => request.path), [
    thumbnailPath('77', thumbnailWidth(88, 3)),
    thumbnailPath('78', thumbnailWidth(40, 3)),
  ], 'front window first, at this screen\'s pixels');

  await host.settleRequest('/api/windows/77/', 0);
  const picture = shapes[0].querySelector('img');
  assert.ok(picture, 'the picture is put in');
  assert.equal(shapes[0].classList.contains('loaded'), false, 'shown only once decoded');
  picture.onload();
  assert.equal(shapes[0].classList.contains('loaded'), true, 'then faded in');
  assert.equal(host.asked.length, 3, 'the next one starts');

  await host.settleRequest('/api/windows/78/', 404);
  assert.equal(shapes[1].classList.contains('missing'), true, 'a window gone: a finished text card');
  await host.settleRequest('/api/windows/90/', 503);
  assert.equal(shapes[2].classList.contains('missing'), true, 'no preview now: the same');
  assert.equal(page.cards()[3].querySelector('.stack-preview'), null, 'whole displays have none');
});

test('closing cancels the previews under way and releases the pictures; nothing is stored', async () => {
  const host = previewHost();
  const page = stackHarness({ host: { windowThumbnails: true }, newLoader: host.newLoader });
  await page.stack.open();
  assert.equal(host.asked.length, 2, 'without an observer every card counts as in sight');
  await host.settleRequest('/api/windows/77/', 0);
  assert.equal(host.urls.made.length, 1);
  const underWay = host.running();
  page.stack.close();
  assert.ok(underWay.every((request) => request.signal.aborted), 'cancelled');
  assert.deepEqual(host.urls.revoked, host.urls.made, 'object URLs released');
  await settle();
  assert.equal(host.asked.length, 3, 'nothing more after closing');

  // The next opening asks again: nothing was kept.
  await page.stack.open();
  assert.equal(host.asked.length, 5);
});

test('hosts without previews get text cards', async () => {
  const host = previewHost();
  const page = stackHarness({ newLoader: host.newLoader });
  await page.stack.open();
  assert.equal(page.sheet.querySelector('.stack-preview'), null);
  assert.equal(host.asked.length, 0);
});

test('the loader: request limit, order by rank, one request per picture', async () => {
  const host = previewHost();
  const loader = host.newLoader();
  const shown = [];
  for (const rank of [3, 0, 2, 1]) loader.want(rank, `/p/${rank}`, (url) => shown.push(url));
  loader.want(0, '/p/0', () => {});
  assert.deepEqual(host.asked.map((request) => request.path), ['/p/3', '/p/0'], 'the first two start at once');
  assert.equal(loader.running, 2);
  await host.settleRequest('/p/3', 0);
  await host.settleRequest('/p/0', 0);
  assert.deepEqual(host.asked.map((request) => request.path), ['/p/3', '/p/0', '/p/1', '/p/2'], 'then by rank');
  assert.equal(host.asked.length, 4, 'a picture asked for twice is fetched once');
  assert.deepEqual(shown, ['blob:/p/3', 'blob:/p/0']);
  loader.close();
  loader.want(5, '/p/5', () => {});
  assert.equal(host.asked.length, 4, 'nothing after closing');
});

test('preview sizes: the window\'s shape in the box, widths the host draws', () => {
  assert.deepEqual(previewShape({ width: 1200, height: 800 }), { width: 88, height: 59 });
  assert.deepEqual(previewShape({ width: 390, height: 844 }), { width: 28, height: 60 });
  assert.deepEqual(previewShape({ width: 0, height: 0 }), PREVIEW_BOX);
  assert.equal(thumbnailWidth(88, 3), 264);
  assert.equal(thumbnailWidth(20, 1), 120, 'at least 120');
  assert.equal(thumbnailWidth(400, 3), 640, 'at most 640');
  assert.equal(thumbnailPath('a b', 264), '/api/windows/a%20b/thumbnail?width=264');
});

// ---- Hosts where the window is chosen at the computer ------------------------------------------

/** A pick that the test settles: `settle(shown)` answers it; `waiting` while it runs. */
function heldPick() {
  const pick = { calls: 0, waiting: false };
  pick.run = () => {
    pick.calls += 1;
    pick.waiting = true;
    return new Promise((resolve) => {
      pick.settle = (shown) => {
        pick.waiting = false;
        resolve(shown);
      };
    });
  };
  return pick;
}

test('a picker host gets one card to choose at the computer instead of the windows', async () => {
  const pick = heldPick();
  const page = stackHarness({
    host: { windowPicker: true },
    shown: { window: null, display: DISPLAYS[0] },
    pickWindow: pick.run,
    isPickingWindow: () => pick.waiting,
  });
  page.button.onclick();
  await settle();
  assert.equal(page.lists(), 0, 'no window list is read');
  assert.deepEqual(page.names(), [
    `${t('windows.pick')} ${t('windows.pickNote')}`,
    `${t('stack.wholeDisplay')} Built-in ${t('stack.shown')}`,
    `${t('stack.wholeDisplay')} Studio`,
  ]);
  assert.equal(page.sheet.text().includes(t('windows.none')), false);
  assert.equal(document.activeElement, page.cards()[1], 'the shown display has the focus, as in a list');

  page.cards()[0].onclick();
  assert.equal(pick.calls, 1);
  assert.equal(page.stack.isOpen(), true, 'the stack waits with the person at the computer');
  const [waiting] = page.cards();
  assert.equal(waiting.disabled, true);
  assert.equal(waiting.getAttribute('aria-busy'), 'true');
  assert.ok(waiting.text().includes(t('windows.picking')));
  waiting.onclick();
  assert.equal(pick.calls, 1, 'no second dialog while one waits');

  pick.settle(false);
  await settle();
  assert.equal(page.stack.isOpen(), true, 'refused: the card is offered again');
  assert.equal(page.cards()[0].disabled, false);
  page.cards()[0].onclick();
  pick.settle(true);
  await settle();
  assert.equal(page.stack.isOpen(), false, 'shared: the stack closes');
  assert.deepEqual(page.picked, [], 'the picker itself switches');
});

test('a picker host marks the picked window shown, with its view-only note', async () => {
  const shared = { id: 'portal-3', app: '', title: '', width: 1280, height: 720, picked: true, viewOnly: true };
  const page = stackHarness({
    host: { windowPicker: true },
    shown: { window: shared, display: DISPLAYS[0] },
    pickWindow: async () => true,
  });
  page.button.onclick();
  await settle();
  assert.deepEqual(page.names(), [
    `${t('windows.picked')} ${t('windows.viewOnly')} ${t('stack.shown')}`,
    `${t('windows.pick')} ${t('windows.pickNote')}`,
    `${t('stack.wholeDisplay')} Built-in`,
    `${t('stack.wholeDisplay')} Studio`,
  ]);
  assert.equal(document.activeElement, page.cards()[0]);
  page.cards()[0].onclick();
  assert.equal(page.stack.isOpen(), false);
  assert.deepEqual(page.picked, [], 'the shown window is not shared again');
});

test('a pick still waiting when the stack opens shows as waiting; its outcome reaches only an open stack', async () => {
  const pick = heldPick();
  const page = stackHarness({
    host: { windowPicker: true },
    shown: { window: null, display: DISPLAYS[0] },
    pickWindow: pick.run,
    isPickingWindow: () => pick.waiting,
  });
  page.button.onclick();
  page.cards()[0].onclick();
  page.stack.close();
  page.button.onclick();
  assert.equal(page.cards()[0].disabled, true);
  assert.ok(page.cards()[0].text().includes(t('windows.picking')));
  pick.settle(false);
  await settle();
  assert.equal(page.stack.isOpen(), true);
  assert.equal(page.cards()[0].disabled, false, 'the reopened stack offers the card again');
  page.cards()[0].onclick();
  page.stack.close();
  pick.settle(true);
  await settle();
  assert.equal(page.stack.isOpen(), false, 'the stack stays closed');
});
