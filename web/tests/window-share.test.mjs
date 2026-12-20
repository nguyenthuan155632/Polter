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
    replaceChildren(...nodes) {
      this.children = nodes;
    },
    isConnected: true,
    querySelector: () => null,
    querySelectorAll: () => [],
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
const PAGE_GLOBALS = [
  'localStorage', 'sessionStorage', 'screen', 'location', 'history', 'window', 'document', 'getComputedStyle', 'fetch',
  'matchMedia', 'ResizeObserver', 'requestAnimationFrame', 'cancelAnimationFrame',
];

// The other test files share this process: the page is put in place for each test of this
// file and taken away again afterwards.
function installPage() {
  // Without animation frames a slide ends at once; animatedTest() supplies frames on demand.
  delete globalThis.requestAnimationFrame;
  delete globalThis.cancelAnimationFrame;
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
const { pasteRequestFields, planDrop, withLatestWindow } = await import('../src/transfer/drop-plan.js');
const { windowRow } = await import('../src/ui/panels/display-rows.js');
const { createView } = await import('../src/app/view.js');
const { createToolbarLabels } = await import('../src/app/toolbar-labels.js');
const { createDisplayPicker } = await import('../src/app/display-picker.js');
const { live } = await import('../src/transport/session-store.js');
const { t } = await import('../src/i18n/translate.js');
const { createTouchViewport, LIFT_SLIDE_MS } = await import('../src/display/touch-viewport.js');
const { ClosedRoom } = await import('../src/display/closed-room.js');
const { mountDisplayPanel } = await import('../src/ui/panels/display-panel.js');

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
  assert.equal(share.readWindow({ id: '7', pointer: false }).pointer, false);
  assert.equal('pointer' in share.readWindow({ id: '7', pointer: true }), false);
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

pageTest('the fit leaves out safe areas, and the closed stage stands in for a shrunk one', () => {
  Object.assign(safeArea, { '--safe-top': '47px', '--safe-bottom': '34px' });
  try {
    assert.deepEqual(measureWindowFit(stage), { width: 390, height: 763 });
    // A keyboard that shrinks the page: the stage with the keyboard closed is measured instead.
    const shrunk = { getBoundingClientRect: () => ({ width: 390, height: 464 }) };
    assert.deepEqual(measureWindowFit(shrunk, { width: 390, height: 844 }), { width: 390, height: 763 });
    assert.deepEqual(measureWindowFit(stage, null, { edgeToEdge: true }), { width: 390, height: 844 }, 'the app fills the safe areas');
    assert.equal(measureWindowFit({ getBoundingClientRect: () => ({ width: 0, height: 0 }) }), null);
    const landscape = { getBoundingClientRect: () => ({ width: 844, height: 390 }) };
    Object.assign(safeArea, { '--safe-top': '0px', '--safe-bottom': '21px' });
    assert.deepEqual(measureWindowFit(landscape), { width: 844, height: 369 });
    const tiny = { getBoundingClientRect: () => ({ width: 300, height: 180 }) };
    assert.deepEqual(measureWindowFit(tiny), { width: 300, height: 159 });
  } finally {
    Object.assign(safeArea, { '--safe-top': '0px', '--safe-bottom': '0px' });
  }
});

pageTest('a fit is resent for a new width or a clearly different height only', () => {
  const portrait = { width: 390, height: 763 };
  assert.equal(share.fitWorthSending(null, portrait), true);
  assert.equal(share.fitWorthSending(portrait, null), false);
  assert.equal(share.fitWorthSending(portrait, { width: 844, height: 356 }), true, 'rotation');
  assert.equal(share.fitWorthSending(portrait, { width: 390, height: 417 }), true, 'keyboard opened');
  assert.equal(share.fitWorthSending({ width: 390, height: 417 }, portrait), true, 'keyboard closed');
  assert.equal(share.fitWorthSending({ width: 390, height: 417 }, { width: 390, height: 400 }), false, 'prediction bar');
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
function pickerHarness({ status, windows = [GHOSTTY], touchUi = true, windowText = 'large', usable = null, windowRoom = false }) {
  // The tests before Sharp existed describe Large text, today's sizing; Sharp has its own.
  localStorage.setItem('polter.windowText', windowText);
  localStorage.setItem('polter.windowRoom', windowRoom ? '1' : '0');
  const open = new Map(windows.map((item) => [item.id, item]));
  const toasts = [];
  const connects = [];
  const switches = [];
  const offers = [];
  let session = 0;
  // The host shrinks a fit larger than `usable` into it, keeping its shape, and reports it;
  // asked for room (and offering it), it puts the window whole on a virtual display.
  const describe = (id, fit, room = false) => {
    const item = open.get(id);
    if (fit && room && status.windowRoom === true) {
      const size = { width: fit.width, height: fit.height };
      return { id, app: item.app, title: item.title, ...size, resized: true, usable, virtualDisplay: true, room: { width: 2000, height: 1904 } };
    }
    const shrink = fit && usable ? Math.min(1, usable.width / fit.width, usable.height / fit.height) : 1;
    const size = fit ? { width: Math.floor(fit.width * shrink), height: Math.floor(fit.height * shrink) } : item;
    const report = { id, app: item.app, title: item.title, width: size.width, height: size.height, resized: Boolean(fit) };
    if (status.windowRoom === true) report.virtualDisplay = false;
    if (item.pointer === false) report.pointer = false;
    return fit && usable ? { ...report, usable } : report;
  };
  routes = {
    'GET /api/status': () => [200, status],
    'GET /api/windows': () => [200, { windows: [...open.values()] }],
    'POST /api/offer'(body) {
      offers.push(body);
      if (body.windowId && !open.has(body.windowId)) return [404, { error: 'That window is no longer open.' }];
      return [200, { sessionID: `s${++session}`, sdp: 'v=0', ...(body.windowId ? { window: describe(body.windowId, body.windowFit, body.windowRoom) } : null) }];
    },
    'POST /api/sessions/s1/display'(body) {
      switches.push(body);
      if (body.windowId && !open.has(body.windowId)) return [404, { error: 'That window is no longer open.' }];
      return [200, body.windowId ? { window: describe(body.windowId, body.windowFit, body.windowRoom) } : {}];
    },
  };
  routes['POST /api/sessions/s2/display'] = routes['POST /api/sessions/s1/display'];

  const device = { touchUi, phoneUi: touchUi };
  const view = createView(stage, device);
  const reserved = [];
  // The real touch viewport, without a picture: it knows the stage with the keyboard closed.
  globalThis.ResizeObserver = class {
    observe() {}
  };
  globalThis.matchMedia = () => ({ addEventListener() {} });
  const video = { videoWidth: 0, videoHeight: 0, style: {}, classList: { add() {}, remove() {} }, addEventListener() {} };
  const touchViewport = touchUi ? createTouchViewport(stage, video) : null;
  if (touchUi) view.closedStage = () => touchViewport.closedStage();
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
    viewport: {
      setViewMode() {},
      reserveKeyboardRoom(on) {
        reserved.push(on);
        touchViewport?.reserveKeyboardRoom(on);
      },
    },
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
    reserved,
    closeWindow: (id) => open.delete(id),
    touchViewport,
    /**
     * The keyboard and key strip now cover `px` at the bottom, as the key strip reports it,
     * with the page resized (a keyboard that shrinks the page sets `stageHeight` first).
     */
    setInset(px, stageHeight) {
      if (stageHeight) stageBox = { ...stageBox, height: stageHeight };
      touchViewport.setKeyboardInset(px);
      emitWindow('resize');
    },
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

pageTest('a window the host cannot aim the pointer at is said to take keys only', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus(), windows: [{ ...GHOSTTY, pointer: false }] });
  await page.picker.load();
  await settle();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.equal(page.view.window.pointer, false);
  assert.deepEqual(page.toasts.at(-1), ['toast', t('windows.keysOnly')]);
});

pageTest('rotation refits once it settles', async (t2) => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.equal(page.switches.length, 1);
  t2.mock.timers.enable({ apis: ['setTimeout'] });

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

pageTest('a locked host screen shows the display in the window\'s place until it is unlocked', async (t2) => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  const link = live.session;
  let settled = 0;
  link.decodeWatch = { settle: () => settled++ };
  const follow = page.picker.followWindow(link);
  const before = { requests: requests.length, toasts: page.toasts.length };
  t2.mock.timers.enable({ apis: ['setTimeout'] });

  follow({ type: 'window', state: 'locked' });
  follow({ type: 'window', state: 'locked' });
  // The window stays the choice; the picture is laid out as a whole display, told once.
  assert.equal(page.view.window?.id, '77');
  assert.equal(page.view.windowLocked, true);
  assert.equal(location.pathname, '/display/1/window/77');
  assert.equal(page.reserved.at(-1), false);
  assert.deepEqual(page.toasts.slice(before.toasts), [['toast', t('windows.locked')]]);
  assert.equal(settled, 2);

  // Turning the screen meanwhile asks the host for nothing.
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('resize');
  t2.mock.timers.tick(share.REFIT_DELAY_MS);
  await flush();
  assert.equal(requests.length, before.requests);
  assert.equal(page.switches.length, 1);

  // Unlocked: the window is back at the size the host gives, and refitted to the turned stage.
  follow({ type: 'window', state: 'unlocked', width: 700, height: 500 });
  await flush();
  assert.equal(page.view.windowLocked, false);
  assert.equal(page.reserved.at(-1), true);
  assert.equal(page.toasts.at(-1)[1], t('windows.unlocked'));
  assert.equal(page.toasts.length, before.toasts + 2);
  assert.equal(page.switches.length, 2);
  assert.equal(page.switches[1].windowId, '77');
  assert.deepEqual(page.switches[1].windowFit, { width: 844, height: 390 });
  // Once for the unlock, once for the refit's answer.
  assert.equal(settled, 4);
  t2.mock.timers.reset();
});

pageTest('an unlock without a lock and a lock after leaving the window are ignored', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  const follow = page.picker.followWindow(live.session);
  const toasts = page.toasts.length;
  follow({ type: 'window', state: 'unlocked' });
  assert.equal(page.toasts.length, toasts);
  assert.equal(page.view.window?.id, '77');

  // Locked, then the window closes: back to the display, and the lock is forgotten.
  follow({ type: 'window', state: 'locked' });
  live.session.switchedAt = performance.now() - 60_000;
  follow({ type: 'window', state: 'closed' });
  await settle();
  assert.equal(page.view.window, null);
  assert.equal(page.view.windowLocked, false);
  assert.equal(page.reserved.at(-1), false);
  follow({ type: 'window', state: 'locked' });
  assert.equal(page.toasts.at(-1)[1], t('windows.closed'));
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

// ---- The on-screen keyboard while a window is shared ---------------------------------------------

/** A shared Ghostty on a 390 × 844 portrait phone, with mocked timers from here on. */
async function sharedOnPhone(context, extra = {}) {
  resetPage();
  const page = pickerHarness({ status: macStatus(), ...extra });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  context.mock.timers.enable({ apis: ['setTimeout'] });
  return page;
}

const wait = async (context, ms) => {
  context.mock.timers.tick(ms);
  await flush();
};

pageTest('the keyboard opening, closing and changing height never resizes the window', async (context) => {
  const page = await sharedOnPhone(context);
  assert.deepEqual(page.reserved.at(-1), true, 'the viewport lays the window out for the keyboard');
  const before = requests.length;
  // Covering keyboard: opens, the suggestion bar comes and goes, an emoji panel, closes.
  for (const inset of [380, 424, 380, 470, 44, 0]) {
    page.setInset(inset);
    await wait(context, share.REFIT_DELAY_MS);
  }
  // A keyboard that shrinks the page: the stage loses its height, the strip stays above it.
  page.setInset(44);
  for (const height of [700, 520, 480, 520]) {
    page.setInset(44, height);
    await wait(context, share.REFIT_DELAY_MS);
  }
  page.setInset(0, 844);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(requests.length, before, 'no request at all');
  assert.equal(page.switches.length, 1);
  assert.deepEqual(page.view.windowFit(), { width: 390, height: 844 });
});

pageTest('fast keyboard toggles make no request either', async (context) => {
  const page = await sharedOnPhone(context);
  for (let round = 0; round < 5; round++) {
    page.setInset(380);
    await wait(context, 30);
    page.setInset(0);
    await wait(context, 30);
    page.setInset(44, 520);
    await wait(context, 30);
    page.setInset(0, 844);
  }
  await wait(context, share.REFIT_DELAY_MS * 2);
  assert.equal(page.switches.length, 1);
});

pageTest('turning the phone back and forth ends on the latest size, never an older answer', async (context) => {
  const page = await sharedOnPhone(context);
  let release;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  const answer = routes['POST /api/sessions/s1/display'];
  const sent = [];
  routes['POST /api/sessions/s1/display'] = async (body) => {
    sent.push(body.windowFit);
    if (body.windowFit?.width === 844) await held;
    return answer(body);
  };
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('orientationchange');
  await wait(context, share.REFIT_DELAY_MS);
  assert.deepEqual(sent, [{ width: 844, height: 390 }], 'the landscape fit is on its way');
  stageBox = { left: 0, top: 0, width: 390, height: 844 };
  emitWindow('orientationchange');
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(sent.length, 1, 'one request at a time');
  release();
  await flush();
  await flush();
  assert.deepEqual(sent, [{ width: 844, height: 390 }, { width: 390, height: 844 }]);
  assert.equal(page.view.window.height, 844);
  assert.deepEqual(page.view.sentFit, { width: 390, height: 844 });
});

pageTest('turned with the keyboard open, the fit is the room with the keyboard closed', async (context) => {
  // A keyboard that covers the page: the turned stage is whole.
  const covering = await sharedOnPhone(context);
  covering.setInset(380);
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('orientationchange');
  covering.setInset(250);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(covering.switches.length, 2);
  assert.deepEqual(covering.switches[1].windowFit, { width: 844, height: 390 });
  context.mock.timers.reset();

  // A keyboard that shrinks the page: the turned stage is short; the portrait room turned on
  // its side stands in for it until the keyboard closes.
  const shrinking = await sharedOnPhone(context);
  shrinking.setInset(44, 520);
  stageBox = { left: 0, top: 0, width: 844, height: 170 };
  emitWindow('orientationchange');
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(shrinking.switches.length, 2);
  assert.deepEqual(shrinking.switches[1].windowFit, { width: 844, height: 390 });
  // The keyboard closes on a landscape stage of that height: nothing more to ask.
  shrinking.setInset(0, 390);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(shrinking.switches.length, 2);
});

pageTest('a session started with the keyboard open asks for the full size', async (context) => {
  const page = await sharedOnPhone(context);
  page.setInset(380);
  live.session = null;
  await page.transport.connect();
  assert.deepEqual(page.offers.at(-1).windowFit, { width: 390, height: 844 });
  page.setInset(44, 520);
  live.session = null;
  await page.transport.connect();
  assert.deepEqual(page.offers.at(-1).windowFit, { width: 390, height: 844 }, 'also on a page the keyboard shrank');
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 1, 'and no refit follows');
});

pageTest('a whole display does not follow the keyboard', async (context) => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await settle();
  context.mock.timers.enable({ apis: ['setTimeout'] });
  page.setInset(380);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 0);
  assert.deepEqual(page.reserved, [false]);
  assert.equal('windowFit' in page.offers[0], false);
});

