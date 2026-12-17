// What the viewer is looking at: the host's status, the chosen display (and the one window
// of it that is shared instead of the whole display, if any) and its preferences.
import { frameRateChoices, streamProfile } from '../display/refresh-rate.js';
import { measureWindowFit } from '../display/resolution.js';
import { readStoredPrefs, resolvePrefs, storePrefs } from './preferences.js';
import { readUsable, readWindowText, scaleFit, sharpFactor, storeUsable, windowFields } from './window-share.js';

/**
 * A display's current mode in the units of the host's mode API: physical pixels on
 * Windows, points plus a HiDPI flag elsewhere.
 */
export function modeOf(display, platform) {
  const pixelWidth = display.pixelWidth || display.width;
  if (platform === 'windows') {
    return { width: pixelWidth, height: display.pixelHeight || display.height, hiDPI: false };
  }
  return { width: display.width, height: display.height, hiDPI: pixelWidth > display.width };
}

export const sameSize = (mode, other) => mode.width === other.width && mode.height === other.height;

/**
 * Creates the shared view state. Choosing a display takes a ticket; a ticket stops holding
 * as soon as a newer choice starts, which lets asynchronous steps of the older one stop.
 */
export function createView(stage, { touchUi }) {
  let ticket = 0;
  // The tallest room seen at the current width with the keyboard closed: a keyboard that
  // shrinks the page (rather than covering it) must not change the Sharp factor.
  let base = null;
  const steadyBase = (closed) => {
    if (!closed) return base;
    if (!base || Math.abs(base.width - closed.width) > 1 || closed.height > base.height) base = closed;
    return base;
  };
  const view = {
    host: undefined,
    display: null,
    /** The shared window ({ id, app, title, width, height, ... }) or null for the whole display. */
    window: null,
    /** The window size last asked for on this touch screen, or null. */
    sentFit: null,
    /** Height covered by the on-screen keyboard and key strip; the touch viewport supplies it. */
    keyboardInset: () => 0,
    prefs: null,
    /** Refresh rate of this screen; 60 until it has been measured. */
    screenHz: 60,
    /** How a shared window is sized on a touch screen: 'sharp' or 'large' (see window-share.js). */
    windowText: readWindowText(),
    /** Points a window can take on the current display, as the host last reported, or null. */
    usable: null,
    /** Highest frame rate after the decoder fell behind, for the rest of the page's life. */
    fpsCeiling: Infinity,

    newTicket: () => ++ticket,
    latestTicket: () => ticket,
    ticketHolds: (candidate) => candidate === ticket,

    /** Sets the display; the stage hides the local cursor when the host draws its own into the picture. */
    setDisplay(next) {
      if (next?.id !== view.display?.id) view.usable = next ? readUsable(next.id) : null;
      view.display = next;
      stage.classList.toggle('cursor-baked', !touchUi && Boolean(next?.cursorBaked));
    },

    setWindow(next) {
      if (next?.id !== view.window?.id) view.sentFit = null;
      view.window = next || null;
    },

    /**
     * The size a shared window should take on this touch screen now (null on desktops): the
     * room above the keyboard in points, made larger by the Sharp factor when chosen.
     */
    windowFit() {
      if (!touchUi) return null;
      const fit = measureWindowFit(stage, view.keyboardInset());
      if (!fit || view.windowText !== 'sharp') return fit;
      const closed = steadyBase(measureWindowFit(stage, 0));
      const density = globalThis.window?.devicePixelRatio;
      return scaleFit(fit, sharpFactor({ base: closed, density, display: view.display, usable: view.usable }));
    },

    /**
     * Keeps the usable size the host reported for the current display; true when it changed.
     * The fit last sent is then counted as the host applied it (shrunk into that size, its
     * shape kept), so only a fit that really differs from the window's size is sent again.
     */
    rememberUsable(usable) {
      if (!usable || !view.display) return false;
      const same = view.usable?.width === usable.width && view.usable?.height === usable.height;
      if (same) return false;
      view.usable = { width: usable.width, height: usable.height };
      storeUsable(view.display.id, view.usable);
      const sent = view.sentFit;
      if (sent) view.sentFit = scaleFit(sent, Math.min(1, usable.width / sent.width, usable.height / sent.height));
      return true;
    },

    /**
     * Fields that ask the host for the shared window: its id and, on touch screens, the size
     * it should take here (remembered as sentFit). Empty while a whole display is shown.
     */
    windowFields() {
      if (!view.window) return {};
      const fit = view.windowFit();
      if (fit) view.sentFit = fit;
      return windowFields(view.window.id, fit);
    },

    clear() {
      view.setWindow(null);
      view.setDisplay(null);
      view.prefs = null;
    },

    /** Stream profile (frame rate and bitrate cap) of `prefs` for the current display and screen. */
    profile(prefs = view.prefs) {
      const choices = frameRateChoices(view.display?.refreshRate, view.screenHz);
      return streamProfile(prefs, choices, { touchUi, ceiling: view.fpsCeiling });
    },

    /** Loads the current display's preferences; a stored codec the host no longer offers becomes 'auto'. */
    loadPrefs() {
      const prefs = resolvePrefs(readStoredPrefs(view.display.id));
      prefs.fps = view.profile(prefs).fps;
      const offered = Array.isArray(view.host.codecs) ? view.host.codecs : [];
      if (prefs.codec !== 'auto' && !offered.includes(prefs.codec)) prefs.codec = 'auto';
      view.prefs = prefs;
    },

    save() {
      if (view.display && view.prefs) storePrefs(view.display.id, view.prefs);
    },
  };
  return view;
}
