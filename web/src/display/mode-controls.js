// Resolution controls shown in the display popover: Retina scale, "match my screen",
// restore and the virtual display fallback for macOS hosts, a resolution list for Windows hosts.
import { hostRequest } from '../core/http.js';
import { t, translateTree } from '../i18n/translate.js';
import { matchTargetFor } from './resolution.js';

const sizeText = (width, height) => width + ' × ' + height;
const modePath = (displayId) => '/api/displays/' + encodeURIComponent(displayId) + '/mode';

let modeChanges = 0;

/** Increases on every mode change this viewer starts; lets status reads detect they are stale. */
export function modeChangeCounter() {
  return modeChanges;
}

function noteModeChange() {
  modeChanges++;
}

function cloneTemplate() {
  return document.getElementById('mode-controls-template').content.firstElementChild.cloneNode(true);
}

/**
 * Mounts the macOS controls for display `id` into `container`. onChange(display, applied) runs
 * with the updated display after each status refresh (applied false) or mode change (applied
 * true). Returns a function that detaches the window listeners.
 */
export function mountMacModeControls(container, id, onChange, initialHost) {
  const box = cloneTemplate();
  translateTree(box);
  container.append(box);
  const scaleButtons = Array.from(box.querySelectorAll('[data-scale]'));
  const scaleNote = box.querySelector('[data-scale-note]');
  const matchButton = box.querySelector('[data-match]');
  const restoreButton = box.querySelector('[data-restore]');
  const virtualButton = box.querySelector('[data-virtual]');
  const message = box.querySelector('[data-message]');
  const path = modePath(id);
  const lifetime = new AbortController();
  const mounted = () => !lifetime.signal.aborted && box.isConnected;
  let busy = false;
  let display = initialHost?.displays?.find((item) => item.id === id);
  let hasVirtual = Boolean(initialHost?.displays?.some((item) => item.isVirtual));
  let chosenScale;
  let offerVirtual = false;
  const hostScale = () => (display && display.pixelWidth / display.width >= 1.5 ? '2' : '1');
  const wantedScale = () => chosenScale ?? (window.devicePixelRatio >= 1.5 ? '2' : '1');
  const target = (hiDPI = wantedScale() === '2') => matchTargetFor('macos', { hiDPI });
  const modeAvailable = (w, h, hiDPI) =>
    display.isVirtual ||
    !Array.isArray(display.modes) ||
    display.modes.some(([modeWidth, modeHeight, modeScale]) => modeWidth === w && modeHeight === h && modeScale === (hiDPI ? 2 : 1));

  function renderScaleButtons() {
    const activeScale = display ? hostScale() : wantedScale();
    const checkModes = Boolean(display && !display.isVirtual && Array.isArray(display.modes));
    for (const button of scaleButtons) {
      const isActive = button.dataset.scale === activeScale;
      button.setAttribute('aria-pressed', String(isActive));
      button.disabled =
        !display ||
        (checkModes && !isActive && !modeAvailable(display.width, display.height, button.dataset.scale === '2'));
    }
  }

  function render() {
    const dpr = window.devicePixelRatio;
    const { width, height, hiDPI } = target();
    scaleNote.hidden = dpr === 1 || dpr === 2;
    renderScaleButtons();
    if (!display) return;
    const noPhysicalModes = !display.isVirtual && Array.isArray(display.modes) && display.modes.length === 0;
    box.hidden = noPhysicalModes;
    if (noPhysicalModes) return;
    const matched =
      display.width === width &&
      display.height === height &&
      display.pixelWidth === width * (hiDPI ? 2 : 1) &&
      display.pixelHeight === height * (hiDPI ? 2 : 1);
    const canMatch = modeAvailable(width, height, hiDPI);
    if (!display.isVirtual && !canMatch) {
      matchButton.hidden = true;
      virtualButton.hidden = true;
    } else {
      matchButton.hidden = false;
      matchButton.disabled = matched;
      matchButton.textContent = matched
        ? t('mode.matchedSize', { size: sizeText(width, height) })
        : t('mode.matchSize', { size: sizeText(width, height) });
      matchButton.title = display.isVirtual
        ? t('mode.matchVirtualTitle')
        : t('mode.matchPhysicalTitle');
      virtualButton.hidden = display.isVirtual || !offerVirtual;
    }
    restoreButton.hidden = !display.canRestore;
  }

  function report(text) {
    message.textContent = text;
    message.hidden = !text;
  }

  async function refresh() {
    if (!mounted() || busy) return;
    const startedAt = modeChangeCounter();
    try {
      const host = await hostRequest('/api/status');
      if (!mounted() || busy || startedAt !== modeChangeCounter()) return;
      display = host.displays.find((item) => item.id === id);
      hasVirtual = host.displays.some((item) => item.isVirtual);
      if (!display) throw new Error(t('conn.displayGone'));
      onChange(display, false);
      render();
    } catch (error) {
      if (!mounted()) return;
      matchButton.disabled = true;
      report(error.message);
    }
  }

  // action: 'match' | 'scale' | 'restore' | 'virtual'
  async function apply(action, nextScale) {
    if (!mounted() || busy) return;
    noteModeChange();
    busy = box.disabled = true;
    offerVirtual = false;
    virtualButton.hidden = true;
    report('');
    try {
      if (action === 'virtual') {
        const route = hasVirtual ? '/api/displays/virtual/mode' : '/api/displays';
        const created = await hostRequest(route, 'POST', target());
        if (!mounted()) return;
        location.assign('/display/' + encodeURIComponent(created.id));
        return;
      }
      const body =
        action === 'restore'
          ? { restore: true }
          : action === 'scale'
            ? { width: display.width, height: display.height, hiDPI: nextScale === '2' }
            : target();
      display = await hostRequest(path, 'POST', body);
      noteModeChange();
      if (mounted()) {
        if (action === 'scale') chosenScale = nextScale;
        if (action === 'restore') chosenScale = undefined;
        render();
      }
      await onChange(display, true);
    } catch (error) {
      if (!mounted()) return;
      // 422: the physical display has no such mode; offer a virtual display instead.
      if (error.status === 422 && !display?.isVirtual && (action === 'match' || action === 'scale')) {
        offerVirtual = true;
        virtualButton.hidden = false;
        report('');
      } else {
        report(error.message);
        render();
      }
    } finally {
      busy = box.disabled = false;
    }
  }

  matchButton.onclick = () => apply('match');
  restoreButton.onclick = () => apply('restore');
  virtualButton.onclick = () => apply('virtual');
  for (const button of scaleButtons) {
    button.onclick = () => {
      const next = button.dataset.scale;
      if (!display || hostScale() === next) return;
      apply('scale', next);
    };
  }
  render();
  refresh();
  const { signal } = lifetime;
  window.addEventListener('focus', refresh, { signal });
  window.addEventListener('resize', render, { signal });
  document.addEventListener('fullscreenchange', render, { signal });
  return () => lifetime.abort();
}