// ---- The touch viewport's room above the keyboard ------------------------------------------------

/** A touch viewport on a stage of `width` × `height` showing a picture of the given pixels (3x). */
function viewportHarness({ width = 390, height = 844, videoWidth = 1170, videoHeight = 2532 } = {}) {
  let rect = { left: 0, top: 0, width, height };
  let relayout = () => {};
  const videoListeners = new Map();
  const video = {
    videoWidth,
    videoHeight,
    style: {},
    classList: { add() {}, remove() {} },
    addEventListener: (type, listener) => videoListeners.set(type, listener),
  };
  globalThis.ResizeObserver = class {
    constructor(callback) {
      relayout = callback;
    }
    observe() {}
  };
  globalThis.matchMedia = () => ({ addEventListener() {} });
  const viewport = createTouchViewport({ getBoundingClientRect: () => ({ ...rect }) }, video);
  return {
    viewport,
    video,
    setStage(next) {
      rect = { ...rect, ...next };
      relayout();
    },
    newPicture(pixelWidth, pixelHeight) {
      video.videoWidth = pixelWidth;
      video.videoHeight = pixelHeight;
      videoListeners.get('resize')();
    },
  };
}

const round = (frame) => Object.fromEntries(Object.entries(frame).map(([key, value]) => [key, Math.round(value * 100) / 100]));
const bottomOf = (frame) => Math.round((frame.top + frame.height) * 100) / 100;

// The frame the input code maps touches with must be where the transform puts the picture.
function assertFrameMatchesPicture({ viewport, video }) {
  const [, x, y, zoom] = /translate3d\(([-\d.e]+)px,([-\d.e]+)px,0\) scale\(([\d.e]+)\)/.exec(video.style.transform);
  const { frame } = viewport;
  const bounds = viewport.viewport;
  assert.ok(Math.abs(frame.left - (bounds.left + Number(x))) < 0.01);
  assert.ok(Math.abs(frame.top - (bounds.top + Number(y))) < 0.01);
  assert.ok(Math.abs(frame.width - parseFloat(video.style.width) * Number(zoom)) < 0.01);
  assert.ok(Math.abs(frame.height - parseFloat(video.style.height) * Number(zoom)) < 0.01);
}

pageTest('a whole display keeps today\'s keyboard layout exactly', () => {
  const plain = viewportHarness({ videoWidth: 2880, videoHeight: 1800 });
  const toggled = viewportHarness({ videoWidth: 2880, videoHeight: 1800 });
  toggled.viewport.reserveKeyboardRoom(true);
  toggled.viewport.reserveKeyboardRoom(false);
  for (const page of [plain, toggled]) {
    page.viewport.setKeyboardInset(380, 600);
    page.viewport.zoomAt(2, { x: 195, y: 300 });
    page.viewport.panBy(-40, 500);
  }
  assert.deepEqual(round(toggled.viewport.frame), round(plain.viewport.frame));
});

/**
 * Animation frames and the clock on demand. tick(ms) moves time on and runs the frames asked
 * for; frames() lists the frames painted so far.
 */
