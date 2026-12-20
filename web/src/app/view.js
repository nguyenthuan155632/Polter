// What the viewer is looking at: the host's status, the chosen display (and the one window
// of it that is shared instead of the whole display, if any) and its preferences.
import { frameRateChoices, streamProfile, touchFrameRateLimit } from '../display/refresh-rate.js';
import { PIXEL_MODE_HOSTS, measureWindowFit } from '../display/resolution.js';
import { inNativeShell } from './native-shell.js';
import { readStoredPrefs, resolvePrefs, storePrefs } from './preferences.js';
import { readUsable, readWindowRoom, readWindowText, scaleFit, sharpFactor, storeUsable, windowFields } from './window-share.js';

/**
 * A display's current mode in the units of the host's mode API: physical pixels on
 * Windows and Linux, points plus a HiDPI flag on macOS.
 */
export function modeOf(display, platform) {
  const pixelWidth = display.pixelWidth || display.width;
  if (PIXEL_MODE_HOSTS.includes(platform)) {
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
    /** Whether extra room was asked with sentFit (see roomAsked), or null before any fit. */
    sentRoom: null,
    /**
     * The stage as it is with the on-screen keyboard closed ({ width, height }), or null for
     * the stage as it is now; the touch viewport supplies it.
     */
    closedStage: () => null,
    prefs: null,
    /** Refresh rate of this screen; 60 until it has been measured. */
    screenHz: 60,
    /** How a shared window is sized on a touch screen: 'sharp' or 'large' (see window-share.js). */
    windowText: readWindowText(),
    /** A window shared in Sharp may go to a virtual display on the host (see window-share.js). */
    windowRoom: readWindowRoom(),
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

    /**
     * True while the host's screen is locked or shows the screen saver: the host shows the
     * whole display of the shared window meanwhile and returns to the window after.
     */
    windowLocked: false,

    setWindow(next) {
      if (next?.id !== view.window?.id) {
        view.sentFit = null;
        view.sentRoom = null;
        view.windowLocked = false;
      }
      view.window = next || null;
    },

    /**
     * Whether the host is asked to give the shared window room on a virtual display. Never in
     * Data Saver, whose smaller picture and bitrate would only blur the larger window.
     */
    roomAsked() {
      if (view.prefs?.dataSaver) return false;
      return touchUi && view.windowText === 'sharp' && view.windowRoom && view.host?.windowRoom === true;
    },

    /**
     * The size a shared window should take on this touch screen (null on desktops and for a
     * window chosen at the computer): the stage with the keyboard closed, in points, made
     * larger by the Sharp factor when chosen. The keyboard never changes it: opening it only
     * slides the picture up.
     */
    windowFit() {
      if (!touchUi || view.window?.picked) return null;
      const fit = measureWindowFit(stage, view.closedStage(), { edgeToEdge: inNativeShell() });
      if (!fit || view.windowText !== 'sharp') return fit;
      const density = globalThis.window?.devicePixelRatio;
      const room = view.roomAsked();
      return scaleFit(fit, sharpFactor({ base: fit, density, display: view.display, usable: view.usable, room }));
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
     * Whether the extra room choice now differs from the one sent with the last fit: the
     * host moves the window on or off the virtual display only when told, even when the
     * size asked stays the same.
     */
    roomChanged() {
      return view.sentRoom !== null && view.sentRoom !== view.roomAsked();
    },

    /**
     * Fields that ask the host for the shared window: its id and, on touch screens, the size
     * it should take here (remembered as sentFit, the room choice as sentRoom). Empty while
     * a whole display is shown.
     */
    windowFields() {
      if (!view.window) return {};
      const fit = view.windowFit();
      const room = view.roomAsked();
      if (fit) {
        view.sentFit = fit;
        view.sentRoom = room;
      }
      return windowFields(view.window.id, fit, room);
    },

    clear() {
      view.setWindow(null);
      view.setDisplay(null);
      view.prefs = null;
    },

    /** Stream profile (frame rate and bitrate cap) of `prefs` for the current display and screen. */
    profile(prefs = view.prefs) {
      const choices = frameRateChoices(view.display?.refreshRate, view.screenHz);
      const touchLimit = touchFrameRateLimit(view.windowPixels(), view.displayPixels());
      return streamProfile(prefs, choices, { touchUi, ceiling: view.fpsCeiling, touchLimit });
    },

    /** Pixels of the whole display's picture, or 0 when unknown. */
    displayPixels() {
      const { pixelWidth, pixelHeight } = view.display || {};
      return pixelWidth > 0 && pixelHeight > 0 ? pixelWidth * pixelHeight : 0;
    },

    /**
     * Pixels of the shared window's picture on a touch screen, from the size asked for (or
     * the window's own) and the display's scale; 0 for a whole display, while the host shows
     * the lock screen instead, or when unknown.
     */
    windowPixels() {
      const { display, window: shared } = view;
      if (!touchUi || !shared || view.windowLocked) return 0;
      const size = view.windowFit() || shared;
      const scale = display?.width > 0 && display?.pixelWidth > 0 ? display.pixelWidth / display.width : 0;
      return size.width > 0 && size.height > 0 ? size.width * size.height * scale * scale : 0;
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
