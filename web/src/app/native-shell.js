// The Android app (android/ in this repository) shows this viewer in a WebView and offers
// `window.PolterShell`, a message port to its native side, to pages from the host's origin
// only. Everything the viewer asks of the app goes through here; in a browser the port is
// missing and every function below does nothing.
//
// Messages are JSON. To the app: hello, session {live}, working {on}, jobDone {text, busySeconds,
// ranSeconds, quietSeconds}, jobWatch {event, ...} (for the app's log), tock, keyboard {mode},
// clipboard {id}, computers. From the app: state {keyboard, watched, nativeVideo, arrayBuffers, computers},
// clipboard {id, text}, tick (once a second while the app is in the background: a hidden page's
// timers stop after about a minute, messages still arrive). Native video (app/native-video.js) adds its own messages both ways
// and sends encoded frames as ArrayBuffers.

/** How often the session is checked so the app can keep it alive in the background. */
const SESSION_CHECK_MS = 1000;
/** A clipboard read the app has not answered by then counts as refused. */
const CLIPBOARD_WAIT_MS = 1500;

export const KEYBOARD_MODES = Object.freeze(['terminal', 'normal']);

/**
 * Wraps `port` (the app's PolterShell object, or nothing). Answers the functions below; the
 * module's own exports use the port found on `window`.
 */
