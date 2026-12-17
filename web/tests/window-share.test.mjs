// Sharing one window: helpers, request fields, and the picker's path through a fake host.
import assert from 'node:assert/strict';
import test from 'node:test';

// ---- A small page: elements by id, address, storage and a scriptable host -------------------

function fakeElement(tag = 'div') {
  const attributes = new Map();
  const classes = new Set();
  return {
    tagName: tag.toUpperCase(),
    children: [],
    hidden: false,
    textContent: '',
    title: '',
    style: {},
    set className(value) {
      classes.clear();
      for (const name of String(value).split(/\s+/).filter(Boolean)) classes.add(name);
    },
    get className() {
      return [...classes].join(' ');
    },
    classList: {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
      toggle(name, force) {
        if (force ?? !classes.has(name)) classes.add(name);
        else classes.delete(name);
      },
    },
    setAttribute: (name, value) => attributes.set(name, String(value)),
    getAttribute: (name) => attributes.get(name) ?? null,
    append(...nodes) {
      this.children.push(...nodes);
    },
    querySelector: () => null,
  };
}

const elements = new Map();
const windowListeners = new Map();
const safeArea = { '--safe-top': '0px', '--safe-right': '0px', '--safe-bottom': '0px', '--safe-left': '0px' };
let stageBox = { left: 0, top: 0, width: 390, height: 844 };
const stage = Object.assign(fakeElement(), { getBoundingClientRect: () => ({ ...stageBox }) });
elements.set('remote-stage', stage);

const store = () => {
  const values = new Map();
  return {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
  };
};

const addresses = [];
const PAGE_GLOBALS = ['localStorage', 'sessionStorage', 'screen', 'location', 'history', 'window', 'document', 'getComputedStyle', 'fetch'];

// The other test files share this process: the page is put in place for each test of this
// file and taken away again afterwards.
function installPage() {
  globalThis.localStorage = store();
  globalThis.sessionStorage = store();
  globalThis.screen = { width: 390, height: 844 };
  globalThis.location = { pathname: '/' };
  globalThis.history = {
    pushState(_state, _title, path) {
      location.pathname = path;
      addresses.push(['push', path]);
    },
    replaceState(_state, _title, path) {
      location.pathname = path;
      addresses.push(['replace', path]);
    },
  };
  globalThis.window = {
    devicePixelRatio: 3,
    matchMedia: () => ({ matches: false }),
    addEventListener(type, listener) {
      if (!windowListeners.has(type)) windowListeners.set(type, new Set());
      windowListeners.get(type).add(listener);
    },
    removeEventListener(type, listener) {
      windowListeners.get(type)?.delete(listener);
    },
  };
  globalThis.document = {
    title: '',
    documentElement: { lang: 'en' },
    createElement: (tag) => fakeElement(tag),
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, fakeElement());
      return elements.get(id);
    },
    addEventListener() {},
    removeEventListener() {},
  };
  globalThis.getComputedStyle = () => ({ getPropertyValue: (name) => safeArea[name] ?? '' });

  globalThis.fetch = async (path, { method = 'GET', body } = {}) => {
    const parsed = body ? JSON.parse(body) : undefined;
    requests.push({ method, path, body: parsed });
    const route = routes[`${method} ${path.split('?')[0]}`];
    const [status, answer] = route ? await route(parsed, path) : [404, { error: 'No such API endpoint.' }];
    return { ok: status >= 200 && status < 300, status, text: async () => JSON.stringify(answer) };
  };
}

/** A test that runs on the fake page. */
function pageTest(name, run) {
  test(name, async (context) => {
    const saved = PAGE_GLOBALS.map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)]);
    installPage();
    try {
      await run(context);
    } finally {
      for (const [name, descriptor] of saved) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else delete globalThis[name];
      }
    }
  });
}

const emitWindow = (type) => {
  for (const listener of windowListeners.get(type) ?? []) listener({ type });
};