function animationClock() {
  let now = 1000;
  let next = 0;
  const queued = new Map();
  const saved = {
    raf: globalThis.requestAnimationFrame,
    caf: globalThis.cancelAnimationFrame,
    now: Object.getOwnPropertyDescriptor(performance, 'now'),
  };
  globalThis.requestAnimationFrame = (run) => {
    queued.set(++next, run);
    return next;
  };
  globalThis.cancelAnimationFrame = (handle) => queued.delete(handle);
  Object.defineProperty(performance, 'now', { value: () => now, configurable: true, writable: true });
  return {
    tick(ms = 16) {
      now += ms;
      const due = [...queued.values()];
      queued.clear();
      for (const run of due) run(now);
    },
    /** Runs frames for `ms`, calling `each()` after every one. */
    run(ms, each = () => {}) {
      for (let spent = 0; spent < ms; spent += 16) {
        this.tick(16);
        each();
      }
    },
    pending: () => queued.size,
    restore() {
      globalThis.requestAnimationFrame = saved.raf;
      globalThis.cancelAnimationFrame = saved.caf;
      if (saved.now) Object.defineProperty(performance, 'now', saved.now);
      else delete performance.now;
    },
  };
}

/** A test with animation frames on demand. */
function animatedTest(name, run) {
  pageTest(name, async (context) => {
    const frames = animationClock();
    try {
      await run(frames, context);
    } finally {
      frames.restore();
    }
  });
}

/** A keyboard that lies over the page: the visual viewport loses its height, the stage keeps it. */
function coveringKeyboard(height) {
  window.innerHeight = 844;
  window.visualViewport = { height: 844 - height, offsetTop: 0 };
}

const toPicture = (viewport, { x, y }) => ({
  u: (x - viewport.frame.left) / viewport.frame.width,
  v: (y - viewport.frame.top) / viewport.frame.height,
});

animatedTest('the keyboard lifts the picture onto the strip in one slide, and lowers it back exactly', (frames) => {
  const page = viewportHarness();
  const { viewport, video } = page;
  viewport.reserveKeyboardRoom(true);
  const closed = { frame: round(viewport.frame), width: video.style.width, height: video.style.height };
  assert.deepEqual(closed.frame, { left: 0, top: 0, width: 390, height: 844 });

  coveringKeyboard(380);
  viewport.setKeyboardInset(424);
  assert.equal(viewport.frame.top, 0, 'starts where it was: no jump');
  const tops = [];
  frames.run(LIFT_SLIDE_MS + 32, () => {
    tops.push(viewport.frame.top);
    assertFrameMatchesPicture(page);
  });
  assert.ok(tops.length > 5, 'drawn over several frames');
  assert.ok(tops.every((top, i) => i === 0 || top <= tops[i - 1]), 'always upwards');
  assert.equal(bottomOf(viewport.frame), 420, 'bottom edge on the key strip');
  assert.equal(viewport.frame.width, 390, 'same scale');
  assert.deepEqual([video.style.width, video.style.height], [closed.width, closed.height], 'no layout change');
  assert.equal(frames.pending(), 0, 'the animation has ended');

  window.visualViewport = { height: 844, offsetTop: 0 };
  viewport.setKeyboardInset(0);
  frames.run(LIFT_SLIDE_MS + 32, () => assertFrameMatchesPicture(page));
  assert.deepEqual(round(viewport.frame), closed.frame, 'back exactly where it was');
});

animatedTest('a keyboard that shrinks the page gives the same picture, still sliding', (frames) => {
  const page = viewportHarness();
  const { viewport, video } = page;
  viewport.reserveKeyboardRoom(true);
  const width = video.style.width;
  // Focus: the key strip shows; then the page loses the keyboard's height in one jump.
  viewport.setKeyboardInset(44);
  frames.run(LIFT_SLIDE_MS + 32);
  assert.equal(bottomOf(viewport.frame), 800);
  page.setStage({ height: 520 });
  const start = viewport.frame.top;
  frames.tick(16);
  assert.ok(viewport.frame.top < start && viewport.frame.top > 476 - 844, 'slides rather than jumps');
  frames.run(LIFT_SLIDE_MS + 32, () => assertFrameMatchesPicture(page));
  assert.equal(bottomOf(viewport.frame), 476, 'on the strip, as with a covering keyboard');
  assert.equal(viewport.frame.width, 390);
  assert.equal(video.style.width, width);
  assert.deepEqual(viewport.closedStage(), { width: 390, height: 844 }, 'the window keeps the closed size');

  // Put away: the key strip goes first, the page grows back a little later.
  const height = video.style.height;
  viewport.setKeyboardInset(0);
  assert.deepEqual(viewport.closedStage(), { width: 390, height: 844 }, 'the short page is not the closed room');
  const tops = [];
  frames.run(64, () => tops.push(viewport.frame.top));
  page.setStage({ height: 844 });
  frames.run(LIFT_SLIDE_MS, () => tops.push(viewport.frame.top));
  assert.ok(tops.every((top, i) => i === 0 || top >= tops[i - 1]), 'one movement down, no jump');
  assert.deepEqual([video.style.width, video.style.height], [width, height], 'never laid out again');
  assert.deepEqual(round(viewport.frame), { left: 0, top: 0, width: 390, height: 844 });
});

animatedTest('a suggestion bar or emoji panel only moves the slide', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  coveringKeyboard(380);
  viewport.setKeyboardInset(424);
  frames.run(LIFT_SLIDE_MS);
  for (const [keyboard, bottom] of [[420, 380], [380, 420], [300, 500]]) {
    coveringKeyboard(keyboard);
    viewport.setKeyboardInset(keyboard + 44);
    frames.run(LIFT_SLIDE_MS + 32);
    assert.equal(bottomOf(viewport.frame), bottom);
    assert.equal(viewport.frame.width, 390);
  }
});

animatedTest('the bottom of the window rests on the key strip, wherever the pointer is', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  coveringKeyboard(380);
  for (const share of [0.02, 0.5, 0.9, undefined]) {
    viewport.setKeyboardInset(424, undefined, share);
    frames.run(LIFT_SLIDE_MS + 32);
    const bottom = viewport.frame.top + viewport.frame.height;
    assert.ok(Math.abs(bottom - 420) < 0.01, `pointer at ${share}: bottom on the strip`);
    viewport.setKeyboardInset(0);
    frames.run(LIFT_SLIDE_MS + 32);
    assert.equal(viewport.frame.top, 0, 'closed again each time');
  }
});

animatedTest('three fingers reach the hidden top, and typing does not undo it', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  coveringKeyboard(380);
  viewport.setKeyboardInset(424);
  frames.run(LIFT_SLIDE_MS + 32);
  viewport.panBy(0, 1000);
  assert.equal(viewport.frame.top, 0, 'the top can be reached');
  viewport.panBy(0, -1000);
  assert.equal(bottomOf(viewport.frame), 420, 'and never below the strip');
  viewport.panBy(0, 300);
  assertFrameMatchesPicture(page);
  const panned = viewport.frame.top;
  // Typing: the key strip places itself again with the same inset, the suggestion bar grows.
  viewport.setKeyboardInset(424, 300, 0.9);
  coveringKeyboard(420);
  viewport.setKeyboardInset(464, 300, 0.9);
  frames.run(LIFT_SLIDE_MS + 32);
  assert.equal(viewport.frame.top, panned, 'stays where the user put it');
  // Closing the keyboard lowers it to where it was before.
  viewport.setKeyboardInset(0);
  frames.run(LIFT_SLIDE_MS + 32);
  assert.deepEqual(round(viewport.frame), { left: 0, top: 0, width: 390, height: 844 });
});

animatedTest('fast toggles never overshoot and end where they started', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  coveringKeyboard(380);
  const tops = [];
  const watch = () => {
    tops.push(viewport.frame.top);
    assertFrameMatchesPicture(page);
  };
  for (const [inset, ms] of [[424, 48], [0, 32], [424, 16], [0, 64], [424, 32], [0, 400]]) {
    viewport.setKeyboardInset(inset);
    frames.run(ms, watch);
  }
  assert.ok(tops.every((top) => top <= 0.01 && top >= -424 - 0.01), 'between closed and resting, always');
  assert.deepEqual(round(viewport.frame), { left: 0, top: 0, width: 390, height: 844 });
  assert.equal(frames.pending(), 0);
});

animatedTest('a keyboard reported in steps is followed step by step', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  viewport.setKeyboardInset(44);
  frames.run(LIFT_SLIDE_MS + 32);
  for (let keyboard = 40; keyboard <= 360; keyboard += 40) {
    coveringKeyboard(keyboard);
    viewport.setKeyboardInset(keyboard + 44);
    frames.tick(16);
    // The first step after a quiet spell takes a little longer; then one frame each.
    if (keyboard === 40) continue;
    assert.ok(Math.abs(bottomOf(viewport.frame) - (800 - keyboard)) < 0.01, `in step at ${keyboard}`);
  }
});