export function createNativeShell(port = globalThis.PolterShell, { timers = globalThis, page = globalThis.document } = {}) {
  const present = typeof port?.postMessage === 'function';
  // `known` turns true with the app's first state message.
  const state = { keyboard: 'terminal', watched: false, nativeVideo: false, arrayBuffers: false, computers: false, inSight: true, known: false };
  const clipboardReads = new Map();
  /** Handlers of the other message types, by type; 'state' handlers hear each state message. */
  const handlers = new Map();
  /** CSS pixels at the bottom of the page that the app's keyboard covers. */
  let cover = 0;
  let working = false;
  let nextRead = 1;
  let sessionTimer = null;
  let sessionLive = null;

  const post = (message) => {
    if (!present) return;
    try {
      port.postMessage(JSON.stringify(message));
    } catch {
      // The app went away (the page is being replaced): nothing to tell it any more.
    }
  };

  function receive(event) {
    let message;
    try {
      message = JSON.parse(event?.data);
    } catch {
      return;
    }
    if (message?.type === 'state') {
      if (KEYBOARD_MODES.includes(message.keyboard)) state.keyboard = message.keyboard;
      state.watched = message.watched === true;
      state.nativeVideo = message.nativeVideo === true;
      state.arrayBuffers = message.arrayBuffers === true;
      state.computers = message.computers === true;
      const wasInSight = state.inSight;
      state.inSight = message.inSight !== false;
      if (state.inSight !== wasInSight) page?.dispatchEvent?.(new Event('visibilitychange'));
      state.known = true;
      for (const handler of handlers.get('state') || []) handler({ ...state });
    } else if (message?.type === 'keyboardCover') {
      cover = Math.max(0, Number(message.px) || 0);
      for (const handler of handlers.get('keyboardCover') || []) handler(cover);
    } else if (message?.type === 'tick') {
      post({ type: 'tock' });
      for (const handler of handlers.get('tick') || []) handler(message);
    } else if (message?.type === 'clipboard') {
      const read = clipboardReads.get(message.id);
      clipboardReads.delete(message.id);
      read?.(typeof message.text === 'string' ? message.text : null);
    } else if (typeof message?.type === 'string') {
      for (const handler of handlers.get(message.type) || []) handler(message);
    }
  }

  // The app keeps a watched session's page running by telling the browser that it is still
  // shown (a hidden page's timers stop after a minute and the page is then frozen), and says
  // itself when it is out of sight. The page's visibility is made to answer accordingly, with
  // its `visibilitychange` event, so the rest of the viewer reads it as in a browser.
  if (present && page) {
    const found = (name) => {
      for (let at = page; at; at = Object.getPrototypeOf(at)) {
        const own = Object.getOwnPropertyDescriptor(at, name);
        if (own) return own;
      }
      return null;
    };
    const shown = found('visibilityState');
    const real = () => (shown?.get ? shown.get.call(page) : (shown?.value ?? 'visible'));
    try {
      Object.defineProperty(page, 'visibilityState', { configurable: true, get: () => (state.inSight ? real() : 'hidden') });
      Object.defineProperty(page, 'hidden', { configurable: true, get: () => page.visibilityState !== 'visible' });
    } catch {
      // A page that does not allow it keeps its own answer.
    }
  }

  if (present) {
    if (typeof port.addEventListener === 'function') port.addEventListener('message', receive);
    else port.onmessage = receive;
  }

  return {
    /** Whether the viewer runs inside the Android app. */
    present,

    /**
     * Says hello and keeps the app told whether a session is live (`hasSession()`), so it can
     * hold its background service and keep the screen on only while one is.
     */
    start({ hasSession }) {
      if (!present || sessionTimer) return;
      post({ type: 'hello', keyboardCover: true });
      const check = () => {
        const live = Boolean(hasSession());
        if (live === sessionLive) return;
        sessionLive = live;
        post({ type: 'session', live });
      };
      check();
      sessionTimer = timers.setInterval(check, SESSION_CHECK_MS);
    },

    /**
     * True while the app keeps the session alive in the background: the page is hidden then,
     * but still watched, so stream sampling (and the finished-job alert) goes on.
     */
    watchedInBackground: () => present && state.watched,

    /** Something runs on the remote screen (or stopped): the app shows it round the camera. */
    setWorking(on) {
      const now = Boolean(on);
      if (!present || now === working) return;
      working = now;
      post({ type: 'working', on: now });
    },

    /**
     * A long job finished while the page was hidden: the app raises a notification if it is
     * not on screen. `details` ({ busySeconds, ranSeconds, quietSeconds }) go to its log.
     */
    notifyJobDone(text, details = {}) {
      const message = { type: 'jobDone', text: String(text ?? '') };
      for (const key of ['busySeconds', 'ranSeconds', 'quietSeconds']) {
        if (Number.isFinite(details[key])) message[key] = Math.round(details[key]);
      }
      post(message);
    },

    /** A change of the finished-job watch ({ event, ... }), written to the app's log. */
    tellJobWatch(details) {
      post({ ...details, type: 'jobWatch' });
    },

    /**
     * True while the app is out of sight. It keeps a watched session's page running by telling
     * it that it is still shown, so the page's own visibility does not say.
     */
    outOfSight: () => present && state.inSight === false,

    /** Whether the app keeps a list of computers it can show (older apps do not). */
    listsComputers: () => present && state.computers,

    /** Asks the app for its list of computers, to switch to another one. */
    showComputers() {
      if (present && state.computers) post({ type: 'computers' });
    },

    /** 'terminal' (no suggestions, autocorrect or auto spacing) or 'normal'. */
    keyboardMode: () => state.keyboard,

    setKeyboardMode(mode) {
      if (!present || !KEYBOARD_MODES.includes(mode)) return;
      state.keyboard = mode;
      post({ type: 'keyboard', mode });
    },

    /** The phone's clipboard text as the app reads it; null outside the app or when refused. */
    readClipboard() {
      if (!present) return Promise.resolve(null);
      const id = nextRead++;
      return new Promise((resolve) => {
        const timer = timers.setTimeout(() => {
          clipboardReads.delete(id);
          resolve(null);
        }, CLIPBOARD_WAIT_MS);
        clipboardReads.set(id, (text) => {
          timers.clearTimeout(timer);
          resolve(text);
        });
        post({ type: 'clipboard', id });
      });
    },

    /**
     * CSS pixels of the page's bottom under the on-screen keyboard. The app draws its keyboard
     * over the page instead of shrinking it, so the browser's own viewport figures do not show it.
     */
    keyboardCover: () => cover,

    /** The app's state as last told: { keyboard, watched, nativeVideo, arrayBuffers, known }. */
    state: () => ({ ...state }),

    /** Calls `handler(message)` for each message of `type` from the app ('state' included). */
    on(type, handler) {
      if (!handlers.has(type)) handlers.set(type, new Set());
      handlers.get(type).add(handler);
      return () => handlers.get(type)?.delete(handler);
    },

    /** Sends one JSON message to the app. */
    send: post,

    /** Sends binary data (an ArrayBuffer) to the app; false when it could not go. */
    sendBuffer(buffer) {
      if (!present) return false;
      try {
        port.postMessage(buffer);
        return true;
      } catch {
        return false;
      }
    },
  };
}

const shell = createNativeShell();

export const inNativeShell = () => shell.present;
export const startNativeShell = shell.start;
export const watchedInBackground = shell.watchedInBackground;
export const notifyJobDone = shell.notifyJobDone;
export const tellShellWorking = shell.setWorking;
export const tellShellJobWatch = shell.tellJobWatch;
/** Calls `handler()` on each of the app's background ticks. */
export const onShellTick = (handler) => shell.on('tick', handler);
export const showShellComputers = shell.showComputers;
/** Calls `handler(listed)` now and whenever the app says whether it lists computers. */
export const onShellComputers = (handler) => {
  handler(shell.listsComputers());
  return shell.on('state', () => handler(shell.listsComputers()));
};
export const keyboardMode = shell.keyboardMode;
export const setKeyboardMode = shell.setKeyboardMode;
export const readShellClipboard = shell.readClipboard;
export const shellKeyboardCover = shell.keyboardCover;
/** Calls `handler(px)` whenever the app's keyboard covers more or less of the page. */
export const onShellKeyboardCover = (handler) => shell.on('keyboardCover', handler);
/** The shell object itself, for modules that speak their own messages (native video). */
export const nativeShell = shell;