/** The host: `routes` maps 'METHOD path' to a function of the body giving [status, answer]. */
const requests = [];
let routes = {};

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
/** Lets pending promise chains run without timers (for tests with mocked timers). */
const flush = async () => {
  for (let i = 0; i < 50; i++) await Promise.resolve();
};

const share = await import('../src/app/window-share.js');
const { measureWindowFit } = await import('../src/display/resolution.js');
const { offerBody } = await import('../src/transport/local-offer.js');
const { createControlRouter } = await import('../src/transport/host-messages.js');
const { dropTargetUrl } = await import('../src/transfer/drop-target.js');
const { pasteRequestFields, planDrop } = await import('../src/transfer/drop-plan.js');
const { windowRow } = await import('../src/ui/panels/display-rows.js');
const { createView } = await import('../src/app/view.js');
const { createToolbarLabels } = await import('../src/app/toolbar-labels.js');
const { createDisplayPicker } = await import('../src/app/display-picker.js');
const { live } = await import('../src/transport/session-store.js');
const { t } = await import('../src/i18n/translate.js');

// ---- Helpers ---------------------------------------------------------------------------------

pageTest('a shared window has its own address under its display', () => {
  assert.equal(share.windowPath('1', '12 3'), '/display/1/window/12%203');
  assert.equal(share.routedWindowId('/display/1/window/12%203'), '12 3');
  assert.equal(share.routedWindowId('/display/1'), null);
  assert.equal(share.routedWindowId('/display/1/window/'), null);
  assert.equal(share.routedWindowId('/display/1/window/%E0%A4%A'), null);
  assert.equal(share.routedWindowId('/other/1/window/5'), null);
});

pageTest('hostile window titles become one plain line of bounded length', () => {
  assert.equal(share.cleanLabel('<img src=x onerror=alert(1)>'), '<img src=x onerror=alert(1)>');
  assert.equal(share.cleanLabel('evil‮txt.exe\n\tnext'), 'evil txt.exe next');
  assert.equal(share.cleanLabel('a\u0000b⁦c'), 'a b c');
  assert.equal(share.cleanLabel(42), '');
  assert.equal(share.cleanLabel('x'.repeat(500)).length, 200);
  const record = share.readWindow({ id: '7', app: 'Ghostty', title: { toString: () => 'boom' }, width: -3, height: '9' });
  assert.deepEqual(record, { id: '7', app: 'Ghostty', title: '', width: 0, height: 0 });
  assert.equal(share.readWindow({ id: 7 }), null);
  assert.deepEqual(share.readWindowList({ windows: [{ id: '1', displayId: '2' }, null, { id: '' }] }).map((w) => w.id), ['1']);
  assert.deepEqual(share.readWindowList({ windows: 'nope' }), []);
});

pageTest('window rows put titles in as text, never as markup', () => {
  const hostile = '<b onclick="x()">pwn</b>';
  const row = windowRow({ id: '1', app: 'Ghostty', title: hostile, width: 1200, height: 800 }, false, () => {});
  const pick = row.children[0];
  const texts = pick.children[1].children.map((node) => node.textContent);
  assert.deepEqual(texts, ['Ghostty', hostile, '1200 × 800']);
  assert.equal(pick.title, hostile);
  assert.equal('innerHTML' in pick, false);
  const current = windowRow({ id: '2', app: '', title: '', width: 0, height: 0 }, true, () => {});
  assert.equal(current.children[0].disabled, true);
  assert.equal(current.children[0].getAttribute('aria-pressed'), 'true');
  assert.deepEqual(current.children[0].children[1].children.map((node) => node.textContent), [t('windows.unnamed')]);
});

