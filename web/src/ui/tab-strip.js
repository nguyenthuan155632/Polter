// The tabs of a shared terminal window as a strip of chips in the top right corner of the
// picture: the selected one marked, titles cut short at the end (the start names the session),
// and a tap shows that tab on the host. The host sends the list when a window is shared and
// whenever a tab, a title or the selection changes ('window' message, state 'tabs').
import { make } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';

/** Longest title shown on a chip, in characters (the ellipsis included). */
export const TITLE_CHARS = 40;
/** Below this height of the visible page, an open keyboard leaves no room for the strip. */
export const KEYBOARD_ROOM = 560;
/** Most tabs taken from one message. */
const MOST_TABS = 64;

/**
 * The tabs in a host message or answer (`[{"id","title","selected"}]`), checked; null when
 * the value is not a list. Tabs without an id are dropped; one tab at most is selected.
 */
export function readTabs(raw) {
  if (!Array.isArray(raw)) return null;
  const tabs = [];
  let selected = false;
  for (const item of raw.slice(0, MOST_TABS)) {
    if (typeof item?.id !== 'string' || !item.id) continue;
    const mark = item.selected === true && !selected;
    selected ||= mark;
    tabs.push({ id: item.id, title: typeof item.title === 'string' ? item.title : '', selected: mark });
  }
  return tabs;
}

/**
 * A title for a chip: spaces folded, cut to `max` characters with an ellipsis at the end,
 * so the start (a spinner, a session's name) stays. An empty title names the tab by place.
 */
export function shortTitle(title, place, max = TITLE_CHARS) {
  const clean = String(title ?? '').replace(/\s+/g, ' ').trim();
  if (!clean) return t('tabs.untitled', { n: place + 1 });
  const chars = Array.from(clean);
  if (chars.length <= max) return clean;
  return `${chars.slice(0, Math.max(1, max - 1)).join('').trimEnd()}…`;
}

// The glyphs a program turns at the start of its title while it works.
const SPINNER = /^[\u25d0-\u25d3\u25f4-\u25f7\u2800-\u28ff]\s*/u;

/**
 * A chip's text: the shortened title, with a turning glyph at its start replaced by a steady
 * dot. The host reads titles every second or two, so a turning glyph would only flicker.
 */
export function chipText(title, place) {
  return shortTitle(String(title ?? '').replace(SPINNER, '\u25cf '), place);
}

/**
 * Whether the strip shows: a window is shared (not the whole display, nor the lock screen in
 * its place) and has more than one tab, and no open keyboard leaves too little room.
 */
export function stripShown({ tabs, windowShared, locked, keyboardOpen, viewportHeight }) {
  if (!windowShared || locked || !Array.isArray(tabs) || tabs.length < 2) return false;
  return !(keyboardOpen && viewportHeight < KEYBOARD_ROOM);
}

/**
 * What the strip knows: the host's latest list for a window, and a tab tapped whose switch
 * is still on its way (marked at once; the host's answer settles it, its messages meanwhile
 * keep the mark).
 */
export class TabModel {
  window = null;
  tabs = [];
  pending = null;

  /** The host's list for window `window`. */
  fromHost(window, tabs) {
    if (typeof window !== 'string' || !Array.isArray(tabs)) return;
    this.window = window;
    this.tabs = tabs;
  }

  /** The tabs of window `windowId` as shown: the tapped tab marked while its switch runs. */
  shown(windowId) {
    if (!windowId || windowId !== this.window) return [];
    if (this.pending === null || !this.tabs.some((tab) => tab.id === this.pending)) return this.tabs;
    return this.tabs.map((tab) => ({ ...tab, selected: tab.id === this.pending }));
  }

  /** Tab `id` was tapped. */
  choose(id) {
    this.pending = id;
  }

  /** The switch ended: with the host's answer, or without one (failed: the host's list stands). */
  settle(answer) {
    this.pending = null;
    if (answer) this.fromHost(answer.window, readTabs(answer.tabs));
  }

  /** Forgets everything (a new session). */
  clear() {
    this.window = null;
    this.tabs = [];
    this.pending = null;
  }
}

/**
 * Builds the tabs' corner in `parent`: a small button that counts the tabs, and under it,
 * while it is open, one chip per tab stacked downwards. `getWindow()` gives the shared window
 * (or null), `isLocked()` whether the lock screen shows in its place, `keyboardOpen()` whether
 * the on-screen keyboard is up, `getSession()` the live session, `showToast(text)` a notice.
 * Answers { receive(message), answer(window), refresh() }.
 */
