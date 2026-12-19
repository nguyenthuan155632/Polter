// Resolution controls shown in the display popover: Retina scale, "match my screen",
// restore and the virtual display fallback for macOS hosts (Linux hosts get the same controls
// in device pixels, with a menu of the display's modes in place of the scale), a resolution
// list for Windows hosts.
import { hostRequest } from '../core/http.js';
import { t, translateTree } from '../i18n/translate.js';
import { matchTargetFor } from './resolution.js';

const STATUS_ROUTE = '/api/status';
const DISPLAYS_ROUTE = '/api/displays';
const displayRoute = (displayId) => `${DISPLAYS_ROUTE}/${encodeURIComponent(displayId)}`;

const formatSize = ({ width, height }) => `${width} × ${height}`;
const sameSize = (a, b) => a.width === b.width && a.height === b.height;

let changesStarted = 0;

/** Increases on every mode change this viewer starts; lets status reads detect they are stale. */
export function modeChangeCounter() {
  return changesStarted;
}

/**
 * A copy of the controls template with what both hosts' controls share: a lifetime that ends
 * on close(), a lock held while a mode change is in flight, and the "match my screen" caption.
 */
function openPanel() {
  const template = document.getElementById('mode-controls-template');
  const root = template.content.firstElementChild.cloneNode(true);
  translateTree(root);
  const lifetime = new AbortController();
  const matchButton = root.querySelector('[data-match]');
  let changing = false;

  const panel = {
    root,
    matchButton,
    restoreButton: root.querySelector('[data-restore]'),
    note: root.querySelector('[data-message]'),
    /** False once closed or removed from the page. */
    get live() {
      return root.isConnected && !lifetime.signal.aborted;
    },
    get changing() {
      return changing;
    },
    /** Labels the match button with the viewer's size; it is disabled when already matched. */
    captionMatch(size, matched) {
      matchButton.disabled = matched;
      matchButton.textContent = t(matched ? 'modes.matched' : 'modes.matchSize', { size: formatSize(size) });
    },
    /**
     * Runs one mode change with the controls disabled. Does nothing while another is running.
     * onFailure(error) runs only if the panel is still live.
     */
    async change(work, onFailure) {
      if (changing || !panel.live) return;
      changesStarted += 1;
      changing = root.disabled = true;
      try {
        await work();
      } catch (error) {
        if (panel.live) onFailure(error);
      } finally {
        changing = root.disabled = false;
      }
    },
    /** Redraws whenever the size of the viewer's screen may have changed. */
    followViewerScreen(redraw) {
      const { signal } = lifetime;
      window.addEventListener('resize', redraw, { signal });
      document.addEventListener('fullscreenchange', redraw, { signal });
    },
    onWindowFocus(listener) {
      window.addEventListener('focus', listener, { signal: lifetime.signal });
    },
    close: () => lifetime.abort(),
  };
  return panel;
}

const backingFactor = (hiDPI) => (hiDPI ? 2 : 1);

/**
 * Mounts the macOS controls for display `id` into `container`; for a Linux host, the scale row
 * becomes a menu of the display's modes. onChange(display, applied) runs
 * with the updated display after each status refresh (applied false) or mode change (applied
 * true). Returns a function that detaches the window listeners.
 */