pageTest('the fit leaves out safe areas and is only resent for a new width or more height', () => {
  Object.assign(safeArea, { '--safe-top': '47px', '--safe-bottom': '34px' });
  try {
    assert.deepEqual(measureWindowFit(stage), { width: 390, height: 763 });
    assert.equal(measureWindowFit({ getBoundingClientRect: () => ({ width: 0, height: 0 }) }), null);
  } finally {
    Object.assign(safeArea, { '--safe-top': '0px', '--safe-bottom': '0px' });
  }
  const portrait = { width: 390, height: 763 };
  assert.equal(share.fitWorthSending(null, portrait), true);
  assert.equal(share.fitWorthSending(portrait, null), false);
  assert.equal(share.fitWorthSending(portrait, { width: 844, height: 356 }), true, 'rotation');
  assert.equal(share.fitWorthSending(portrait, { width: 390, height: 420 }), false, 'keyboard opened');
  assert.equal(share.fitWorthSending({ width: 390, height: 420 }, portrait), true, 'keyboard closed');
  assert.equal(share.fitWorthSending(portrait, { width: 392, height: 760 }), false, 'jitter');
});

pageTest('window fields go into the offer next to the fallback display', () => {
  const body = offerBody({
    sdp: 'v=0',
    display: { id: '1' },
    prefs: { fps: 60, audio: false, codec: 'auto' },
    codec: { hevcAuto: false },
    touchUi: true,
    windowFields: share.windowFields('42', { width: 390, height: 763 }),
  });
  assert.equal(body.displayID, '1');
  assert.equal(body.windowId, '42');
  assert.deepEqual(body.windowFit, { width: 390, height: 763 });
  const desktop = offerBody({ sdp: 'v=0', display: { id: '1' }, prefs: { fps: 60, codec: 'auto' }, codec: {}, windowFields: share.windowFields('42', null) });
  assert.equal(desktop.windowId, '42');
  assert.equal('windowFit' in desktop, false);
  const whole = offerBody({ sdp: 'v=0', display: { id: '1' }, prefs: { fps: 60, codec: 'auto' }, codec: {}, windowFields: {} });
  assert.equal('windowId' in whole, false);
});

pageTest('window messages on the control channel reach their handler', async () => {
  const seen = [];
  const route = createControlRouter({
    isCurrent: () => true,
    stage,
    overlay: {},
    getTransfer: () => ({ handleRemoteMessage: (message) => seen.push(['transfer', message.type]) }),
    onSwitched() {},
    onDisplaysChanged() {},
    onWindow: (message) => seen.push(['window', message.state, message.width]),
  });
  await route({ data: JSON.stringify({ type: 'window', state: 'resized', width: 800, height: 600 }) });
  await route({ data: JSON.stringify({ type: 'window', state: 'closed' }) });
  await route({ data: JSON.stringify({ type: 'window' }) });
  assert.deepEqual(seen, [['window', 'resized', 800], ['window', 'closed', undefined], ['transfer', 'window']]);
});

pageTest('drops and pastes on a shared window name it', () => {
  assert.equal(dropTargetUrl({ x: 0.5, y: 0.25 }, '1', '42'), '/api/drop-target?x=0.5000&y=0.2500&display=1&windowId=42');
  assert.equal(dropTargetUrl({ x: 0.5, y: 0.25 }, '1', ''), '/api/drop-target?x=0.5000&y=0.2500&display=1');
  const drop = { point: { x: 0.1, y: 0.2 }, displayId: '1', sharedWindowId: '42', inputMark: 3, session: 's' };
  const { options } = planDrop(undefined, { kind: 'app', label: 'Ghostty' }, drop);
  assert.deepEqual(pasteRequestFields(options.pasteInto, 's', 3), { paste: true, x: 0.1, y: 0.2, display: '1', windowId: '42' });
  const whole = planDrop(undefined, { kind: 'app' }, { ...drop, sharedWindowId: '' });
  assert.equal('windowId' in pasteRequestFields(whole.options.pasteInto, 's', 3), false);
});

// ---- The picker against a fake host ------------------------------------------------------------

const DISPLAYS = [
  { id: '1', name: 'Built-in', primary: true, width: 1512, height: 982, pixelWidth: 3024, pixelHeight: 1964 },
  { id: '2', name: 'Studio', width: 2560, height: 1440, pixelWidth: 5120, pixelHeight: 2880 },
];
const GHOSTTY = { id: '77', app: 'Ghostty', title: '~/work', width: 1200, height: 800, displayId: '1' };

