// Language selection and string lookup for the viewer.
import { HOST_UPDATE_STRINGS, STRINGS } from './catalog.js';

for (const [language, entries] of Object.entries(HOST_UPDATE_STRINGS)) {
  if (STRINGS[language]) Object.assign(STRINGS[language], entries);
}

const changeListeners = new Set();
let activeLanguage = 'en';

// Chinese variants are chosen by script or region; anything else by its base subtag.
function chineseVariant(lower) {
  if (lower.includes('hant') || lower.includes('tw') || lower.includes('hk') || lower.includes('mo')) {
    return 'zh-Hant';
  }
  return 'zh-Hans';
}

/** Maps any language tag to a supported language, defaulting to English. */
export function normalizeLanguage(raw) {
  if (!raw || typeof raw !== 'string') return 'en';
  const tag = raw.trim();
  if (STRINGS[tag]) return tag;
  const lower = tag.toLowerCase();
  if (lower.startsWith('zh')) return chineseVariant(lower);
  const base = lower.split(/[-_]/)[0];
  if (STRINGS[base]) return base;
  return 'en';
}

// Like normalizeLanguage, but answers null for tags no table covers.
function supportedLanguage(raw) {
  if (!raw || typeof raw !== 'string') return null;
  const tag = raw.trim();
  if (!tag) return null;
  if (STRINGS[tag]) return tag;
  const lower = tag.toLowerCase();
  if (lower.startsWith('zh')) return chineseVariant(lower);
  const base = lower.split(/[-_]/)[0];
  return STRINGS[base] ? base : null;
}

/** First supported language in the browser preference list, or English. */
export function pickBrowserLanguage() {
  if (typeof navigator === 'undefined') return 'en';
  const preferred = Array.isArray(navigator.languages) && navigator.languages.length
    ? navigator.languages
    : (navigator.language ? [navigator.language] : []);
  for (const raw of preferred) {
    const match = supportedLanguage(raw);
    if (match) return match;
  }
  return 'en';
}

activeLanguage = pickBrowserLanguage();

/** Looks up a string in the active language (falling back to English, then to the key) and fills placeholders. */
export function t(key, vars) {
  const table = STRINGS[activeLanguage] || STRINGS.en;
  let text = table[key] ?? STRINGS.en[key] ?? key;
  if (vars) {
    for (const [name, value] of Object.entries(vars)) {
      text = text.replaceAll('{' + name + '}', String(value));
    }
  }
  return text;
}

/** Translates every data-i18n, data-i18n-title, data-i18n-placeholder and data-i18n-aria attribute under root. */
export function translateTree(root = document) {
  for (const node of root.querySelectorAll('[data-i18n]')) {
    node.textContent = t(node.dataset.i18n);
  }
  for (const node of root.querySelectorAll('[data-i18n-title]')) {
    node.title = t(node.dataset.i18nTitle);
  }
  for (const node of root.querySelectorAll('[data-i18n-placeholder]')) {
    node.placeholder = t(node.dataset.i18nPlaceholder);
  }
  for (const node of root.querySelectorAll('[data-i18n-aria]')) {
    node.setAttribute('aria-label', t(node.dataset.i18nAria));
  }
}

/** The language currently used by t(). */
export function currentLanguage() {
  return activeLanguage;
}

/** Registers a callback for language changes; returns a function that removes it. */
export function onLanguageChange(listener) {
  changeListeners.add(listener);
  return () => changeListeners.delete(listener);
}

let followingBrowser = false;

/** Applies the browser language to the document now and again whenever the browser reports a change. */
export function startLanguageTracking() {
  const apply = () => {
    const next = pickBrowserLanguage();
    const changed = next !== activeLanguage;
    activeLanguage = next;
    if (typeof document !== 'undefined') {
      document.documentElement.lang = next;
      translateTree(document);
    }
    if (changed) {
      for (const listener of changeListeners) {
        try {
          listener(next);
        } catch {}
      }
    }
  };
  apply();
  if (!followingBrowser && typeof window !== 'undefined') {
    followingBrowser = true;
    window.addEventListener('languagechange', apply);
  }
}

/** Message for a failed host request, from its error text, error code and HTTP status. */
export function describeHostError(raw, code, status) {
  if (code === 'vdd-not-installed') {
    return 'Virtual Display Driver is not installed. Click Add Virtual Display in the Polter panel on Windows to install it in one click.';
  }
  if (code === 'reverse-control') {
    return 'Another device is already controlling this host.';
  }
  const message = typeof raw === 'string' ? raw.trim() : '';
  if (!message) return status ? `Request failed (${status}).` : 'File upload failed.';
  return message;
}

/** Message for a host response whose body is not JSON. */
export function describeUnexpectedResponse(status) {
  return `Host returned an unexpected response (${status}).`;
}