export function mountMacModeControls(container, id, onChange, initialHost) {
  const panel = openPanel();
  const { root, matchButton, restoreButton, note } = panel;
  container.append(root);
  const factorButtons = [...root.querySelectorAll('[data-scale]')];
  const factorHint = root.querySelector('[data-scale-note]');
  const virtualButton = root.querySelector('[data-virtual]');
  const modeRoute = `${displayRoute(id)}/mode`;

  const platform = initialHost?.platform ?? 'macos';
  const hostIsMac = platform === 'macos';
  const virtualAllowed = initialHost?.virtualDisplays !== false;
  const menu = hostIsMac ? null : modeMenu(root, (width, height) => switchMode({ width, height, hiDPI: false }));
  let display;
  let virtualExists = false;
  let pickedFactor;
  let virtualOffered = false;

  function adopt(displays) {
    display = displays?.find((entry) => entry.id === id);
    virtualExists = Boolean(displays?.some((entry) => entry.isVirtual));
  }

  const viewerFactor = () => pickedFactor ?? backingFactor(window.devicePixelRatio >= 1.5);
  const hostFactor = () => backingFactor(display.pixelWidth / display.width >= 1.5);
  const viewerMode = () => (hostIsMac ? matchTargetFor('macos', { hiDPI: viewerFactor() === 2 }) : matchTargetFor(platform));

  // A virtual display takes any mode; a physical one only those it lists (when it lists any).
  function offersMode(width, height, factor) {
    const { isVirtual, modes } = display;
    if (isVirtual || !Array.isArray(modes)) return true;
    return modes.some((mode) => mode[0] === width && mode[1] === height && mode[2] === factor);
  }

  function showsMode({ width, height, hiDPI }) {
    const factor = backingFactor(hiDPI);
    return sameSize(display, { width, height }) &&
      display.pixelWidth === width * factor &&
      display.pixelHeight === height * factor;
  }

  function say(text) {
    note.textContent = text;
    note.hidden = !text;
  }

  function drawFactorButtons() {
    const current = display ? hostFactor() : viewerFactor();
    for (const button of factorButtons) {
      const factor = Number(button.dataset.scale);
      const pressed = factor === current;
      button.setAttribute('aria-pressed', String(pressed));
      button.disabled = !display || !(pressed || offersMode(display.width, display.height, factor));
    }
  }

  function draw() {
    // The note explains macOS scaling; other hosts scale differently.
    factorHint.hidden = [1, 2].includes(window.devicePixelRatio) || !hostIsMac;
    if (menu) menu.draw(display);
    else drawFactorButtons();
    if (!display) return;
    const physical = !display.isVirtual;
    // A physical display that reports an empty mode list cannot be changed at all.
    root.hidden = physical && Array.isArray(display.modes) && !display.modes.length;
    if (root.hidden) return;

    const wanted = viewerMode();
    matchButton.hidden = physical && !offersMode(wanted.width, wanted.height, backingFactor(wanted.hiDPI));
    if (matchButton.hidden) {
      virtualButton.hidden = true;
    } else {
      panel.captionMatch(wanted, showsMode(wanted));
      const monitorHint = hostIsMac ? 'modes.matchMonitorHint' : 'modes.matchMonitorHintPc';
      matchButton.title = t(physical ? monitorHint : 'modes.matchVirtualHint');
      virtualButton.hidden = !(physical && virtualOffered);
    }
    restoreButton.hidden = !display.canRestore;
  }

  // Re-reads the host's displays, unless a mode change starts before the answer arrives.
  async function reload() {
    const current = () => panel.live && !panel.changing;
    if (!current()) return;
    const changesBefore = changesStarted;
    try {
      const host = await hostRequest(STATUS_ROUTE);
      if (!current() || changesBefore !== changesStarted) return;
      adopt(host.displays);
      if (!display) throw new Error(t('start.displayGone'));
      onChange(display, false);
      draw();
    } catch (error) {
      if (!panel.live) return;
      matchButton.disabled = true;
      say(error.message);
    }
  }

  function withdrawVirtualOffer() {
    virtualOffered = false;
    virtualButton.hidden = true;
    say('');
  }

  function sayAndDraw(error) {
    say(error.message);
    draw();
  }

  // Posts a mode for this display. `settled` runs once the host has switched; a 422 answer
  // (the physical display has no such mode) offers a virtual display when `fallBack` is set.
  function switchMode(body, { settled, fallBack = false } = {}) {
    return panel.change(async () => {
      withdrawVirtualOffer();
      display = await hostRequest(modeRoute, 'POST', body);
      changesStarted += 1;
      if (panel.live) {
        settled?.();
        draw();
      }
      await onChange(display, true);
    }, (error) => {
      if (!fallBack || error.status !== 422 || display?.isVirtual) {
        sayAndDraw(error);
        return;
      }
      if (!virtualAllowed) {
        sayAndDraw(error);
        return;
      }
      virtualOffered = true;
      virtualButton.hidden = false;
      say('');
    });
  }

  // Moves the session to a virtual display of the viewer's size, creating one if needed.
  function openVirtualDisplay() {
    return panel.change(async () => {
      withdrawVirtualOffer();
      const route = virtualExists ? `${DISPLAYS_ROUTE}/virtual/mode` : DISPLAYS_ROUTE;
      const created = await hostRequest(route, 'POST', viewerMode());
      if (panel.live) location.assign(`/display/${encodeURIComponent(created.id)}`);
    }, sayAndDraw);
  }

  function chooseFactor(factor) {
    if (!display || hostFactor() === factor) return;
    const { width, height } = display;
    switchMode({ width, height, hiDPI: factor === 2 }, {
      fallBack: true,
      settled() {
        pickedFactor = factor;
      },
    });
  }

  matchButton.onclick = () => switchMode(viewerMode(), { fallBack: true });
  restoreButton.onclick = () => switchMode({ restore: true }, {
    settled() {
      pickedFactor = undefined;
    },
  });
  virtualButton.onclick = openVirtualDisplay;
  for (const button of factorButtons) {
    button.onclick = () => chooseFactor(Number(button.dataset.scale));
  }

  adopt(initialHost?.displays);
  draw();
  reload();
  panel.onWindowFocus(reload);
  panel.followViewerScreen(draw);
  return panel.close;
}