/**
 * A picker with a fake transport whose connect() follows the session controller: it asks for
 * the view's window fields in POST /api/offer and reports the answer or a 404 back.
 */
function pickerHarness({ status, windows = [GHOSTTY], touchUi = true }) {
  const open = new Map(windows.map((item) => [item.id, item]));
  const toasts = [];
  const connects = [];
  const switches = [];
  const offers = [];
  let session = 0;
  const describe = (id, fit) => {
    const item = open.get(id);
    return { id, app: item.app, title: item.title, width: fit?.width ?? item.width, height: fit?.height ?? item.height, resized: Boolean(fit) };
  };
  routes = {
    'GET /api/status': () => [200, status],
    'GET /api/windows': () => [200, { windows: [...open.values()] }],
    'POST /api/offer'(body) {
      offers.push(body);
      if (body.windowId && !open.has(body.windowId)) return [404, { error: 'That window is no longer open.' }];
      return [200, { sessionID: `s${++session}`, sdp: 'v=0', ...(body.windowId ? { window: describe(body.windowId, body.windowFit) } : null) }];
    },
    'POST /api/sessions/s1/display'(body) {
      switches.push(body);
      if (body.windowId && !open.has(body.windowId)) return [404, { error: 'That window is no longer open.' }];
      return [200, body.windowId ? { window: describe(body.windowId, body.windowFit) } : {}];
    },
  };
  routes['POST /api/sessions/s2/display'] = routes['POST /api/sessions/s1/display'];

  const device = { touchUi, phoneUi: touchUi };
  const view = createView(stage, device);
  const labels = createToolbarLabels(view, device);
  const parts = {
    screenHzKnown: Promise.resolve(60),
    overlay: {
      showConnection: (text) => toasts.push(['overlay', text]),
      showAuth() {},
      receiveHostUpdate() {},
      resetWeakNetworkDetector() {},
      refreshHud() {},
    },
    viewport: { setViewMode() {} },
    sound: { refresh() {} },
    refreshTouchMode() {},
    panels: { closePanel() {} },
    transfer: { showToast: (text) => toasts.push(['toast', text]) },
  };
  const picker = createDisplayPicker({ view, device, labels, parts });
  const makeLink = (id) => ({
    id,
    pc: { connectionState: 'connected' },
    audio: true,
    switching: null,
    sent: [],
    playback: { reapplyAudio() {} },
    sendText(text) {
      this.sent.push(text);
    },
  });
  parts.transport = {
    stop() {
      live.session = null;
    },
    holdReconnects() {},
    claimDisplay() {},
    async connect() {
      const asked = view.windowFields();
      connects.push(asked);
      try {
        const answer = await (await import('../src/core/http.js')).hostRequest('/api/offer', 'POST', {
          displayID: view.display.id,
          ...asked,
        });
        live.session = makeLink(answer.sessionID);
        picker.adoptWindowAnswer(asked.windowId, answer.window);
      } catch (failure) {
        if (asked.windowId && failure.status === 404) picker.windowGone(asked.windowId);
      }
    },
  };
  return {
    view,
    picker,
    toasts,
    connects,
    switches,
    offers,
    transport: parts.transport,
    closeWindow: (id) => open.delete(id),
  };
}

const macStatus = (extra = {}) => ({ name: 'Mac', platform: 'macos', screenRecording: true, codecs: ['H264'], displays: DISPLAYS, windowSharing: true, ...extra });

function resetPage(path = '/') {
  location.pathname = path;
  addresses.length = 0;
  requests.length = 0;
  live.session = null;
  stageBox = { left: 0, top: 0, width: 390, height: 844 };
  for (const type of ['resize', 'orientationchange']) windowListeners.delete(type);
}