animatedTest('touches map to the right place during and after the slide, and a shared window never zooms', (frames) => {
  const page = viewportHarness();
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  coveringKeyboard(380);
  viewport.setKeyboardInset(424);
  frames.tick(16);
  frames.tick(16);
  // Halfway: the point under a finger is the one drawn there.
  const halfway = viewport.frame.top;
  assert.ok(halfway < 0 && halfway > -424);
  assert.deepEqual(toPicture(viewport, { x: 195, y: 100 }), { u: 0.5, v: (100 - halfway) / 844 });
  frames.run(LIFT_SLIDE_MS);
  assert.deepEqual(toPicture(viewport, { x: 195, y: 419 }), { u: 0.5, v: (419 + 424) / 844 });
  assert.equal(toPicture(viewport, { x: 0, y: 420 }).v, 1, 'the top of the strip is the bottom of the window');
  assert.equal(viewport.canZoom, false);
  viewport.zoomAt(2, { x: 195, y: 300 });
  assert.equal(viewport.scale, 1, 'a pinch leaves a shared window as it is');
  assertFrameMatchesPicture(page);
  assert.ok(Math.abs(toPicture(viewport, { x: 195, y: 300 }).v - (300 + 424) / 844) < 1e-9);
  viewport.panBy(0, -5000);
  assert.ok(Math.abs(bottomOf(viewport.frame) - 420) < 0.01);
  assertFrameMatchesPicture(page);
  viewport.setKeyboardInset(0);
  frames.run(LIFT_SLIDE_MS + 32, () => assertFrameMatchesPicture(page));
  assert.equal(viewport.scale, 1);
  viewport.reserveKeyboardRoom(false);
  assert.equal(viewport.canZoom, true);
  viewport.zoomAt(2, { x: 195, y: 300 });
  assert.equal(viewport.scale, 2, 'a whole display zooms as before');
});

pageTest('the closed room survives a keyboard that shrinks the page, also turned', () => {
  const room = new ClosedRoom();
  assert.deepEqual(room.note({ width: 390, height: 844 }, false), { width: 390, height: 844 });
  assert.deepEqual(room.note({ width: 390, height: 520 }, true), { width: 390, height: 844 });
  // Turned while shrunk: the portrait room on its side.
  assert.deepEqual(room.note({ width: 844, height: 170 }, true), { width: 844, height: 390 });
  // Measured whole at last: the measure wins.
  assert.deepEqual(room.note({ width: 844, height: 372 }, false), { width: 844, height: 372 });
  assert.deepEqual(room.note({ width: 844, height: 150 }, true), { width: 844, height: 372 });
  // A width that is not a turn: the stage as it is.
  assert.deepEqual(room.note({ width: 600, height: 300 }, true), { width: 600, height: 300 });
});

// ---- Tabs: one choice of window living on under new ids -------------------------------------

const tab = (id, title = `tab ${id}`) => ({ id, app: 'Ghostty', title, width: 390, height: 844 });

pageTest('a tab switch takes the new id without a request, notice, history entry or new fit', async (context) => {
  const page = await sharedOnPhone(context);
  page.setInset(380);
  await wait(context, share.REFIT_DELAY_MS);
  const before = { requests: requests.length, toasts: page.toasts.length, pushes: addresses.filter(([kind]) => kind === 'push').length, reserved: page.reserved.length };
  const fit = page.view.sentFit;
  page.picker.followWindow(live.session)({ type: 'window', state: 'moved', from: '77', window: tab('78', '~/other') });
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.view.window.id, '78');
  assert.equal(page.view.window.title, '~/other');
  assert.deepEqual(page.view.window.previousIds, ['77']);
  assert.equal(page.view.sentFit, fit, 'the fit asked for stays');
  assert.equal(requests.length, before.requests);
  assert.equal(page.toasts.length, before.toasts);
  assert.equal(addresses.filter(([kind]) => kind === 'push').length, before.pushes);
  assert.equal(page.reserved.length, before.reserved, 'the viewport layout is left alone');
  assert.deepEqual(addresses.at(-1), ['replace', '/display/1/window/78']);
  assert.equal(document.getElementById('display-button').textContent, 'Ghostty');
  // Reconnect, drop and paste use the new id.
  assert.equal(page.view.windowFields().windowId, '78');
  live.session = null;
  await page.transport.connect();
  assert.equal(page.offers.at(-1).windowId, '78');
  assert.deepEqual(page.offers.at(-1).windowFit, { width: 390, height: 844 }, 'the full size, keyboard or not');
});

pageTest('several fast tab switches end on the last tab; stale moves are ignored', async (context) => {
  const page = await sharedOnPhone(context);
  const follow = page.picker.followWindow(live.session);
  follow({ state: 'moved', from: '77', window: tab('78') });
  follow({ state: 'moved', from: '78', window: tab('79') });
  follow({ state: 'moved', from: '79', window: tab('80') });
  assert.equal(page.view.window.id, '80');
  assert.deepEqual(page.view.window.previousIds, ['77', '78', '79']);
  // Neither from nor to is the current tab: ignored, also when it names an older tab.
  follow({ state: 'moved', from: '78', window: tab('79') });
  follow({ state: 'moved', from: '12', window: tab('13') });
  assert.equal(page.view.window.id, '80');
  // The current tab named again (as `window`): only its details are taken.
  follow({ state: 'moved', from: '79', window: tab('80', 'renamed') });
  assert.equal(page.view.window.id, '80');
  assert.equal(page.view.window.title, 'renamed');
  // A move back to a tab shown before is a move like any other.
  follow({ state: 'moved', from: '80', window: tab('77') });
  assert.equal(page.view.window.id, '77');
  assert.equal(location.pathname, '/display/1/window/77');
  assert.deepEqual(page.view.window.previousIds, ['78', '79', '80']);
  // An answer naming a tab left behind may predate the switch: ignored.
  page.picker.adoptWindowAnswer('80', tab('79'));
  assert.equal(page.view.window.id, '77');
  // Messages from a session that is no longer live do nothing.
  page.picker.followWindow({})({ state: 'moved', from: '77', window: tab('90') });
  assert.equal(page.view.window.id, '77');
});

pageTest('an answer naming another tab is the successor; no window means the whole display', async () => {
  // A reload with an old tab's id: the host answers with the tab it shows instead.
  resetPage('/display/1/window/77');
  const page = pickerHarness({ status: macStatus() });
  const offer = routes['POST /api/offer'];
  routes['POST /api/offer'] = async (body) => {
    const [status, answer] = await offer(body);
    return [status, { ...answer, window: tab('78') }];
  };
  await page.picker.load();
  await settle();
  assert.equal(page.view.window.id, '78');
  assert.equal(location.pathname, '/display/1/window/78');
  assert.equal(page.toasts.length, 0);
  // An answer without a window: the host shows the whole display.
  page.picker.adoptWindowAnswer('78', {});
  assert.equal(page.view.window, null);
  assert.deepEqual(page.toasts.at(-1), ['toast', t('windows.gone')]);
});

pageTest('answers for an older choice still never win, whatever tab they name', async () => {
  resetPage();
  const other = { id: '88', app: 'Safari', title: 'Docs', width: 1000, height: 700, displayId: '1' };
  const page = pickerHarness({ status: macStatus(), windows: [GHOSTTY, other] });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  page.picker.followWindow(live.session)({ state: 'moved', from: '77', window: tab('78') });
  await page.picker.selectWindow(share.readWindow(other));
  await settle();
  // Late answers and messages about the Ghostty tabs.
  page.picker.adoptWindowAnswer('77', tab('79'));
  page.picker.adoptWindowAnswer('78', tab('78'));
  page.picker.followWindow(live.session)({ state: 'moved', from: '78', window: tab('79') });
  page.picker.windowGone('77');
  await settle();
  assert.equal(page.view.window.id, '88');
  assert.equal(page.view.window.previousIds, undefined);
  assert.equal(location.pathname, '/display/1/window/88');
});

/** A refit after a rotation whose answer is held until `release()`; `sent` lists the window ids asked for. */
async function refitHeld(context, respond) {
  const page = await sharedOnPhone(context);
  let release;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  const sent = [];
  const answer = routes['POST /api/sessions/s1/display'];
  routes['POST /api/sessions/s1/display'] = async (body) => {
    sent.push(body.windowId);
    if (sent.length === 1) {
      await held;
      return respond(body);
    }
    return answer({ ...body, windowId: '77' }).map((part, index) => (index === 1 ? { window: { ...part.window, id: body.windowId } } : part));
  };
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('orientationchange');
  await wait(context, share.REFIT_DELAY_MS);
  assert.deepEqual(sent, ['77'], 'the refit asks with the tab shown when it was sent');
  return { page, sent, release };
}

pageTest('a tab switch during a refit: the answer may name either tab, the newer one stays', async (context) => {
  for (const named of ['78', '77']) {
    const { page, release } = await refitHeld(context, () => [200, { window: { ...tab(named), width: 844, height: 390, resized: true } }]);
    page.picker.followWindow(live.session)({ state: 'moved', from: '77', window: tab('78') });
    release();
    await flush();
    assert.equal(page.view.window.id, '78', `answer naming ${named}`);
    assert.deepEqual(page.view.sentFit, { width: 844, height: 390 });
    assert.equal(location.pathname, '/display/1/window/78');
    assert.equal(page.view.window.previousIds.length, 1);
    context.mock.timers.reset();
  }
});

pageTest('a tab switch after the refit was answered, or answered first by the host, ends the same', async (context) => {
  const { page, release } = await refitHeld(context, () => [200, { window: { ...tab('78'), width: 844, height: 390, resized: true } }]);
  release();
  await flush();
  assert.equal(page.view.window.id, '78', 'the host resolved the tab before saying so');
  page.picker.followWindow(live.session)({ state: 'moved', from: '77', window: tab('78') });
  assert.equal(page.view.window.id, '78');
  assert.deepEqual(page.view.window.previousIds, ['77']);
});