// Resolution lists of Windows displays, kept for the life of the page.
const windowsModeCache = new Map();

/**
 * Mounts the Windows controls: a resolution menu, "match my screen" and restore. Mode
 * requests carry the session id from sessionId(). Returns a function that detaches the
 * window listeners.
 */
export function mountWindowsModeControls(container, display, onChange, sessionId) {
  const box = cloneTemplate();
  translateTree(box);
  const field = box.querySelector('.field');
  const select = document.createElement('select');
  select.setAttribute('aria-label', t('mode.hostResolution'));
  const label = document.createElement('span');
  label.textContent = t('mode.hostResolution');
  field.replaceChildren(label, select);
  const matchButton = box.querySelector('[data-match]');
  const restoreButton = box.querySelector('[data-restore]');
  const message = box.querySelector('[data-message]');
  const base = '/api/displays/' + encodeURIComponent(display.id);
  const target = () => {
    const { width, height } = matchTargetFor('windows');
    return [width, height];
  };
  const lifetime = new AbortController();
  const mounted = () => !lifetime.signal.aborted && box.isConnected;
  let busy = false;
  let knownModes = Array.isArray(display.modes)
    ? display.modes
    : (windowsModeCache.get(display.id) ?? null);

  function render() {
    const [w, h] = target();
    const matched = w === display.pixelWidth && h === display.pixelHeight;
    const modes = Array.isArray(display.modes) ? display.modes : knownModes;
    matchButton.hidden = !matched && (!Array.isArray(modes) || !modes.some((mode) => mode.width === w && mode.height === h));
    matchButton.textContent = matched
      ? t('mode.matchedSize', { size: sizeText(w, h) })
      : t('mode.matchSize', { size: sizeText(w, h) });
    matchButton.disabled = matched;
    restoreButton.hidden = !display.canRestore;
    select.value = sizeText(display.pixelWidth, display.pixelHeight);
  }

  async function apply(body) {
    if (!mounted() || busy) return;
    noteModeChange();
    busy = box.disabled = true;
    message.hidden = true;
    try {
      display = await hostRequest(base + '/mode', 'POST', { ...body, sessionID: sessionId() });
      noteModeChange();
      if (mounted()) render();
      await onChange(display, true);
    } catch (error) {
      if (!mounted()) return;
      render();
      message.textContent = error.message;
      message.hidden = false;
    } finally {
      busy = box.disabled = false;
    }
  }

  matchButton.onclick = () => {
    const [width, height] = target();
    apply({ width, height });
  };
  restoreButton.onclick = () => apply({ restore: true });
  select.onchange = () => {
    const option = select.selectedOptions[0];
    if (!option) return;
    apply({ width: Number(option.dataset.width), height: Number(option.dataset.height) });
  };

  const optionFor = (width, height) => {
    const option = new Option(sizeText(width, height));
    Object.assign(option.dataset, { width, height });
    return option;
  };
  const fillOptions = (modes) => {
    const list = Array.isArray(modes) ? modes.slice() : [];
    if (!list.some((mode) => mode.width === display.pixelWidth && mode.height === display.pixelHeight)) {
      list.unshift({ width: display.pixelWidth, height: display.pixelHeight });
    }
    const options = list.map(({ width, height }) => optionFor(width, height));
    if (options.length) select.replaceChildren(...options);
  };
  if (Array.isArray(knownModes) && knownModes.length) {
    fillOptions(knownModes);
  } else {
    select.append(optionFor(display.pixelWidth, display.pixelHeight));
  }
  container.append(box);
  render();
  hostRequest(base + '/modes').then((modes) => {
    if (!mounted()) return;
    if (Array.isArray(modes)) {
      knownModes = modes;
      windowsModeCache.set(display.id, modes);
      fillOptions(modes);
    }
    render();
  }).catch((error) => {
    if (!mounted()) return;
    message.textContent = error.message;
    message.hidden = false;
  });
  window.addEventListener('resize', render, { signal: lifetime.signal });
  document.addEventListener('fullscreenchange', render, { signal: lifetime.signal });
  return () => lifetime.abort();
}