pageTest('picking a window shares it in place with this screen\'s fit, and the label names the app', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await settle();
  assert.equal(page.offers.length, 1);
  assert.equal('windowId' in page.offers[0], false);
  assert.equal(page.view.display.id, '1');

  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.equal(page.switches.length, 1);
  assert.equal(page.switches[0].displayId, '1');
  assert.equal(page.switches[0].windowId, '77');
  assert.deepEqual(page.switches[0].windowFit, { width: 390, height: 844 });
  assert.equal(page.view.window.app, 'Ghostty');
  assert.equal(page.view.window.resized, true);
  assert.equal(location.pathname, '/display/1/window/77');
  assert.deepEqual(addresses.at(-1), ['push', '/display/1/window/77']);
  assert.equal(document.getElementById('display-button').textContent, 'Ghostty');
  assert.ok(document.title.includes('Ghostty'));
  assert.ok(!document.title.includes('~/work'), 'the title of the window stays out of the tab name');
});

pageTest('rotation refits once it settles; the on-screen keyboard does not', async (t2) => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.equal(page.switches.length, 1);
  t2.mock.timers.enable({ apis: ['setTimeout'] });

  // The keyboard opens: less height, same width.
  stageBox = { ...stageBox, height: 500 };
  emitWindow('resize');
  t2.mock.timers.tick(share.REFIT_DELAY_MS);
  await flush();
  assert.equal(page.switches.length, 1, 'no refit for the keyboard');

  // Rotation: several resizes in a row make one request after the quiet period.
  stageBox = { left: 0, top: 0, width: 600, height: 390 };
  emitWindow('orientationchange');
  t2.mock.timers.tick(100);
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('resize');
  t2.mock.timers.tick(share.REFIT_DELAY_MS - 1);
  await flush();
  assert.equal(page.switches.length, 1, 'still settling');
  t2.mock.timers.tick(1);
  await flush();
  assert.equal(page.switches.length, 2);
  assert.equal(page.switches[1].windowId, '77');
  assert.deepEqual(page.switches[1].windowFit, { width: 844, height: 390 });
  assert.equal(page.view.window.width, 844);
  t2.mock.timers.reset();
});

pageTest('a closed window leaves the view on its display without asking the host', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  const link = live.session;
  link.switchedAt = performance.now() - 60_000;
  const before = requests.length;
  page.picker.followWindow(link)({ type: 'window', state: 'closed' });
  await settle();
  assert.equal(requests.length, before);
  assert.equal(page.view.window, null);
  assert.equal(location.pathname, '/display/1');
  assert.deepEqual(page.toasts.at(-1), ['toast', t('windows.closed')]);
  assert.equal(document.getElementById('display-button').textContent, 'Built-in');
});

pageTest('a close notice right after a switch is checked with the host first', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  // About the window shown before: the shared one is still there.
  page.picker.followWindow(live.session)({ type: 'window', state: 'closed' });
  await settle();
  assert.equal(page.switches.length, 2);
  assert.equal(page.switches[1].windowId, '77');
  assert.equal(page.view.window?.id, '77');
  // About the shared one: the host says 404 and the viewer returns to the display.
  page.closeWindow('77');
  page.picker.followWindow(live.session)({ type: 'window', state: 'closed' });
  await settle();
  await settle();
  assert.equal(page.view.window, null);
  assert.equal('windowId' in page.switches.at(-1), false);
  assert.deepEqual(page.toasts.at(-1), ['toast', t('windows.gone')]);
});

pageTest('hidden, visible and resized messages update the view with short notices', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  const follow = page.picker.followWindow(live.session);
  follow({ state: 'hidden' });
  follow({ state: 'visible' });
  follow({ state: 'resized', width: 700, height: 500 });
  follow({ state: 'resized', width: 'x', height: 500 });
  assert.deepEqual(page.toasts.slice(-2), [['toast', t('windows.hidden')], ['toast', t('windows.visible')]]);
  assert.equal(page.view.window.width, 700);
  assert.equal(page.view.window.height, 500);
  // A message from a session that is no longer the live one is ignored.
  page.picker.followWindow({})({ state: 'hidden' });
  assert.equal(page.toasts.length, 2);
});

