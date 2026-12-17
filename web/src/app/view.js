// What the viewer is looking at: the host's status, the chosen display (and the one window
// of it that is shared instead of the whole display, if any) and its preferences.
import { frameRateChoices, streamProfile } from '../display/refresh-rate.js';
import { measureWindowFit } from '../display/resolution.js';
import { readStoredPrefs, resolvePrefs, storePrefs } from './preferences.js';
import { windowFields } from './window-share.js';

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
    /** Highest frame rate after the decoder fell behind, for the rest of the page's life. */
    fpsCeiling: Infinity,

    newTicket: () => ++ticket,
    latestTicket: () => ticket,
    ticketHolds: (candidate) => candidate === ticket,

    /** Sets the display; the stage hides the local cursor when the host draws its own into the picture. */
    setDisplay(next) {
      view.display = next;
      stage.classList.toggle('cursor-baked', !touchUi && Boolean(next?.cursorBaked));
    },

    setWindow(next) {
      if (next?.id !== view.window?.id) view.sentFit = null;
      view.window = next || null;
    },

    /** The size a shared window should take on this touch screen now (null on desktops). */
    windowFit: () => (touchUi ? measureWindowFit(stage, view.keyboardInset()) : null),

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