pageTest('a 404 for the old tab while the new one is shown keeps sharing and refits the new one', async (context) => {
  const { page, sent, release } = await refitHeld(context, () => [404, { error: 'That window is no longer open.' }]);
  page.picker.followWindow(live.session)({ state: 'moved', from: '77', window: tab('78') });
  release();
  await flush();
  await flush();
  assert.equal(page.view.window?.id, '78');
  assert.deepEqual(sent, ['77', '78'], 'the size is asked for again, for the new tab');
  assert.deepEqual(page.view.sentFit, { width: 844, height: 390 });
  assert.ok(!page.toasts.some(([, text]) => text === t('windows.gone')));
  assert.equal(location.pathname, '/display/1/window/78');
});

pageTest('a paste after a tab switch goes to the tab shown now', () => {
  const request = { point: { x: 0.2, y: 0.9 }, display: '1', sharedWindowId: '77', session: 's', inputMark: 1 };
  const shared = { ...tab('79'), previousIds: ['77', '78'] };
  assert.equal(withLatestWindow(request, shared).sharedWindowId, '79');
  assert.equal(pasteRequestFields(withLatestWindow(request, shared), 's', 1).windowId, '79');
  assert.equal(withLatestWindow(request, tab('90')), request, 'another choice: left as it was');
  assert.equal(withLatestWindow(request, null), request);
  assert.equal(withLatestWindow(null, shared), null);
  assert.equal(withLatestWindow({ ...request, sharedWindowId: '' }, shared).sharedWindowId, '');
});

pageTest('the popover marks the tab shown now', () => {
  const shared = { ...tab('78'), previousIds: ['77'] };
  const rows = [tab('77'), tab('78')].map((item) => windowRow(item, item.id === shared.id, () => {}));
  assert.deepEqual(rows.map((row) => row.className), ['screen-row', 'screen-row active']);
});

// ---- Sharp and Large text: how many points a shared window gets --------------------------------

/** The user's Mac: 1800 x 1169 points at 2 pixels per point. */
const MAC = { id: '1', name: 'Built-in', primary: true, width: 1800, height: 1169, pixelWidth: 3600, pixelHeight: 2338 };
const PHONE_STAGE = { left: 0, top: 0, width: 420, height: 879 };
const ratio = (size) => size.width / size.height;

pageTest('Sharp: one picture pixel per screen pixel at DPR 1, 2, 2.625 and 3, never below 1x', () => {
  const base = { width: 420, height: 600 };
  const big = { ...MAC, height: 4000, pixelHeight: 8000 };
  const factor = (density, display = big) => share.sharpFactor({ base, density, display });
  assert.equal(factor(1), 1, 'a 1x screen on a 2x Mac: not below 1x');
  assert.equal(factor(2), 1);
  assert.equal(factor(2.625), 1.3125);
  assert.equal(factor(3), 1.5);
  assert.equal(factor(3, { ...big, pixelWidth: 1800, pixelHeight: 4000 }), 3, 'the host scale is read from the display');
});

pageTest('Sharp keeps the stage shape inside the display or the host\'s usable area', () => {
  const base = { width: 420, height: 879 };
  const onMac = share.sharpFactor({ base, density: 3, display: MAC });
  assert.ok(Math.abs(onMac - 1169 / 879) < 1e-9, 'the full 1.5x is too tall: the largest that fits');
  const fit = share.scaleFit(base, onMac);
  assert.deepEqual(fit, { width: 558, height: 1169 });
  assert.ok(Math.abs(ratio(fit) - ratio(base)) < 0.003, 'the shape is kept, not only the height clamped');
  const usable = { width: 1800, height: 1132 };
  assert.ok(Math.abs(share.sharpFactor({ base, density: 3, display: MAC, usable }) - 1132 / 879) < 1e-9);
  assert.equal(share.sharpFactor({ base, density: 2.625, display: MAC }), 1.3125, 'fits whole: the full factor');
  const upright = { ...MAC, width: 1169, height: 1800, pixelWidth: 2338, pixelHeight: 3600 };
  const across = share.sharpFactor({ base: { width: 879, height: 420 }, density: 3, display: upright });
  assert.ok(Math.abs(across - 1169 / 879) < 1e-9, 'a landscape phone on an upright display: limited by the width');
});

pageTest('unknown sizes give 1x, the size Large text asks for', () => {
  const base = { width: 420, height: 879 };
  assert.equal(share.sharpFactor({ base, density: 3, display: { ...MAC, pixelWidth: undefined } }), 1);
  assert.equal(share.sharpFactor({ base, density: 3, display: null }), 1);
  assert.equal(share.sharpFactor({ base, density: undefined, display: MAC }), 1);
  assert.equal(share.sharpFactor({ base: null, density: 3, display: MAC }), 1);
  assert.deepEqual(share.sharpFactor({ base, density: 3, display: { ...MAC, height: 0 } }), 1.5, 'no height: no height limit');
  assert.deepEqual(share.readWindow({ id: '7', usable: { width: 'x', height: 5 } }).usable, undefined);
  assert.deepEqual(share.readWindow({ id: '7', usable: { width: 1800, height: 1132 } }).usable, { width: 1800, height: 1132 });
});

pageTest('the choice is saved for this viewer, Sharp by default', () => {
  assert.equal(share.readWindowText(), 'sharp');
  localStorage.setItem('polter.windowText', 'huge');
  assert.equal(share.readWindowText(), 'sharp');
  share.storeWindowText('large');
  assert.equal(share.readWindowText(), 'large');
  assert.equal(createView(stage, { touchUi: true }).windowText, 'large');
  share.storeWindowText('sharp');
  assert.equal(createView(stage, { touchUi: true }).windowText, 'sharp');
});

async function sharpOnPhone(context, { density = 3, usable = null, windowRoom = false, hostRoom = false, windowText = 'sharp' } = {}) {
  resetPage();
  stageBox = { ...PHONE_STAGE };
  window.devicePixelRatio = density;
  const status = macStatus({ displays: [MAC], ...(hostRoom ? { windowRoom: true } : null) });
  const page = pickerHarness({ status, windowText, usable, windowRoom });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  context.mock.timers.enable({ apis: ['setTimeout'] });
  return page;
}

pageTest('Sharp on the phone: the largest factor that fits, kept while the keyboard comes and goes', async (context) => {
  const page = await sharpOnPhone(context);
  assert.deepEqual(page.switches.at(-1).windowFit, { width: 558, height: 1169 }, 'limited by the display');
  page.setInset(380);
  await wait(context, share.REFIT_DELAY_MS);
  assert.deepEqual(page.view.windowFit(), { width: 558, height: 1169 }, 'keyboard open: the same fit');
  page.setInset(0);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 1, 'never resized for the keyboard');
});

pageTest('Sharp at DPR 2 asks what Large text asks; at 2.625 the full factor fits', async (context) => {
  const two = await sharpOnPhone(context, { density: 2 });
  assert.deepEqual(two.switches.at(-1).windowFit, { width: 420, height: 879 });
  context.mock.timers.reset();
  const pixel = await sharpOnPhone(context, { density: 2.625 });
  assert.deepEqual(pixel.switches.at(-1).windowFit, { width: 551, height: 1153 });
});

pageTest('the host\'s usable area is kept per display and causes no second resize', async (context) => {
  const usable = { width: 1800, height: 1132 };
  const page = await sharpOnPhone(context, { usable });
  assert.equal(page.switches.length, 1, 'the host already shrank the fit, keeping its shape: no refit');
  assert.deepEqual([page.view.window.width, page.view.window.height], [540, 1132]);
  assert.deepEqual(page.view.usable, usable);
  assert.deepEqual(JSON.parse(localStorage.getItem('polter.usable.1')), usable);
  page.setInset(380);
  await wait(context, share.REFIT_DELAY_MS);
  page.setInset(0);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 1, 'the keyboard asks nothing either');
  // A later page asks the right size the first time.
  const later = createView(stage, { touchUi: true });
  later.setDisplay(MAC);
  assert.deepEqual(later.usable, usable);
  assert.equal(createView(stage, { touchUi: true }).usable, null, 'nothing before a display is chosen');
});

pageTest('switching between Sharp and Large text refits the live window without reconnecting', async (context) => {
  const page = await sharpOnPhone(context);
  const offers = page.offers.length;
  page.view.windowText = 'large';
  page.picker.windowTextChanged();
  await flush();
  assert.deepEqual(page.switches.at(-1).windowFit, { width: 420, height: 879 });
  page.view.windowText = 'sharp';
  page.picker.windowTextChanged();
  await flush();
  assert.deepEqual(page.switches.at(-1).windowFit, { width: 558, height: 1169 });
  assert.equal(page.offers.length, offers, 'no new session');
  assert.equal(page.switches.length, 3);
  page.picker.windowTextChanged();
  await flush();
  assert.equal(page.switches.length, 3, 'no change, no request');
});

pageTest('a keyboard that shrinks the page keeps the Sharp fit of the full stage', async (context) => {
  const page = await sharpOnPhone(context);
  page.setInset(44, 520);
  await wait(context, share.REFIT_DELAY_MS);
  assert.deepEqual(page.view.windowFit(), { width: 558, height: 1169 });
  page.setInset(0, PHONE_STAGE.height);
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 1);
});

pageTest('rotation with Sharp refits once to the landscape room at its own factor', async (context) => {
  const page = await sharpOnPhone(context);
  stageBox = { left: 0, top: 0, width: 879, height: 420 };
  emitWindow('orientationchange');
  await wait(context, share.REFIT_DELAY_MS);
  assert.equal(page.switches.length, 2);
  assert.deepEqual(page.switches.at(-1).windowFit, { width: 1318, height: 630 }, 'landscape: the full 1.5x fits');
});

