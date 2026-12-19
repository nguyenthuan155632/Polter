// Per-display viewer preferences, stored in localStorage.
import { displayPrefsKey } from '../core/storage-keys.js';

export const PREF_DEFAULTS = { codec: 'auto', dataSaver: false, audio: true, touch: 'trackpad', pad: true, corner: true, doneAlert: true, privacy: false, frost: true, view: 'fit', hud: false, priority: 'text', colour: 'standard' };

/** What the host encoder is asked to favour: 'motion' when chosen, 'text' otherwise. */
export function contentPriority(prefs) {
  return prefs?.priority === 'motion' ? 'motion' : 'text';
}

const COLOUR_CHOICES = ['standard', 'full', '10bit', '444'];

/** The stored colour format choice: one of standard, full, 10bit or 444; 'standard' otherwise. */
export function colourChoice(prefs) {
  return COLOUR_CHOICES.includes(prefs?.colour) ? prefs.colour : 'standard';
}

/**
 * Stores a picture priority choice; answers the stream settings that tell the running session,
 * or null when the choice is unknown or already in force.
 */
export function choosePriority(prefs, choice) {
  if (!prefs || !['text', 'motion'].includes(choice) || contentPriority(prefs) === choice) return null;
  prefs.priority = choice;
  return { priority: choice };
}

/** Shows the controls over the picture with or without their blur, as the preferences ask. */
export function applyFrost(prefs, body = globalThis.document?.body) {
  body?.classList.toggle('plain-glass', prefs?.frost === false);
}

/** The stored preferences of a display (an empty object when missing or unreadable). */
export function readStoredPrefs(displayId) {
  try {
    const stored = JSON.parse(localStorage.getItem(displayPrefsKey(displayId)) || '{}');
    return stored && typeof stored === 'object' ? stored : {};
  } catch {
    return {};
  }
}

// Records written before Data Saver existed imply it through a 1 or 6 Mbit/s cap or at most 30 fps.
function impliesDataSaver({ maxBitrate, fps }) {
  return ['1', '6'].includes(String(maxBitrate ?? '')) || (typeof fps === 'number' && fps <= 30);
}

/**
 * Preferences from stored values over the defaults; a record without a Data Saver choice
 * gets the one its older fields imply. `fps` is not set here; the caller derives it from
 * the stream profile.
 */
export function resolvePrefs(saved) {
  const prefs = { ...PREF_DEFAULTS };
  for (const name of Object.keys(PREF_DEFAULTS)) {
    if (saved[name] != null) prefs[name] = saved[name];
  }
  // Before the on-screen mouse had a switch of its own, hiding it meant direct touch.
  if (saved.pad === undefined && saved.touch === 'direct') {
    prefs.touch = 'trackpad';
    prefs.pad = false;
  }
  prefs.dataSaver = saved.dataSaver === undefined ? impliesDataSaver(saved) : Boolean(prefs.dataSaver);
  prefs.priority = contentPriority(prefs);
  prefs.colour = colourChoice(prefs);
  return prefs;
}

/** Stores the preferences of a display; storage errors are ignored. */
export function storePrefs(displayId, prefs) {
  try {
    localStorage.setItem(displayPrefsKey(displayId), JSON.stringify(prefs));
  } catch {}
}