pageTest('the window survives a reconnect, and a 404 then falls back to the display', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  // An automatic reconnect asks for the same window.
  live.session = null;
  await page.transport.connect();
  assert.equal(page.offers.at(-1).windowId, '77');
  assert.equal(page.view.window?.id, '77');
  // The window closed while the connection was down: the host answers 404.
  live.session = null;
  page.closeWindow('77');
  const offersBefore = page.offers.length;
  await page.transport.connect();
  await settle();
  await settle();
  assert.equal(page.offers.length, offersBefore + 2);
  assert.equal(page.offers.at(-2).windowId, '77');
  assert.equal('windowId' in page.offers.at(-1), false, 'the new session shows the display');
  assert.equal(page.view.window, null);
  assert.equal(location.pathname, '/display/1');
  assert.deepEqual(page.toasts.at(-1), ['toast', t('windows.gone')]);
});

pageTest('a reload of a window address shares it again; an unknown window falls back', async () => {
  resetPage('/display/1/window/77');
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await settle();
  assert.equal(page.offers[0].windowId, '77');
  assert.equal(page.view.window.app, 'Ghostty');
  assert.equal(document.getElementById('display-button').textContent, 'Ghostty');

  resetPage('/display/1/window/999');
  const stale = pickerHarness({ status: macStatus() });
  await stale.picker.load();
  await settle();
  await settle();
  assert.equal(stale.offers[0].windowId, '999');
  assert.equal('windowId' in stale.offers[1], false);
  assert.equal(stale.view.window, null);
  assert.equal(location.pathname, '/display/1');
});

pageTest('picking a display while a window is shared returns to the whole display', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  await page.picker.select(DISPLAYS[0], true);
  await settle();
  const last = page.switches.at(-1);
  assert.equal(last.displayId, '1');
  assert.equal('windowId' in last, false);
  assert.equal('windowFit' in last, false);
  assert.equal(page.view.window, null);
  assert.equal(location.pathname, '/display/1');
  assert.equal(document.getElementById('display-button').textContent, 'Built-in');
});

pageTest('an older answer cannot overwrite a newer choice', async () => {
  resetPage();
  const other = { id: '88', app: 'Safari', title: 'Docs', width: 1000, height: 700, displayId: '1' };
  const page = pickerHarness({ status: macStatus(), windows: [GHOSTTY, other] });
  await page.picker.load();
  await settle();
  let release;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  const answer = routes['POST /api/sessions/s1/display'];
  routes['POST /api/sessions/s1/display'] = async (body) => {
    if (body.windowId === '77') await held;
    return answer(body);
  };
  const first = page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  const second = page.picker.selectWindow(share.readWindow(other));
  await settle();
  release();
  await Promise.all([first, second]);
  await settle();
  assert.equal(page.view.window.id, '88');
  assert.equal(page.view.window.app, 'Safari');
  // A late answer about the first window is ignored too.
  page.picker.adoptWindowAnswer('77', { id: '77', app: 'Ghostty' });
  assert.equal(page.view.window.app, 'Safari');
  assert.equal(location.pathname, '/display/1/window/88');
});

pageTest('a host without window sharing ignores a window address and offers no window', async () => {
  resetPage('/display/1/window/77');
  const page = pickerHarness({ status: macStatus({ windowSharing: undefined }) });
  await page.picker.load();
  await settle();
  assert.equal('windowId' in page.offers[0], false);
  assert.equal(page.view.window, null);
  assert.equal(location.pathname, '/display/1');
  assert.equal(page.view.windowFields().windowId, undefined);
});

pageTest('desktop viewers share a window without a fit', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus(), touchUi: false });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.equal(page.switches[0].windowId, '77');
  assert.equal('windowFit' in page.switches[0], false);
  assert.equal(windowListeners.get('resize')?.size ?? 0, 0, 'no refit watch on desktop');
});