pageTest('a Sharp picture fills the stage and taps map to the same window point', () => {
  const page = viewportHarness({ width: 420, height: 879, videoWidth: 1116, videoHeight: 2338 });
  const { viewport } = page;
  viewport.reserveKeyboardRoom(true);
  const filled = round(viewport.frame);
  assert.equal(filled.height, 879);
  assert.ok(Math.abs(filled.width - 420) < 0.5, 'whole-point rounding leaves under half a point unfilled');
  const toPicture = ({ x, y }) => ({ u: (x - viewport.frame.left) / viewport.frame.width, v: (y - viewport.frame.top) / viewport.frame.height });
  assert.equal(toPicture({ x: 210, y: 0 }).u, 0.5);
  assert.equal(toPicture({ x: 210, y: 879 }).v, 1);
  viewport.setKeyboardInset(380);
  assert.ok(Math.abs(bottomOf(viewport.frame) - 499) < 1, 'keyboard open: rests on the strip, the same picture');
  assert.ok(Math.abs(viewport.frame.width - 420) < 0.5, 'fills the width at the screen scale');
  assertFrameMatchesPicture(page);
});

const allNodes = (node) => [node, ...(node.children ?? []).flatMap(allNodes)];

pageTest('the Windows section offers Sharp and Large text on touch screens, with one line of advice', async () => {
  resetPage();
  routes = { 'GET /api/windows': () => [200, { windows: [GHOSTTY] }], 'GET /api/status': () => [200, macStatus()] };
  const picked = [];
  const popover = { body: fakeElement(), open: () => true, close() {}, untilRetired() {} };
  const panel = (touchUi) => {
    popover.body = fakeElement();
    mountDisplayPanel(popover, {
      touchUi,
      phoneUi: touchUi,
      viewport: { setViewMode() {} },
      getHost: () => macStatus({ displayModes: false }),
      setHost() {},
      getDisplay: () => DISPLAYS[0],
      setDisplay() {},
      getPrefs: () => ({ view: 'fit' }),
      getSession: () => null,
      getWindow: () => null,
      getSelectionGeneration: () => 1,
      isSelectionCurrent: () => true,
      getWindowText: () => 'sharp',
      setWindowText: (choice) => picked.push(choice),
      refreshBadges() {},
    });
    document.getElementById('display-button').onclick();
    return popover.body;
  };
  const body = panel(true);
  await settle();
  const nodes = allNodes(body);
  const buttons = nodes.filter((node) => node.tagName === 'BUTTON' && ['Sharp', 'Large text'].includes(node.textContent));
  assert.deepEqual(buttons.map((node) => [node.textContent, node.getAttribute('aria-pressed')]), [['Sharp', 'true'], ['Large text', 'false']]);
  assert.ok(nodes.some((node) => node.textContent === t('windows.textNote')));
  assert.ok(nodes.some((node) => String(node.textContent).includes('Ghostty')), 'next to the windows');
  buttons[1].onclick();
  assert.deepEqual(picked, ['large']);
  panel(false);
  await settle();
  const desktop = allNodes(popover.body);
  assert.ok(desktop.some((node) => String(node.textContent).includes('Ghostty')), 'desktops list the windows');
  assert.equal(desktop.some((node) => node.textContent === 'Sharp'), false, 'but fit none to their screen');
});

pageTest('a window on a virtual display shows where it is and a way back', async () => {
  resetPage();
  routes = { 'GET /api/windows': () => [200, { windows: [GHOSTTY] }], 'GET /api/status': () => [200, macStatus()] };
  let back = 0;
  let closed = 0;
  const popover = { body: fakeElement(), open: () => true, close: () => closed++, untilRetired() {} };
  const panel = (shared) => {
    popover.body = fakeElement();
    mountDisplayPanel(popover, {
      touchUi: true,
      phoneUi: true,
      viewport: { setViewMode() {} },
      getHost: () => macStatus({ displayModes: false }),
      setHost() {},
      getDisplay: () => DISPLAYS[0],
      setDisplay() {},
      getPrefs: () => ({ view: 'fit' }),
      getSession: () => null,
      getWindow: () => shared,
      getSelectionGeneration: () => 1,
      isSelectionCurrent: () => true,
      getWindowText: () => 'sharp',
      setWindowText() {},
      bringWindowBack: () => back++,
      refreshBadges() {},
    });
    document.getElementById('display-button').onclick();
    return popover.body;
  };
  panel({ ...share.readWindow(GHOSTTY), virtualDisplay: true });
  await settle();
  const nodes = allNodes(popover.body);
  assert.ok(nodes.some((node) => node.textContent === t('windows.inRoom')), 'says where the window is');
  const button = nodes.find((node) => node.tagName === 'BUTTON' && node.textContent === t('windows.bringBack'));
  assert.ok(button, 'offers the way back');
  button.onclick();
  assert.equal(back, 1);
  assert.equal(closed, 1, 'the panel closes');
  panel({ ...share.readWindow(GHOSTTY), virtualDisplay: false });
  await settle();
  assert.equal(allNodes(popover.body).some((node) => node.textContent === t('windows.bringBack')), false, 'not offered at home');
});

// ---- The window shared last ------------------------------------------------------------------

const LAST_WINDOW = 'polter.lastWindow';
const windowListRequests = () => requests.filter((request) => request.path === '/api/windows').length;

/** Shares GHOSTTY on one page, then opens the viewer again at `path` with `windows` open. */
async function reopen({ path = '/', windows = [GHOSTTY], status = macStatus() } = {}) {
  resetPage();
  const first = pickerHarness({ status: macStatus() });
  await first.picker.load();
  await first.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  resetPage(path);
  const page = pickerHarness({ status, windows });
  await page.picker.load();
  await settle();
  return page;
}

pageTest('the window shared last is remembered by id and app, never by title', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  assert.equal(localStorage.getItem(LAST_WINDOW), null);
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  assert.deepEqual(JSON.parse(localStorage.getItem(LAST_WINDOW)), { id: '77', app: 'Ghostty', displayId: '1' });
  assert.ok(!localStorage.getItem(LAST_WINDOW).includes('~/work'));
});

pageTest('opening again shows the remembered window at once, with no display first', async () => {
  const page = await reopen();
  assert.equal(page.offers.length, 1, 'one session, for the window');
  assert.equal(page.offers[0].windowId, '77');
  assert.equal(page.switches.length, 0, 'no switch from display to window');
  assert.ok(!addresses.some(([, path]) => path === '/display/1'), 'the display address never showed');
  assert.equal(location.pathname, '/display/1/window/77');
  assert.equal(page.view.window.app, 'Ghostty');
  assert.equal(page.toasts.length, 0);
});

pageTest('a restarted app is matched by its front window', async () => {
  const notes = { id: '12', app: 'Notes', title: 'n', width: 500, height: 500, displayId: '2' };
  const front = { ...GHOSTTY, id: '91', displayId: '2' };
  const back = { ...GHOSTTY, id: '92', displayId: '1' };
  const page = await reopen({ windows: [notes, front, back] });
  assert.equal(page.offers.length, 1);
  assert.equal(page.offers[0].windowId, '91');
  assert.equal(page.offers[0].displayID, '2', 'on the display the window is on');
  assert.equal(page.view.window.id, '91');
  assert.equal(JSON.parse(localStorage.getItem(LAST_WINDOW)).id, '91', 'the new id is remembered');
});

pageTest('without a match the display shows as before, with no error', async () => {
  const notes = { id: '12', app: 'Notes', title: 'n', width: 500, height: 500, displayId: '2' };
  const page = await reopen({ windows: [notes] });
  assert.equal(page.offers.length, 1);
  assert.equal('windowId' in page.offers[0], false);
  assert.equal(page.view.display.id, '1');
  assert.equal(page.view.window, null);
  assert.equal(page.toasts.length, 0);
  // Still remembered: the app may be opened again later.
  assert.equal(JSON.parse(localStorage.getItem(LAST_WINDOW)).app, 'Ghostty');
});

pageTest('a remembered window that is gone by the offer falls back once, without a loop', async () => {
  resetPage();
  const first = pickerHarness({ status: macStatus() });
  await first.picker.load();
  await first.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  resetPage();
  const page = pickerHarness({ status: macStatus(), windows: [] });
  // The list still names it; the window closes before the offer.
  routes['GET /api/windows'] = () => [200, { windows: [GHOSTTY] }];
  await page.picker.load();
  for (let i = 0; i < 5; i++) await settle();
  assert.equal(windowListRequests(), 1);
  assert.deepEqual(page.offers.map((offer) => offer.windowId ?? null), ['77', null]);
  assert.equal(page.view.window, null);
  assert.equal(location.pathname, '/display/1');
});

pageTest('an address naming a display wins over the remembered window', async () => {
  const page = await reopen({ path: '/display/2' });
  assert.equal(windowListRequests(), 0, 'the list is not even asked for');
  assert.equal(page.offers.length, 1);
  assert.equal('windowId' in page.offers[0], false);
  assert.equal(page.view.display.id, '2');
});

pageTest('an address naming another window wins; the remembered one\'s address is matched again', async () => {
  const other = { id: '55', app: 'Safari', title: 's', width: 900, height: 700, displayId: '1' };
  const page = await reopen({ path: '/display/1/window/55', windows: [GHOSTTY, other] });
  assert.equal(windowListRequests(), 0);
  assert.equal(page.offers[0].windowId, '55');

  // The address of the window shared last, whose app restarted under a new id.
  const restarted = { ...GHOSTTY, id: '88' };
  const again = await reopen({ path: '/display/1/window/77', windows: [restarted] });
  assert.equal(again.offers.length, 1);
  assert.equal(again.offers[0].windowId, '88');
});

