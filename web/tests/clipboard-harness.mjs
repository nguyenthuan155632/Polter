import { createTransferHub } from '../src/transfer/index.js';

export function deferred() {
  let resolve, reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

export async function flushMicrotasks(turns = 8) {
  for (let i = 0; i < turns; i++) {
    await Promise.resolve();
  }
}

function makeClassList() {
  const set = new Set();
  return {
    add: (...cs) => cs.forEach((c) => set.add(c)),
    remove: (...cs) => cs.forEach((c) => set.delete(c)),
    contains: (c) => set.has(c),
    toggle(c, force) {
      if (force === undefined) {
        if (set.has(c)) { set.delete(c); return false; }
        set.add(c);
        return true;
      }
      if (force) set.add(c);
      else set.delete(c);
      return Boolean(force);
    },
  };
}

function makeElement(id = '') {
  return {
    id,
    hidden: true,
    textContent: '',
    onclick: null,
    offsetWidth: 0,
    offsetHeight: 0,
    style: {},
    dataset: {},
    classList: makeClassList(),
    setAttribute() {},
    querySelectorAll: () => [],
    closest: () => null,
    append() {},
    click() {},
    remove() {},
    replaceChildren() {},
    focus() {},
  };
}

export function createFakeClock() {
  let now = 1000;
  let nextId = 1;
  const timers = new Map();
  const origSetTimeout = globalThis.setTimeout;
  const origClearTimeout = globalThis.clearTimeout;
  const origPerf = globalThis.performance;

  globalThis.performance = { now: () => now };
  globalThis.setTimeout = (fn, delay = 0) => {
    const id = nextId++;
    timers.set(id, { fn, runAt: now + Math.max(0, Number(delay) || 0) });
    return id;
  };
  globalThis.clearTimeout = (id) => {
    timers.delete(id);
  };

  async function advance(ms) {
    const target = now + ms;
    while (true) {
      let earliestId = null;
      let earliestAt = Infinity;
      for (const [id, entry] of timers.entries()) {
        if (entry.runAt <= target && entry.runAt < earliestAt) {
          earliestAt = entry.runAt;
          earliestId = id;
        }
      }
      if (earliestId === null) break;
      const entry = timers.get(earliestId);
      timers.delete(earliestId);
      now = entry.runAt;
      entry.fn();
      await flushMicrotasks();
    }
    now = target;
    await flushMicrotasks();
  }

  function restore() {
    timers.clear();
    globalThis.setTimeout = origSetTimeout;
    globalThis.clearTimeout = origClearTimeout;
    globalThis.performance = origPerf;
  }

  return { advance, restore };
}

export function createClipboardHarness({ session = { id: 'sess-A' } } = {}) {
  const windowListeners = new Map();
  const docListeners = new Map();
  const stageListeners = new Map();
  const add = (map, type, fn) => {
    if (!map.has(type)) map.set(type, new Set());
    map.get(type).add(fn);
  };
  const emit = (map, type, ev = {}) => {
    for (const fn of map.get(type) ?? []) fn(ev);
  };

  const els = new Map([
    ['toast', makeElement('toast')],
    ['toast-text', makeElement('toast-text')],
    ['toast-action', makeElement('toast-action')],
    ['toast-close', makeElement('toast-close')],
    ['upload-queue', makeElement('upload-queue')],
    ['upload-queue-title', makeElement('upload-queue-title')],
    ['upload-queue-list', makeElement('upload-queue-list')],
    ['upload-queue-toggle', makeElement('upload-queue-toggle')],
    ['drop-targets', makeElement('drop-targets')],
    ['drop-hint', makeElement('drop-hint')],
    ['drop-hint-label', makeElement('drop-hint-label')],
  ]);

  let focused = true;
  let docHidden = false;
  let currentSession = session;

  globalThis.window = {
    innerWidth: 1280,
    innerHeight: 720,
    addEventListener: (type, fn) => add(windowListeners, type, fn),
    removeEventListener() {},
  };
  globalThis.document = {
    get hidden() { return docHidden; },
    hasFocus: () => focused,
    getElementById: (id) => els.get(id) || null,
    addEventListener: (type, fn) => add(docListeners, type, fn),
    removeEventListener() {},
    createElement: (tag) => makeElement(tag),
    createDocumentFragment: () => makeElement('frag'),
    body: { append() {} },
  };
  globalThis.requestAnimationFrame = (cb) => setTimeout(cb, 0);

  let localText = '';
  let localItems = null;
  const writeCalls = [];
  let writeHandler = async (text) => {
    localText = text;
  };

  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      clipboard: {
        async read() {
          if (localItems !== null) return localItems;
          return [];
        },
        async readText() {
          return localText;
        },
        async writeText(text) {
          writeCalls.push(text);
          return writeHandler(text);
        },
      },
    },
  });

  const fetchCalls = [];
  let fetchHandler = async (url, init) => {
    const body = init?.body ? JSON.parse(init.body) : undefined;
    return {
      ok: true,
      status: 200,
      async text() {
        return JSON.stringify(init?.method === 'GET' ? { text: '' } : {});
      },
      _parsed: body,
    };
  };

  globalThis.fetch = async (url, init = {}) => {
    const record = {
      url,
      method: init.method || 'GET',
      body: init.body ? JSON.parse(init.body) : undefined,
      signal: init.signal,
    };
    fetchCalls.push(record);
    return fetchHandler(url, init, record);
  };

  const xhrCalls = [];
  let xhrHandler = null;
  globalThis.XMLHttpRequest = class MockXHR {
    constructor() {
      this.headers = {};
      this.upload = {};
      this.status = 200;
      this.responseText = '';
    }
    open(method, url) {
      this.method = method;
      this.url = url;
    }
    setRequestHeader(k, v) {
      this.headers[k] = v;
    }
    send(body) {
      const record = { method: this.method, url: this.url, headers: { ...this.headers }, body };
      xhrCalls.push(record);
      const name = decodeURIComponent(this.headers['X-Filename'] || 'file');
      const tid = this.headers['X-Transfer-Id'] || 'xfer-mock';
      const complete = () => {
        this.status = 200;
        this.responseText = JSON.stringify({ name, path: `${tid}/${name}` });
        this.onload?.();
      };
      if (xhrHandler) {
        xhrHandler(record, complete, this);
      } else {
        queueMicrotask(complete);
      }
    }
    abort() {
      queueMicrotask(() => this.onabort?.());
    }
  };

  const stage = makeElement('stage');
  stage.addEventListener = (type, fn) => add(stageListeners, type, fn);
  stage.removeEventListener = () => {};
  const transfer = createTransferHub({
    stage,
    viewport: { frame: { left: 0, top: 0, width: 1280, height: 720 } },
    getSession: () => currentSession,
    getDisplay: () => ({ id: 'display-1' }),
    getHostName: () => 'TestHost',
  });

  return {
    transfer,
    els,
    fetchCalls,
    xhrCalls,
    writeCalls,
    setLocalText(t) { localText = t; localItems = null; },
    setLocalItems(items) { localItems = items; },
    setWriteHandler(fn) { writeHandler = fn; },
    setFetchHandler(fn) { fetchHandler = fn; },
    setXhrHandler(fn) { xhrHandler = fn; },
    setSession(s) { currentSession = s; },
    setFocused(v) { focused = v; },
    emitWindow(type, ev = {}) { emit(windowListeners, type, ev); },
    emitStage(type, ev = {}) { emit(stageListeners, type, ev); },
    blur() {
      focused = false;
      emit(windowListeners, 'blur');
    },
    hide() {
      docHidden = true;
      emit(docListeners, 'visibilitychange');
    },
    show() {
      docHidden = false;
      focused = true;
      emit(docListeners, 'visibilitychange');
    },
  };
}
