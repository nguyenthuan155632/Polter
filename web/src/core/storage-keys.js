// Names of everything the viewer keeps in browser storage or shares between tabs.

/** localStorage: JSON preferences of one display, keyed by display id. */
export const displayPrefsKey = (displayId) => 'polter.display.' + displayId;

/** localStorage: 'sharp' or 'large', how a shared window is sized on this touch screen. */
export const WINDOW_TEXT_KEY = 'polter.windowText';

/** localStorage: '1' when a shared window may go to a virtual display on the host for room (Sharp only). */
export const WINDOW_ROOM_KEY = 'polter.windowRoom';

/** localStorage: JSON { width, height }, the points a window can take on a display, by display id. */
export const usableSizeKey = (displayId) => 'polter.usable.' + displayId;

/** localStorage: id of the display that was viewed last. */
export const LAST_DISPLAY_KEY = 'polter.lastDisplay';

/**
 * localStorage: JSON { id, app, displayId }, the window shared last on this host (never its
 * title); removed when a whole display is chosen.
 */
export const LAST_WINDOW_KEY = 'polter.lastWindow';

/** localStorage: cached MediaCapabilities decode answers, invalidated by user agent. */
export const DECODE_CACHE_KEY = 'polter.mc.v1';

/** sessionStorage: host version being installed, kept across the reload that follows. */
export const UPDATED_VERSION_KEY = 'polter-updated-version';

/** BroadcastChannel used by tabs to hand a display over to the newest viewer. */
export const SESSION_CHANNEL_NAME = 'polter.sessions';
