// What is on the local clipboard, or in a paste event, in the form the host takes it.
//
// A snapshot is { kind, sig } with the content of its kind: 'text' has `text`, 'html' has
// `html` and `text`, 'files' has `files`, and 'empty' has nothing. Two snapshots with the
// same `sig` carry the same content.
import { readShellClipboard } from '../app/native-shell.js';
import { extensionForMime, htmlHasMedia } from '../core/mime.js';

const EMPTY = Object.freeze({ kind: 'empty', sig: '' });
/** Bytes taken from each end of an image for its signature. */
const IMAGE_SAMPLE_BYTES = 64;

/** Signature of a text; also identifies the text of a host 'clipboard-text' message. */
export const textSignature = (text) => `text:${text.length}:${text}`;

const textSnapshot = (text) => ({ kind: 'text', text, sig: textSignature(text) });

const htmlSnapshot = (html, text) => ({
  kind: 'html',
  html,
  text,
  sig: `html:${html.length}:${html}|${text.length}:${text}`,
});

const describeFile = ({ name, size, lastModified }) => [name, size, lastModified].join(':');
const hexOf = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
const bytesOf = async (blob) => new Uint8Array(await blob.arrayBuffer());

// An image is identified by its type, its size and the bytes at both of its ends.
async function imageSignature(blob, type) {
  const head = await bytesOf(blob.slice(0, IMAGE_SAMPLE_BYTES));
  const tail = await bytesOf(blob.slice(Math.max(0, blob.size - IMAGE_SAMPLE_BYTES)));
  return ['image', type, blob.size, hexOf(head), hexOf(tail)].join(':');
}

const isImage = (type) => type.startsWith('image/');
// PNG is preferred, then JPEG, then whatever image type the item offers.
const preferredImageType = (types) =>
  ['image/png', 'image/jpeg'].find((type) => types.includes(type)) ?? types.find(isImage);

async function imageAmong(items) {
  for (const item of items) {
    const type = preferredImageType(item.types);
    if (!type) continue;
    const blob = await item.getType(type);
    const file = new File([blob], `clipboard-${Date.now()}.${extensionForMime(type)}`, { type });
    return { kind: 'files', files: [file], sig: await imageSignature(blob, type) };
  }
  return null;
}

const readPart = async (item, type) => (await item.getType(type)).text();

// The plain text that accompanies an item's HTML; '' when it cannot be had.
async function plainTextOf(item) {
  if (item.types.includes('text/plain')) return readPart(item, 'text/plain');
  if (!navigator.clipboard.readText) return '';
  try {
    return await navigator.clipboard.readText();
  } catch {
    return '';
  }
}

// HTML is only worth sending when it carries media or has no plain text beside it.
async function richTextAmong(items) {
  for (const item of items) {
    if (!item.types.includes('text/html')) continue;
    const html = await readPart(item, 'text/html');
    const text = await plainTextOf(item);
    if (html && (htmlHasMedia(html) || !text)) return htmlSnapshot(html, text);
  }
  return null;
}

/**
 * Reads the local clipboard: an image first, then HTML with media (or without text), then
 * text. Resolves to a snapshot, or to null when the clipboard cannot be read.
 */
export async function readLocalClipboard() {
  const { clipboard } = navigator;
  if (!clipboard) return readShellText();
  try {
    if (clipboard.read) {
      const items = await clipboard.read();
      const rich = (await imageAmong(items)) ?? (await richTextAmong(items));
      if (rich) return rich;
    }
    const text = await clipboard.readText();
    return text ? textSnapshot(text) : EMPTY;
  } catch {
    return readShellText();
  }
}

// A WebView may refuse clipboard reads; inside the Android app its native side reads the text.
async function readShellText() {
  const text = await readShellClipboard();
  if (text === null) return null;
  return text ? textSnapshot(text) : EMPTY;
}

/**
 * Snapshot of a paste event's payload (from readPastePayload). Only a single pasted image
 * needs its bytes read; that case answers with a promise.
 */
export function snapshotOfPaste(payload) {
  const { kind } = payload ?? {};
  if (kind === 'files' && payload.files?.length > 0) {
    const { files } = payload;
    const [first] = files;
    if (files.length === 1 && first.type?.startsWith('image/')) {
      return imageSignature(first, first.type).then((sig) => ({ kind, files, sig }));
    }
    return { kind, files, sig: `files:${files.map(describeFile).join('|')}` };
  }
  if (kind === 'html' && payload.html) return htmlSnapshot(payload.html, payload.text || '');
  if (kind === 'text' && payload.text) return textSnapshot(payload.text);
  return EMPTY;
}
