// Names of everything the viewer keeps in browser storage or shares between tabs.

/** localStorage: JSON preferences of one display, keyed by display id. */
export const displayPrefsKey = (displayId) => 'polter.display.' + displayId;

/** localStorage: '1' when the control bar is pinned open, '0' otherwise. */
export const PINNED_BAR_KEY = 'polter.pinBar';

/** localStorage: id of the display that was viewed last. */
export const LAST_DISPLAY_KEY = 'polter.lastDisplay';

/** localStorage: cached MediaCapabilities decode answers, invalidated by user agent. */
export const DECODE_CACHE_KEY = 'polter.mc.v1';

/** sessionStorage: host version being installed, kept across the reload that follows. */
export const UPDATED_VERSION_KEY = 'polter-updated-version';

/** BroadcastChannel used by tabs to hand a display over to the newest viewer. */
export const SESSION_CHANNEL_NAME = 'polter.sessions';