pageTest('choosing a display forgets the window', async () => {
  resetPage();
  const page = pickerHarness({ status: macStatus() });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(GHOSTTY));
  await settle();
  await page.picker.selectDisplay(DISPLAYS[1], true);
  await settle();
  assert.equal(localStorage.getItem(LAST_WINDOW), null);
  resetPage();
  const next = pickerHarness({ status: macStatus() });
  await next.picker.load();
  await settle();
  assert.equal(windowListRequests(), 0);
  assert.equal('windowId' in next.offers[0], false);
});

pageTest('hosts without window sharing never look for the remembered window', async () => {
  const page = await reopen({ status: macStatus({ windowSharing: false }) });
  assert.equal(windowListRequests(), 0);
  assert.equal('windowId' in page.offers[0], false);
});

pageTest('a slow or failing window list gives up and leaves the display', async () => {
  const { findRememberedWindow } = await import('../src/app/display-picker.js');
  const remembered = { id: '77', app: 'Ghostty', displayId: '1' };
  const never = () => new Promise(() => {});
  assert.equal(await findRememberedWindow({ remembered, displays: DISPLAYS, listWindows: never, waitMs: 5 }), null);
  const failing = async () => {
    throw new Error('offline');
  };
  assert.equal(await findRememberedWindow({ remembered, displays: DISPLAYS, listWindows: failing }), null);
  const found = await findRememberedWindow({
    remembered,
    displays: DISPLAYS,
    listWindows: async () => [share.readWindow(GHOSTTY)],
  });
  assert.equal(found.display.id, '1');
  assert.equal(found.shared.id, '77');
  // A row of an app with the same id but another name is not the remembered window.
  assert.equal(share.matchRememberedWindow(remembered, [{ id: '77', app: 'Other' }]), null);
  assert.equal(share.matchRememberedWindow({ id: '1', app: '' }, [{ id: '1', app: '' }]), null);
});

pageTest('the app is told by its bundle id when the host gives one', async () => {
  const ghostty = { ...GHOSTTY, appId: 'com.mitchellh.ghostty' };
  const remembered = { id: '77', app: 'Ghostty', appId: 'com.mitchellh.ghostty' };
  const rows = (list) => list.map(share.readWindow);
  // Same id, same bundle id: that window, even behind another of the same app.
  const front = { ...ghostty, id: '90' };
  assert.equal(share.matchRememberedWindow(remembered, rows([front, ghostty])).id, '77');
  // Same id now taken by another app: the app's front window instead.
  const reused = { id: '77', app: 'Ghostty', appId: 'org.example.fake', displayId: '1' };
  assert.equal(share.matchRememberedWindow(remembered, rows([reused, front])).id, '90');
  // A renamed app is still found by its bundle id.
  assert.equal(share.matchRememberedWindow(remembered, rows([{ ...front, app: 'Ghostty Beta' }])).id, '90');
  // Rows without a bundle id fall back to the name.
  assert.equal(share.matchRememberedWindow(remembered, rows([{ id: '5', app: 'Ghostty' }])).id, '5');

  resetPage();
  const page = pickerHarness({ status: macStatus(), windows: [ghostty] });
  await page.picker.load();
  await page.picker.selectWindow(share.readWindow(ghostty));
  await settle();
  assert.deepEqual(JSON.parse(localStorage.getItem(LAST_WINDOW)), {
    id: '77',
    app: 'Ghostty',
    appId: 'com.mitchellh.ghostty',
    displayId: '1',
  });
  assert.deepEqual(share.readRememberedWindow(), { id: '77', app: 'Ghostty', appId: 'com.mitchellh.ghostty', displayId: '1' });
});

pageTest('extra room: off by default, asked only in Sharp, from a host that offers it', () => {
  assert.equal(share.readWindowRoom(), false);
  share.storeWindowRoom(true);
  assert.equal(share.readWindowRoom(), true);
  assert.equal(createView(stage, { touchUi: true }).windowRoom, true);
  share.storeWindowRoom(false);
  assert.equal(share.readWindowRoom(), false);
  assert.deepEqual(share.windowFields('42', { width: 630, height: 1318 }, true), {
    windowId: '42',
    windowFit: { width: 630, height: 1318 },
    windowRoom: true,
  });
  assert.deepEqual(share.windowFields('42', null, true), { windowId: '42' }, 'never without a fit');
  assert.deepEqual(share.windowFields('42', { width: 630, height: 1318 }), { windowId: '42', windowFit: { width: 630, height: 1318 } });
  // With room the display does not hold the factor back: the host does.
  const base = { width: 420, height: 879 };
  assert.equal(share.sharpFactor({ base, density: 3, display: MAC, usable: { width: 1800, height: 1132 }, room: true }), 1.5);
  assert.equal(share.sharpFactor({ base, density: 1, display: MAC, room: true }), 1, 'never below 1x');
  const record = share.readWindow({ id: '7', virtualDisplay: true, room: { width: 2000, height: 1904 } });
  assert.equal(record.virtualDisplay, true);
  assert.deepEqual(record.room, { width: 2000, height: 1904 });
  assert.equal(share.readWindow({ id: '7', virtualDisplay: 'yes', room: { width: 0 } }).virtualDisplay, undefined);
  assert.equal(share.readWindow({ id: '7', room: { width: 0, height: 5 } }).room, undefined);
});

pageTest('Sharp with extra room asks the whole 1:1 size and keeps it on the virtual display', async (context) => {
  const usable = { width: 1800, height: 1132 };
  const page = await sharpOnPhone(context, { usable, windowRoom: true, hostRoom: true });
  const asked = page.switches.at(-1);
  assert.deepEqual(asked.windowFit, { width: 630, height: 1318 }, 'the full 1.5x, taller than the display');
  assert.equal(asked.windowRoom, true);
  assert.equal(page.switches.length, 1, 'no second resize');
  assert.equal(page.view.window.virtualDisplay, true);
  assert.deepEqual([page.view.window.width, page.view.window.height], [630, 1318]);
  assert.equal(page.view.usable, null, 'the area of the display it left is not taken in');
  // Turned off: the same window is fitted on the Mac's own display again.
  page.view.windowRoom = false;
  page.picker.windowTextChanged();
  await flush();
  const back = page.switches.at(-1);
  assert.equal(back.windowRoom, undefined);
  assert.deepEqual(back.windowFit, { width: 558, height: 1169 }, 'held to the display again');
  assert.equal(page.view.window.virtualDisplay, false);
  assert.equal(page.view.window.room, undefined);
  assert.deepEqual(page.view.usable, usable, 'and to the usable area the host reports');
});

pageTest('extra room is not asked from a host without it, nor with Large text', async (context) => {
  const old = await sharpOnPhone(context, { windowRoom: true, hostRoom: false });
  assert.equal(old.switches.at(-1).windowRoom, undefined);
  assert.deepEqual(old.switches.at(-1).windowFit, { width: 558, height: 1169 }, 'limited by the display as before');
  context.mock.timers.reset();
  const large = await sharpOnPhone(context, { windowRoom: true, hostRoom: true, windowText: 'large' });
  assert.equal(large.switches.at(-1).windowRoom, undefined);
});

pageTest('turning extra room off is sent even when the size asked stays the same', async (context) => {
  // At DPR 2 Sharp asks the screen's own size with or without room.
  const page = await sharpOnPhone(context, { density: 2, windowRoom: true, hostRoom: true });
  const asked = page.switches.at(-1);
  assert.equal(asked.windowRoom, true);
  assert.equal(page.view.window.virtualDisplay, true);
  const sent = page.switches.length;
  page.view.windowRoom = false;
  page.picker.windowTextChanged();
  await flush();
  assert.equal(page.switches.length, sent + 1, 'the host is told');
  const back = page.switches.at(-1);
  assert.equal(back.windowRoom, undefined);
  assert.deepEqual(back.windowFit, asked.windowFit);
  assert.equal(page.view.window.virtualDisplay, false);
  // On again, then Data Saver, which never asks for room.
  page.view.windowRoom = true;
  page.picker.windowTextChanged();
  await flush();
  assert.equal(page.switches.at(-1).windowRoom, true);
  page.view.prefs.dataSaver = true;
  page.picker.windowTextChanged();
  await flush();
  assert.equal(page.switches.at(-1).windowRoom, undefined);
  const settled = page.switches.length;
  page.picker.windowTextChanged();
  await flush();
  assert.equal(page.switches.length, settled, 'no change, no request');
});

// ---- A window chosen at the computer (GNOME and KDE on Wayland) ------------------------------

const PICKED = { id: 'portal-3', app: '', title: '', width: 1280, height: 720 };
const pickerStatus = () => macStatus({ platform: 'linux', windowPicker: true });

/**
 * A picker on a host that has the window chosen at the computer: POST /api/windows/pick
 * waits for `answer()`, a promise of [status, body] (by default the window, `viewOnly` as
 * given). The host describes the shared window as picked in its switch answers too.
 */