/**
 * Puts a menu of the display's 1× modes (`display.modes`, [width, height, factor] rows) in
 * place of the scale row; pick(width, height) runs for a chosen one. The row is hidden while
 * the display lists no modes.
 */
function modeMenu(root, pick) {
  const field = root.querySelector('.field');
  const caption = document.createElement('span');
  const select = document.createElement('select');
  caption.textContent = t('modes.hostResolution');
  select.setAttribute('aria-label', caption.textContent);
  field.replaceChildren(caption, select);
  select.onchange = () => {
    const [picked] = select.selectedOptions;
    if (picked) pick(Number(picked.dataset.width), Number(picked.dataset.height));
  };
  return {
    draw(display) {
      const sizes = Array.isArray(display?.modes) ? display.modes.filter((mode) => mode[2] === 1) : [];
      field.hidden = sizes.length === 0;
      if (field.hidden) return;
      const current = { width: display.pixelWidth || display.width, height: display.pixelHeight || display.height };
      if (!sizes.some(([width, height]) => sameSize({ width, height }, current))) sizes.unshift([current.width, current.height, 1]);
      select.replaceChildren(...sizes.map(([width, height]) => {
        const option = new Option(formatSize({ width, height }));
        Object.assign(option.dataset, { width, height });
        return option;
      }));
      select.value = formatSize(current);
    },
  };
}

// Resolution lists of Windows displays, kept for the life of the page.
const resolutionLists = new Map();

/**
 * Mounts the Windows controls: a resolution menu, "match my screen" and restore. Mode
 * requests carry the session id from sessionId(). Returns a function that detaches the
 * window listeners.
 */
export function mountWindowsModeControls(container, display, onChange, sessionId) {
  const panel = openPanel();
  const { root, matchButton, restoreButton, note } = panel;
  const route = displayRoute(display.id);
  const caption = document.createElement('span');
  const menu = document.createElement('select');
  caption.textContent = t('modes.hostResolution');
  menu.setAttribute('aria-label', caption.textContent);
  root.querySelector('.field').replaceChildren(caption, menu);

  let fetchedList = resolutionLists.get(display.id) ?? null;
  const resolutions = () => (Array.isArray(display.modes) ? display.modes : fetchedList);
  const displaySize = () => ({ width: display.pixelWidth, height: display.pixelHeight });
  const viewerSize = () => {
    const { width, height } = matchTargetFor('windows');
    return { width, height };
  };

  function draw() {
    const wanted = viewerSize();
    const current = displaySize();
    const matched = sameSize(wanted, current);
    matchButton.hidden = !matched && !resolutions()?.some((mode) => sameSize(mode, wanted));
    panel.captionMatch(wanted, matched);
    restoreButton.hidden = !display.canRestore;
    menu.value = formatSize(current);
  }

  // Lists the display's resolutions, always including the one it is showing now.
  function fillMenu(list) {
    const current = displaySize();
    const sizes = Array.isArray(list) ? [...list] : [];
    if (!sizes.some((mode) => sameSize(mode, current))) sizes.unshift(current);
    menu.replaceChildren(...sizes.map(({ width, height }) => {
      const option = new Option(formatSize({ width, height }));
      Object.assign(option.dataset, { width, height });
      return option;
    }));
  }

  function showError(error) {
    note.textContent = error.message;
    note.hidden = false;
  }

  function switchMode(body) {
    return panel.change(async () => {
      note.hidden = true;
      display = await hostRequest(`${route}/mode`, 'POST', { ...body, sessionID: sessionId() });
      changesStarted += 1;
      if (panel.live) draw();
      await onChange(display, true);
    }, (error) => {
      draw();
      showError(error);
    });
  }

  async function loadResolutions() {
    try {
      const list = await hostRequest(`${route}/modes`);
      if (!panel.live) return;
      if (Array.isArray(list)) {
        fetchedList = list;
        resolutionLists.set(display.id, list);
        fillMenu(list);
      }
      draw();
    } catch (error) {
      if (panel.live) showError(error);
    }
  }

  matchButton.onclick = () => switchMode(viewerSize());
  restoreButton.onclick = () => switchMode({ restore: true });
  menu.onchange = () => {
    const [picked] = menu.selectedOptions;
    if (picked) switchMode({ width: Number(picked.dataset.width), height: Number(picked.dataset.height) });
  };

  fillMenu(resolutions());
  container.append(root);
  draw();
  loadResolutions();
  panel.followViewerScreen(draw);
  return panel.close;
}
