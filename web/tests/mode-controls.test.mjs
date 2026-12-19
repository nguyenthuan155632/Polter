import test from 'node:test';
import assert from 'node:assert/strict';

// A stand-in for the page: one controls template whose parts are plain objects, a fetch
// that answers from a script, and the window/document listeners the controls register.
function makePage({ dpr = 2, screen = { width: 1440, height: 900 }, answer }) {
  const requests = [];
  const part = (extra = {}) => ({
    hidden: false,
    disabled: false,
    textContent: '',
    dataset: {},
    attributes: {},
    children: [],
    setAttribute(name, value) { this.attributes[name] = value; },
    replaceChildren(...nodes) { this.children = nodes; },
    append(...nodes) { this.children.push(...nodes); },
    ...extra,
  });
  const parts = {
    '[data-match]': part(),
    '[data-restore]': part(),
    '[data-virtual]': part({ hidden: true }),
    '[data-message]': part({ hidden: true }),
    '[data-scale-note]': part({ hidden: true }),
    '.field': part(),
  };
  const scaleButtons = ['1', '2'].map((scale) => part({ dataset: { scale } }));
  const root = part({
    isConnected: true,
    querySelector: (selector) => parts[selector] ?? null,
    querySelectorAll: (selector) => (selector === '[data-scale]' ? scaleButtons : []),
  });
  const select = part({ value: '' });
  Object.defineProperty(select, 'selectedOptions', {
    get: () => select.children.filter((option) => option.text === select.value),
  });
  const assigned = [];
  globalThis.screen = screen;
  globalThis.window = { devicePixelRatio: dpr, addEventListener() {} };
  globalThis.document = {
    fullscreenElement: null,
    addEventListener() {},
    getElementById: (id) =>
      id === 'mode-controls-template' ? { content: { firstElementChild: { cloneNode: () => root } } } : null,
    createElement: (tag) => (tag === 'select' ? select : part()),
  };
  globalThis.location = { assign: (url) => assigned.push(url) };
  globalThis.Option = class {
    constructor(text) {
      this.text = text;
      this.dataset = {};
    }
  };
  globalThis.fetch = async (path, init) => {
    const request = { path, method: init.method, body: init.body ? JSON.parse(init.body) : undefined };
    requests.push(request);
    const { status = 200, body = {} } = answer(request) ?? {};
    return { ok: status < 300, status, text: async () => JSON.stringify(body) };
  };
  return { parts, scaleButtons, root, select, requests, assigned, container: part() };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const controls = await import('../src/display/mode-controls.js');

test('macOS controls: scale buttons follow the mode list, a 422 offers a virtual display', async () => {
  const physical = {
    id: 'd1', width: 1440, height: 900, pixelWidth: 2880, pixelHeight: 1800,
    modes: [[1440, 900, 2], [1920, 1080, 1]], canRestore: false,
  };
  const page = makePage({
    answer({ path, method }) {
      if (path === '/api/status') return { body: { displays: [physical] } };
      if (path === '/api/displays/d1/mode' && method === 'POST') return { status: 422, body: { error: 'no such mode' } };
      if (path === '/api/displays') return { body: { id: 'v 1' } };
    },
  });
  const seen = [];
  const startedBefore = controls.modeChangeCounter();
  const close = controls.mountMacModeControls(page.container, 'd1', (display, applied) => seen.push([display.id, applied]), {
    displays: [physical],
  });
  assert.deepEqual(page.container.children, [page.root]);
  const [oneX, twoX] = page.scaleButtons;
  assert.equal(twoX.attributes['aria-pressed'], 'true');
  assert.equal(oneX.attributes['aria-pressed'], 'false');
  assert.equal(oneX.disabled, true, '1440x900 at 1x is not in the mode list');
  assert.equal(twoX.disabled, false);
  const match = page.parts['[data-match]'];
  assert.equal(match.hidden, false);
  assert.equal(match.disabled, true, 'the display already has the viewer size');
  assert.match(match.textContent, /1440 × 900/);
  assert.equal(page.parts['[data-scale-note]'].hidden, true);
  assert.equal(page.parts['[data-restore]'].hidden, true);

  await settle();
  assert.deepEqual(seen, [['d1', false]]);

  // The viewer moves to a screen the display does not match yet.
  physical.modes.push([1280, 800, 2]);
  globalThis.screen = { width: 1280, height: 800 };
  match.onclick();
  assert.equal(page.root.disabled, true);
  assert.equal(controls.modeChangeCounter(), startedBefore + 1);
  await settle();
  assert.equal(page.root.disabled, false);
  assert.deepEqual(page.requests.at(-1), {
    path: '/api/displays/d1/mode', method: 'POST', body: { width: 1280, height: 800, hiDPI: true },
  });
  const virtual = page.parts['[data-virtual]'];
  assert.equal(virtual.hidden, false);
  assert.equal(page.parts['[data-message]'].hidden, true);

  virtual.onclick();
  await settle();
  assert.deepEqual(page.requests.at(-1), {
    path: '/api/displays', method: 'POST', body: { width: 1280, height: 800, hiDPI: true },
  });
  assert.deepEqual(page.assigned, ['/display/v%201']);
  close();
  match.onclick();
  await settle();
  assert.equal(page.requests.length, 3, 'a closed panel sends nothing');
});

test('macOS controls: a scale change posts the current size and reports other failures', async () => {
  const display = { id: 'd2', width: 1440, height: 900, pixelWidth: 1440, pixelHeight: 900, canRestore: true };
  let fail = false;
  const page = makePage({
    answer({ path, body }) {
      if (path === '/api/status') return { body: { displays: [display] } };
      if (fail) return { status: 500, body: { error: 'host busy' } };
      return { body: { ...display, pixelWidth: 1440 * (body.hiDPI ? 2 : 1), pixelHeight: 900 * (body.hiDPI ? 2 : 1) } };
    },
  });
  const seen = [];
  controls.mountMacModeControls(page.container, 'd2', (next, applied) => seen.push(applied && next.pixelWidth), { displays: [display] });
  await settle();
  const [oneX, twoX] = page.scaleButtons;
  assert.equal(oneX.attributes['aria-pressed'], 'true');
  assert.equal(page.parts['[data-restore]'].hidden, false);
  oneX.onclick();
  await settle();
  assert.equal(page.requests.length, 1, 'choosing the scale already in use sends nothing');

  twoX.onclick();
  await settle();
  assert.deepEqual(page.requests.at(-1).body, { width: 1440, height: 900, hiDPI: true });
  assert.equal(twoX.attributes['aria-pressed'], 'true');
  assert.deepEqual(seen, [false, 2880]);

  fail = true;
  page.parts['[data-restore]'].onclick();
  await settle();
  assert.deepEqual(page.requests.at(-1).body, { restore: true });
  const message = page.parts['[data-message]'];
  assert.equal(message.hidden, false);
  assert.ok(message.textContent.length > 0);
  assert.equal(page.parts['[data-virtual]'].hidden, true);
});

test('Windows controls: the menu lists fetched resolutions and requests carry the session id', async () => {
  const display = { id: 'w1', pixelWidth: 1920, pixelHeight: 1080, canRestore: false };
  const page = makePage({
    dpr: 1.5,
    screen: { width: 1280, height: 720 },
    answer({ path, body }) {
      if (path === '/api/displays/w1/modes') return { body: [{ width: 2560, height: 1440 }, { width: 1920, height: 1080 }] };
      return { body: { ...display, pixelWidth: body.width, pixelHeight: body.height, canRestore: true } };
    },
  });
  const applied = [];
  controls.mountWindowsModeControls(page.container, display, (next, done) => applied.push([next.pixelWidth, done]), () => 's-7');
  assert.deepEqual(page.parts['.field'].children.length, 2);
  assert.deepEqual(page.select.children.map((option) => option.text), ['1920 × 1080']);
  const match = page.parts['[data-match]'];
  // Viewer: 1280x720 points at 1.5 device pixels per point = 1920x1080, already matched.
  assert.equal(match.hidden, false);
  assert.equal(match.disabled, true);
  assert.equal(page.select.value, '1920 × 1080');

  await settle();
  assert.deepEqual(page.select.children.map((option) => option.text), ['2560 × 1440', '1920 × 1080']);
  assert.deepEqual({ ...page.select.children[0].dataset }, { width: 2560, height: 1440 });

  page.select.value = '2560 × 1440';
  page.select.onchange();
  await settle();
  assert.deepEqual(page.requests.at(-1), {
    path: '/api/displays/w1/mode', method: 'POST', body: { width: 2560, height: 1440, sessionID: 's-7' },
  });
  assert.deepEqual(applied, [[2560, true]]);
  assert.equal(match.hidden, false);
  assert.equal(match.disabled, false);
  assert.equal(page.parts['[data-restore]'].hidden, false);

  match.onclick();
  await settle();
  assert.deepEqual(page.requests.at(-1).body, { width: 1920, height: 1080, sessionID: 's-7' });
});

test('Linux controls: device pixels, a menu of the modes in place of the scale, no virtual fallback', async () => {
  const display = {
    id: 'x1', width: 1920, height: 1080, pixelWidth: 1920, pixelHeight: 1080,
    modes: [[2560, 1440, 1], [1920, 1080, 1], [1280, 720, 1]], canRestore: false,
  };
  const host = { platform: 'linux', virtualDisplays: false, displays: [display] };
  const page = makePage({
    dpr: 2,
    screen: { width: 1280, height: 720 },
    answer({ path, method, body }) {
      if (path === '/api/status') return { body: host };
      if (path === '/api/displays/x1/mode' && method === 'POST' && body.width === 3000) {
        return { status: 422, body: { error: 'no such mode' } };
      }
      return { body: { ...display, width: body.width, height: body.height, pixelWidth: body.width, pixelHeight: body.height } };
    },
  });
  controls.mountMacModeControls(page.container, 'x1', () => {}, host);
  const field = page.parts['.field'];
  assert.equal(field.hidden, false);
  assert.deepEqual(field.children, [field.children[0], page.select]);
  assert.deepEqual(page.select.children.map((option) => option.text), ['2560 × 1440', '1920 × 1080', '1280 × 720']);
  assert.equal(page.select.value, '1920 × 1080');
  assert.equal(page.parts['[data-scale-note]'].hidden, true);
  // Viewer: 1280x720 points at 2 device pixels per point = 2560x1440, which the display lists.
  const match = page.parts['[data-match]'];
  assert.equal(match.hidden, false);
  assert.equal(match.disabled, false);
  assert.match(match.textContent, /2560 × 1440/);
  await settle();

  match.onclick();
  await settle();
  assert.deepEqual(page.requests.at(-1), {
    path: '/api/displays/x1/mode', method: 'POST', body: { width: 2560, height: 1440, hiDPI: false },
  });

  page.select.value = '1280 × 720';
  page.select.onchange();
  await settle();
  assert.deepEqual(page.requests.at(-1).body, { width: 1280, height: 720, hiDPI: false });

  // A mode the display refuses is reported; the host has no virtual displays to offer.
  globalThis.screen = { width: 1500, height: 900 };
  match.onclick();
  await settle();
  assert.equal(page.parts['[data-virtual]'].hidden, true);
  assert.equal(page.parts['[data-message]'].hidden, false);
});

test('macOS controls: a host without virtual displays reports a refused mode instead of offering one', async () => {
  const display = { id: 'm1', width: 1440, height: 900, pixelWidth: 2880, pixelHeight: 1800, canRestore: false };
  const page = makePage({
    screen: { width: 1280, height: 800 },
    answer({ path }) {
      if (path === '/api/status') return { body: { displays: [display] } };
      return { status: 422, body: { error: 'no such mode' } };
    },
  });
  controls.mountMacModeControls(page.container, 'm1', () => {}, { platform: 'macos', virtualDisplays: false, displays: [display] });
  page.parts['[data-match]'].onclick();
  await settle();
  assert.equal(page.parts['[data-virtual]'].hidden, true);
  assert.equal(page.parts['[data-message]'].hidden, false);
});
