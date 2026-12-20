// The window switcher of touch screens: a see-through round button on the other side of the
// on-screen mouse opens a stack of cards rising from the bottom, one per host window (the
// front window nearest the thumb) and, last, one per display for the whole display. A tap on
// a card shows it; a tap outside, on the button or Escape closes the stack, and nothing of
// that tap reaches the host. Where the window is chosen at the computer (GNOME and KDE on
// Wayland) one card starts that choice in place of the windows.
import { sameChoice } from '../../app/window-share.js';
import { byId, make } from '../../core/dom.js';
import { t } from '../../i18n/translate.js';
import { fetchWindows, windowLabel } from '../panels/display-rows.js';
import { ThumbnailLoader, thumbnailPath, thumbnailWidth } from './thumbnail-loader.js';

/** The box a preview is drawn in, in CSS pixels: every card has the same, so nothing jumps. */
export const PREVIEW_BOX = { width: 88, height: 60 };

/** Width and height of a window's shape fitted into the preview box. */
export function previewShape({ width, height }) {
  if (!(width > 0 && height > 0)) return { ...PREVIEW_BOX };
  const scale = Math.min(PREVIEW_BOX.width / width, PREVIEW_BOX.height / height);
  return { width: Math.round(width * scale), height: Math.round(height * scale) };
}

/**
 * Calls `onVisible(element)` once for each of `elements` that comes into sight in `root`.
 * Answers stop(). Without IntersectionObserver every element counts as in sight.
 */
export function watchVisible(elements, root, onVisible) {
  const Observer = globalThis.IntersectionObserver;
  if (typeof Observer !== 'function') {
    for (const element of elements) onVisible(element);
    return () => {};
  }
  const observer = new Observer(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        observer.unobserve(entry.target);
        onVisible(entry.target);
      }
    },
    { root },
  );
  for (const element of elements) observer.observe(element);
  return () => observer.disconnect();
}

function card(className, current, onPick) {
  const button = make('button', null, className);
  button.type = 'button';
  if (current) {
    button.classList.add('current');
    button.setAttribute('aria-current', 'true');
  }
  button.onclick = onPick;
  return button;
}

function shownMark() {
  return make('span', t('stack.shown'), 'stack-shown');
}

/**
 * Installs the switcher. `getHost()`, `getWindow()` and `getDisplay()` describe what is
 * shown; `selectWindow(row)` and `selectDisplay(display, push)` switch; `pickWindow()` has
 * the window chosen at the computer, resolving to true once shared, and `isPickingWindow()`
 * tells whether that choice is awaited; `input.releaseAll()`
 * lets go of anything held before the stack takes the focus; `stage` gets the focus back.
 * `listWindows`, `newLoader` and `observe` stand in for the host and the browser in tests.
 * Answers { open(), close(), toggle(), isOpen(), refresh(wanted) }.
 */
