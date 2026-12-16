// The viewer's language: picked from the browser's preferences, applied to the page, and
// used by t() to look up phrases.
import de from './lang/de.js';
import en from './lang/en.js';
import es from './lang/es.js';
import fr from './lang/fr.js';
import ja from './lang/ja.js';
import ko from './lang/ko.js';
import pt from './lang/pt.js';
import zhHans from './lang/zh-hans.js';
import zhHant from './lang/zh-hant.js';

const FALLBACK = 'en';

/** Grouped phrases as one flat table keyed 'group.name'. */
export function flattenPhrases(groups) {
  const flat = new Map();
  for (const [group, phrases] of Object.entries(groups)) {
    for (const [name, text] of Object.entries(phrases)) flat.set(`${group}.${name}`, text);
  }
  return flat;
}

/** Flat phrase tables by language tag, as used for the page's lang attribute. */
export const PHRASEBOOK = new Map(
  Object.entries({ en, 'zh-Hans': zhHans, 'zh-Hant': zhHant, ja, ko, de, fr, es, pt }).map(([tag, groups]) => [
    tag,
    flattenPhrases(groups),
  ]),
);

/** Script and region subtags that mean traditional Chinese. */
const TRADITIONAL_MARKS = ['hant', 'tw', 'hk', 'mo'];

/**
 * The supported language for a BCP 47 tag, or null: an exact match first, then Chinese by
 * script or region, then any other language by its primary subtag.
 */
export function matchLanguage(raw) {
  const tag = typeof raw === 'string' ? raw.trim() : '';
  if (!tag) return null;
  if (PHRASEBOOK.has(tag)) return tag;
  const lower = tag.toLowerCase();
  if (lower.startsWith('zh')) return TRADITIONAL_MARKS.some((mark) => lower.includes(mark)) ? 'zh-Hant' : 'zh-Hans';
  const primary = lower.split(/[-_]/)[0];
  return PHRASEBOOK.has(primary) ? primary : null;
}

/** The first supported language among the browser's preferences, or English. */
function browserLanguage() {
  if (typeof navigator === 'undefined') return FALLBACK;
  const wanted = navigator.languages?.length ? navigator.languages : [navigator.language];
  for (const tag of wanted) {
    const match = matchLanguage(tag);
    if (match) return match;
  }
  return FALLBACK;
}

let language = browserLanguage();
const listeners = new Set();
let watching = false;

/**
 * The phrase for `key` in the current language (else English, else the key itself) with its
 * {placeholders} filled from `values`.
 */
export function t(key, values) {
  const text = PHRASEBOOK.get(language).get(key) ?? PHRASEBOOK.get(FALLBACK).get(key) ?? key;
  if (!values) return text;
  return text.replace(/\{(\w+)\}/g, (slot, name) => (name in values ? String(values[name]) : slot));
}

/** Where a data attribute's phrase goes: dataset name to a writer. */
const TEXT_TARGETS = [
  ['text', (node, phrase) => (node.textContent = phrase)],
  ['textTitle', (node, phrase) => (node.title = phrase)],
  ['textPlaceholder', (node, phrase) => (node.placeholder = phrase)],
  ['textLabel', (node, phrase) => node.setAttribute('aria-label', phrase)],
];
const attributeOf = (field) => `data-${field.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`)}`;

/** Fills every element under `root` that names a phrase in a data-text* attribute. */
export function translateTree(root = document) {
  for (const [field, write] of TEXT_TARGETS) {
    for (const node of root.querySelectorAll(`[${attributeOf(field)}]`)) write(node, t(node.dataset[field]));
  }
}

/** The language t() answers in. */
export function currentLanguage() {
  return language;
}

/** Calls `listener(language)` after each language change; answers a function that stops it. */
export function onLanguageChange(listener) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function followBrowser() {
  const next = browserLanguage();
  const changed = next !== language;
  language = next;
  if (typeof document !== 'undefined') {
    document.documentElement.lang = next;
    translateTree(document);
  }
  if (!changed) return;
  for (const listener of listeners) {
    try {
      listener(next);
    } catch {}
  }
}

/** Applies the browser's language now and again whenever the browser reports a new one. */
export function startLanguageTracking() {
  followBrowser();
  if (watching || typeof window === 'undefined') return;
  watching = true;
  window.addEventListener('languagechange', followBrowser);
}