export function mountTabStrip({ parent, getWindow, isLocked, keyboardOpen, getSession, showToast }) {
  const model = new TabModel();
  const strip = make('div', null, 'tab-strip');
  strip.id = 'tab-strip';
  strip.hidden = true;
  const toggle = make('button', null, 'tab-toggle');
  toggle.type = 'button';
  toggle.setAttribute('aria-expanded', 'false');
  toggle.innerHTML =
    '<svg class="icon" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
    '<path d="M1.75 12.25v-6.5A1.75 1.75 0 0 1 3.5 4h2.6l1.4 1.75h5A1.75 1.75 0 0 1 14.25 7.5v4.75Z" /></svg>';
  const count = make('span', '', 'tab-count');
  toggle.append(count);
  const list = make('div', null, 'tab-list');
  list.setAttribute('role', 'tablist');
  list.hidden = true;
  strip.append(toggle, list);
  parent.append(strip);
  let drawn = '';
  let session = null;

  /** Opens the stack of tabs or folds it away. */
  function open(wanted) {
    list.hidden = !wanted;
    toggle.setAttribute('aria-expanded', String(wanted));
  }
  toggle.onclick = () => open(list.hidden);
  // A touch anywhere else folds the stack away.
  globalThis.document?.addEventListener?.('pointerdown', (event) => {
    if (!list.hidden && !strip.contains(event.target)) open(false);
  }, true);

  async function pick(tab) {
    const link = getSession();
    const shared = getWindow();
    if (!link?.id || !shared) return;
    model.choose(tab.id);
    open(false);
    refresh();
    try {
      const answer = await hostRequest(`/api/sessions/${encodeURIComponent(link.id)}/tab`, 'POST', {
        windowId: shared.id,
        tab: tab.id,
        title: tab.title,
      });
      model.settle(answer);
    } catch {
      model.settle(null);
      showToast?.(t('tabs.failed'));
    }
    refresh();
  }

  // One chip per tab, kept from one drawing to the next: only what changed is written, so a
  // title that changes does not make the stack blink.
  const chips = [];

  function newChip() {
    const button = make('button', '', 'tab-chip');
    button.type = 'button';
    button.setAttribute('role', 'tab');
    button.onclick = () => button.tab && pick(button.tab);
    return button;
  }

  function fill(button, tab, place) {
    button.tab = tab;
    const text = chipText(tab.title, place);
    if (button.textContent !== text) button.textContent = text;
    const selected = String(tab.selected);
    if (button.getAttribute('aria-selected') !== selected) button.setAttribute('aria-selected', selected);
    const label = tab.title.trim() ? tab.title : text;
    if (button.title !== label) {
      button.title = label;
      button.setAttribute('aria-label', label);
    }
  }

  /** Draws the strip for what is shared now. */
  function refresh() {
    const link = getSession();
    if (link !== session) {
      session = link;
      model.clear();
    }
    const shared = getWindow();
    const tabs = model.shown(shared?.id);
    const shown = stripShown({
      tabs,
      windowShared: Boolean(shared),
      locked: isLocked(),
      keyboardOpen: keyboardOpen(),
      viewportHeight: globalThis.visualViewport?.height ?? globalThis.innerHeight ?? Infinity,
    });
    strip.hidden = !shown;
    if (!shown) {
      open(false);
      return;
    }
    toggle.setAttribute('aria-label', `${t('tabs.label')}: ${tabs.length}`);
    list.setAttribute('aria-label', t('tabs.label'));
    const key = JSON.stringify([t('tabs.untitled', { n: 1 }), tabs]);
    if (key === drawn) return;
    drawn = key;
    count.textContent = String(tabs.length);
    while (chips.length < tabs.length) {
      const button = newChip();
      chips.push(button);
      list.append(button);
    }
    while (chips.length > tabs.length) chips.pop().remove();
    tabs.forEach((tab, place) => fill(chips[place], tab, place));
  }

  /** A host message `{"state":"tabs","window","tabs"}`. */
  function receive(message) {
    const tabs = readTabs(message?.tabs);
    if (tabs === null) return;
    if (getSession() !== session) refresh();
    model.fromHost(message.window, tabs);
    refresh();
  }

  /** The `window` of an answer that shared a window: its `tabs`, when given. */
  function answer(window) {
    const tabs = readTabs(window?.tabs);
    if (tabs === null || typeof window?.id !== 'string') return;
    if (getSession() !== session) refresh();
    model.fromHost(window.id, tabs);
    refresh();
  }

  globalThis.addEventListener?.('resize', refresh);
  globalThis.visualViewport?.addEventListener?.('resize', refresh);
  return { receive, answer, refresh };
}