export function mountWindowStack({
  getHost,
  getWindow,
  getDisplay,
  selectWindow,
  selectDisplay,
  pickWindow,
  isPickingWindow = () => false,
  input,
  stage,
  listWindows = fetchWindows,
  newLoader = () => new ThumbnailLoader(),
  observe = watchVisible,
}) {
  const button = byId('pad-windows-button');
  const shell = byId('app-shell');
  const scrim = make('div', null, 'stack-scrim');
  scrim.id = 'window-stack-scrim';
  scrim.hidden = true;
  const sheet = make('div', null, 'stack-sheet');
  sheet.id = 'window-stack';
  sheet.hidden = true;
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  const list = make('div', null, 'stack-list');
  sheet.append(list);
  shell.append(scrim, sheet);
  button.setAttribute('aria-controls', sheet.id);
  button.setAttribute('aria-expanded', 'false');

  /** Bumped at every opening and closing: a list read for an earlier opening is dropped. */
  let opening = 0;
  let loader = null;
  let stopWatching = () => {};

  const isOpen = () => !sheet.hidden;

  function close() {
    if (!isOpen()) return;
    opening += 1;
    loader?.close();
    loader = null;
    stopWatching();
    stopWatching = () => {};
    sheet.hidden = true;
    scrim.hidden = true;
    shell.classList.remove('stack-open');
    button.setAttribute('aria-expanded', 'false');
    list.replaceChildren();
    stage?.focus?.({ preventScroll: true });
  }

  function chooseWindow(shared) {
    const same = sameChoice(getWindow(), shared.id);
    close();
    if (!same) selectWindow(shared);
  }

  function chooseDisplay(display) {
    const same = !getWindow() && getDisplay()?.id === display.id;
    close();
    if (!same) selectDisplay(display, true);
  }

  function displayCards() {
    const displays = getHost()?.displays || [];
    return displays.map((display) => {
      const current = !getWindow() && getDisplay()?.id === display.id;
      const pick = card('stack-card stack-display', current, () => chooseDisplay(display));
      const glyph = make('span', null, 'stack-glyph');
      glyph.setAttribute('aria-hidden', 'true');
      const text = make('span', null, 'screen-text');
      text.append(make('span', t('stack.wholeDisplay'), 'screen-name'));
      if (displays.length > 1 || display.name) text.append(make('span', display.name, 'screen-title'));
      pick.append(glyph, text);
      if (current) pick.append(shownMark());
      return pick;
    });
  }

  function note(text, className = 'stack-note') {
    const line = make('p', text, className);
    line.setAttribute('role', 'status');
    return line;
  }

  // One card per window: its preview box (when the host draws previews), app and title.
  function windowCard(shared, previews) {
    const current = sameChoice(getWindow(), shared.id);
    const pick = card('stack-card stack-window', current, () => chooseWindow(shared));
    if (previews) {
      const box = make('span', null, 'stack-preview');
      box.setAttribute('aria-hidden', 'true');
      const shape = make('span', null, 'stack-shape');
      const size = previewShape(shared);
      shape.style.width = `${size.width}px`;
      shape.style.height = `${size.height}px`;
      box.append(shape);
      pick.append(box);
      pick.preview = { shape, size };
    }
    pick.append(windowLabel(shared, { size: false }));
    if (current) pick.append(shownMark());
    return pick;
  }

  // Previews for the cards in sight, front window first; a card without one stays a text card.
  function loadPreviews(cards, windows) {
    loader = newLoader();
    const own = loader;
    const density = globalThis.window?.devicePixelRatio || 1;
    const rankOf = new Map(cards.map((element, rank) => [element, rank]));
    stopWatching = observe(cards, list, (element) => {
      const rank = rankOf.get(element);
      const { shape, size } = element.preview;
      const path = thumbnailPath(windows[rank].id, thumbnailWidth(size.width, density));
      own.want(
        rank,
        path,
        (url) => {
          const picture = make('img', null, 'stack-picture');
          picture.alt = '';
          picture.decoding = 'async';
          picture.onload = () => shape.classList.add('loaded');
          picture.src = url;
          shape.append(picture);
        },
        () => shape.classList.add('missing'),
      );
    });
  }

  // The card that has the window chosen at the computer: waiting while the host does. The
  // stack stays open meanwhile and closes once the window is shown; after a refusal, which
  // the picker shows, the card is offered again.
  function pickCard() {
    const waiting = isPickingWindow();
    const pick = card('stack-card stack-window stack-pick', false, async () => {
      if (isPickingWindow()) return;
      const picked = pickWindow();
      showPicker();
      const shown = await picked;
      // The stack may have been closed meanwhile, or opened again on the waiting card.
      if (!isOpen()) return;
      if (shown) close();
      else showPicker();
    });
    pick.disabled = waiting;
    pick.setAttribute('aria-busy', String(waiting));
    const text = make('span', null, 'screen-text');
    text.append(
      make('span', t(waiting ? 'windows.picking' : 'windows.pick'), 'screen-name'),
      make('span', t('windows.pickNote'), 'screen-title'),
    );
    pick.append(text);
    return pick;
  }

  // The window shared now when it was chosen at the computer, the card to choose one, and the
  // displays.
  function showPicker() {
    const shared = getWindow();
    const cards = shared?.picked ? [windowCard(shared, false)] : [];
    const pick = pickCard();
    list.replaceChildren(...cards, pick, ...displayCards());
    if (isOpen()) (list.querySelector('.current') || pick).focus?.({ preventScroll: true });
  }

  const choosesAtComputer = () => getHost()?.windowPicker === true && typeof pickWindow === 'function';

  async function open() {
    if (isOpen()) return;
    input?.releaseAll?.();
    const asked = ++opening;
    sheet.setAttribute('aria-label', t('stack.label'));
    const picker = choosesAtComputer();
    if (picker) showPicker();
    else list.replaceChildren(note(t('windows.loading')), ...displayCards());
    sheet.hidden = false;
    scrim.hidden = false;
    shell.classList.add('stack-open');
    button.setAttribute('aria-expanded', 'true');
    if (picker) {
      (list.querySelector('.current') || list.querySelector('.stack-pick'))?.focus?.({ preventScroll: true });
      return;
    }
    list.querySelector('button')?.focus?.({ preventScroll: true });
    let windows;
    try {
      windows = await listWindows();
    } catch (error) {
      if (asked !== opening) return;
      list.replaceChildren(note(t('stack.failed', { error: error.message }), 'stack-note stack-error'), ...displayCards());
      return;
    }
    if (asked !== opening) return;
    const previews = getHost()?.windowThumbnails === true;
    const cards = windows.map((shared) => windowCard(shared, previews));
    list.replaceChildren(...(cards.length ? cards : [note(t('windows.none'))]), ...displayCards());
    (list.querySelector('.current') || cards[0])?.focus?.({ preventScroll: true });
    if (previews && cards.length) loadPreviews(cards, windows);
  }

  const toggle = () => (isOpen() ? close() : open());
  button.onclick = toggle;
  // Going back moves to another display or window: the open stack would describe the old one.
  globalThis.window?.addEventListener?.('popstate', close);

  // A tap outside closes the stack and goes no further: not to the stage, and with its
  // default prevented, not as a mouse click the browser makes up afterwards.
  const swallow = (event) => {
    if (event.cancelable) event.preventDefault();
    event.stopPropagation();
  };
  scrim.addEventListener('touchstart', swallow, { passive: false });
  scrim.addEventListener('touchmove', swallow, { passive: false });
  scrim.addEventListener('touchend', (event) => {
    swallow(event);
    close();
  }, { passive: false });
  scrim.addEventListener('mousedown', (event) => {
    swallow(event);
    close();
  });
  scrim.addEventListener('contextmenu', swallow);
  sheet.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      swallow(event);
      close();
      return;
    }
    if (event.key !== 'Tab') return;
    // The focus stays in the stack while it is open.
    const buttons = [...list.querySelectorAll('button')];
    if (!buttons.length) return;
    const [first, last] = [buttons[0], buttons.at(-1)];
    const active = globalThis.document?.activeElement;
    if (event.shiftKey && active === first) {
      swallow(event);
      last.focus();
    } else if (!event.shiftKey && active === last) {
      swallow(event);
      first.focus();
    }
  });

  return {
    open,
    close,
    toggle,
    isOpen,
    /** Shows the button when `wanted` on hosts that share windows; closes the stack otherwise. */
    refresh(wanted) {
      const shown = Boolean(wanted) && getHost()?.windowSharing === true;
      button.hidden = !shown;
      if (!shown) close();
    },
  };
}
