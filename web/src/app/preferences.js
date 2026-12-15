// Per-display viewer preferences, stored in localStorage.
import { displayPrefsKey } from '../core/storage-keys.js';

export const PREF_DEFAULTS = {
  codec: 'auto',
  dataSaver: false,
  audio: true,
  touch: 'trackpad',
  view: 'fit',
  hud: false,
};

/** The stored preferences of a display (an empty object when missing or unreadable). */
export function readStoredPrefs(displayId) {
  let saved = {};
  try {
    const parsed = JSON.parse(localStorage.getItem(displayPrefsKey(displayId)) || '{}');
    if (parsed && typeof parsed === 'object') saved = parsed;
  } catch {}
  return saved;
}

/**
 * Preferences from stored values over the defaults. Records written before Data Saver
 * existed turn it on when they chose a 1 or 6 Mbit/s cap or at most 30 fps.
 * `fps` is not set here; the caller derives it from the stream profile.
 */
export function resolvePrefs(saved) {
  const prefs = Object.fromEntries(Object.entries(PREF_DEFAULTS).map(([key, value]) => [key, saved[key] ?? value]));
  if (saved.dataSaver === undefined) {
    const oldBitrate = String(saved.maxBitrate ?? '');
    prefs.dataSaver = oldBitrate === '1' || oldBitrate === '6' || (typeof saved.fps === 'number' && saved.fps <= 30);
  } else {
    prefs.dataSaver = Boolean(prefs.dataSaver);
  }
  return prefs;
}

/** Stores the preferences of a display; storage errors are ignored. */
export function storePrefs(displayId, prefs) {
  try {
    localStorage.setItem(displayPrefsKey(displayId), JSON.stringify(prefs));
  } catch {}
}