async function pickHarness({ viewOnly = false, touchUi = true, answer } = {}) {
  resetPage();
  const page = pickerHarness({ status: pickerStatus(), windows: [PICKED], touchUi });
  const picks = [];
  routes['POST /api/windows/pick'] = (body) => {
    picks.push(body);
    return answer ? answer() : [200, { window: { ...PICKED, picked: true, viewOnly } }];
  };
  const switched = routes['POST /api/sessions/s1/display'];
  routes['POST /api/sessions/s1/display'] = async (body) => {
    const [status, reply] = await switched(body);
    if (reply.window) reply.window = { ...reply.window, picked: true, viewOnly };
    return [status, reply];
  };
  await page.picker.load();
  await settle();
  return { ...page, picks };
}

pageTest('picked windows keep their flags, and only a view-only one refuses input', () => {
  const record = share.readWindow({ ...PICKED, picked: true, viewOnly: true });
  assert.equal(record.picked, true);
  assert.equal(record.viewOnly, true);
  const plain = share.readWindow({ ...PICKED, picked: 'yes', viewOnly: 1 });
  assert.equal('picked' in plain, false);
  assert.equal('viewOnly' in plain, false);
  assert.equal(share.takesInput(record), false);
  assert.equal(share.takesInput({ ...record, viewOnly: false }), true);
  assert.equal(share.takesInput(share.readWindow(GHOSTTY)), true);
  assert.equal(share.takesInput(null), true, 'a whole display takes input');
});

pageTest('a window chosen at the computer is shared like one from the list, without a fit', async () => {
  let release;
  const page = await pickHarness({ answer: () => new Promise((resolve) => (release = resolve)) });
  assert.equal(page.picker.isPickingWindow(), false);
  const first = page.picker.pickWindow();
  const again = page.picker.pickWindow();
  await settle();
  assert.equal(page.picker.isPickingWindow(), true);
  assert.equal(page.picks.length, 1, 'one dialog at a time: a second call joins the first');
  assert.deepEqual(page.picks[0], {});
  assert.equal(page.switches.length, 0, 'nothing changes while the person at the computer chooses');

  release([200, { window: { ...PICKED, picked: true, viewOnly: false } }]);
  assert.equal(await first, true);
  assert.equal(await again, true);
  assert.equal(page.picker.isPickingWindow(), false);
  assert.equal(page.switches.length, 1);
  assert.equal(page.switches[0].windowId, 'portal-3');
  assert.equal(page.switches[0].displayId, '1');
  assert.equal('windowFit' in page.switches[0], false, 'the host cannot size a picked window');
  assert.equal(page.view.window.picked, true);
  assert.equal(location.pathname, '/display/1/window/portal-3');
  assert.equal(document.getElementById('display-button').textContent, t('windows.picked'));
  assert.ok(document.title.includes(t('windows.picked')));
  assert.equal(share.takesInput(page.view.window), true);
  assert.equal(page.toasts.length, 0);

  // Turning the phone asks for nothing: the window keeps its own size.
  stageBox = { left: 0, top: 0, width: 844, height: 390 };
  emitWindow('resize');
  await new Promise((resolve) => setTimeout(resolve, share.REFIT_DELAY_MS + 20));
  assert.equal(page.switches.length, 1);
  // The host follows the real window's size.
  page.picker.followWindow(live.session)({ type: 'window', state: 'resized', width: 1000, height: 600 });
  assert.deepEqual([page.view.window.width, page.view.window.height], [1000, 600]);
});

pageTest('a view-only window says so where it is named and takes no input', async () => {
  const page = await pickHarness({ viewOnly: true });
  assert.equal(await page.picker.pickWindow(), true);
  assert.equal(page.view.window.viewOnly, true);
  assert.equal(share.takesInput(page.view.window), false);
  assert.deepEqual(page.toasts, [['toast', t('windows.viewOnlyNote')]]);
  const button = document.getElementById('display-button');
  assert.equal(button.textContent, `${t('windows.picked')} · ${t('windows.viewOnly')}`);
  assert.equal(button.title, t('windows.viewOnlyNote'));
  // Back to the whole display, as for any shared window.
  await page.picker.selectDisplay(DISPLAYS[0], true);
  await settle();
  assert.equal(page.view.window, null);
  assert.equal(page.switches.at(-1).windowId, undefined);
  assert.equal(location.pathname, '/display/1');
  assert.equal(button.textContent, 'Built-in');
  assert.equal(button.title, t('bar.displayHint'));
});

for (const [status, error] of [[403, 'Sharing was refused at the computer.'], [408, 'Nobody chose a window in time.'], [409, 'A window is already being chosen.']]) {
  pageTest(`a pick answered ${status} shows the host's reason and changes nothing`, async () => {
    const page = await pickHarness({ answer: () => [status, { error }] });
    assert.equal(await page.picker.pickWindow(), false);
    assert.deepEqual(page.toasts, [['toast', error]]);
    assert.equal(page.view.window, null);
    assert.equal(page.switches.length, 0);
    assert.equal(page.picker.isPickingWindow(), false, 'a new choice may start');
  });
}

pageTest('a pick answer without a window is a failure', async () => {
  const page = await pickHarness({ answer: () => [200, {}] });
  assert.equal(await page.picker.pickWindow(), false);
  assert.deepEqual(page.toasts, [['toast', t('windows.pickFailed')]]);
  assert.equal(page.view.window, null);
});

pageTest('a picked window closed at the computer gives back the whole display', async () => {
  const page = await pickHarness();
  await page.picker.pickWindow();
  live.session.switchedAt = -Infinity;
  page.picker.followWindow(live.session)({ type: 'window', state: 'closed' });
  assert.equal(page.view.window, null);
  assert.equal(page.toasts.at(-1)[1], t('windows.closed'));
  assert.equal(location.pathname, '/display/1');
});

/** The display popover of a picker host, with `pickWindow` and the window shown given. */
function pickerPanel({ pickWindow, isPickingWindow = () => false, shown = null }) {
  const closed = [];
  const popover = { body: fakeElement(), open: () => true, close: () => closed.push(true), untilRetired() {} };
  mountDisplayPanel(popover, {
    touchUi: true,
    phoneUi: true,
    viewport: { setViewMode() {} },
    getHost: () => pickerStatus(),
    setHost() {},
    getDisplay: () => DISPLAYS[0],
    setDisplay() {},
    getPrefs: () => ({ view: 'fit' }),
    getSession: () => null,
    getWindow: () => shown,
    getSelectionGeneration: () => 1,
    isSelectionCurrent: () => true,
    getWindowText: () => 'sharp',
    setWindowText() {},
    pickWindow,
    isPickingWindow,
    refreshBadges() {},
  });
  document.getElementById('display-button').onclick();
  return { body: popover.body, closed };
}

const windowBoxOf = (body) => body.children.find((node) => node.className === 'window-list');
const textsOf = (node) => allNodes(node).map((item) => item.textContent).filter(Boolean);

pageTest('the popover of a picker host offers one row to choose at the computer, never an empty list', async () => {
  resetPage();
  routes = { 'GET /api/status': () => [200, pickerStatus()] };
  let release;
  let picking = false;
  const pickWindow = () => {
    picking = true;
    return new Promise((resolve) => (release = (shown) => {
      picking = false;
      resolve(shown);
    }));
  };
  const { body, closed } = pickerPanel({ pickWindow, isPickingWindow: () => picking });
  await settle();
  assert.equal(windowListRequests(), 0, 'the host lists no windows');
  const box = windowBoxOf(body);
  assert.deepEqual(textsOf(box), [t('windows.heading'), t('windows.pick'), t('windows.pickNote')]);
  assert.equal(textsOf(box).includes(t('windows.none')), false);
  assert.equal(textsOf(box).includes('Sharp'), false, 'a picked window is not sized here');

  const pick = () => allNodes(windowBoxOf(body)).find((node) => node.tagName === 'BUTTON');
  pick().onclick();
  assert.deepEqual(textsOf(box), [t('windows.heading'), t('windows.picking'), t('windows.pickNote')]);
  assert.equal(pick().disabled, true, 'no second dialog while one waits');
  release(false);
  await settle();
  assert.equal(pick().disabled, false, 'refused: the row is offered again');
  assert.equal(closed.length, 0);
  pick().onclick();
  release(true);
  await settle();
  assert.equal(closed.length, 1, 'shared: the popover closes');
});

pageTest('the popover marks a picked window as shown, with its view-only note, above the row', async () => {
  resetPage();
  routes = { 'GET /api/status': () => [200, pickerStatus()] };
  const shown = share.readWindow({ ...PICKED, picked: true, viewOnly: true });
  const { body } = pickerPanel({ pickWindow: async () => true, shown });
  await settle();
  const box = windowBoxOf(body);
  const texts = textsOf(box);
  assert.deepEqual(texts.slice(0, 5), [t('windows.heading'), '✓', t('windows.picked'), t('windows.viewOnly'), '1280 × 720']);
  assert.ok(texts.includes(t('windows.pick')));
  // A pick still waiting when the popover opens shows as waiting, and closes it once shared.
  let joined = 0;
  const waiting = pickerPanel({ pickWindow: async () => ++joined > 0, isPickingWindow: () => joined === 0 });
  const row = allNodes(windowBoxOf(waiting.body)).find((node) => node.tagName === 'BUTTON');
  assert.equal(row.disabled, true);
  assert.ok(textsOf(row).includes(t('windows.picking')));
  await settle();
  assert.equal(joined, 1, 'it joins the waiting choice');
  assert.equal(waiting.closed.length, 1);
});
