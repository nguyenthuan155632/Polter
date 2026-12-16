// Turns the DataTransfer of a local paste into the payload offered to the host.
import { extensionForMime, htmlHasMedia } from '../core/mime.js';

// Files of the transfer; browsers that leave `files` empty list them as items instead.
function pastedFiles(transfer) {
  const listed = Array.from(transfer.files || []);
  if (listed.length || !transfer.items) return listed;
  const fromItems = [];
  for (const item of transfer.items) {
    const file = item.kind === 'file' ? item.getAsFile() : null;
    if (file) fromItems.push(file);
  }
  return fromItems;
}

// Pasted images arrive without a name; they are called clipboard-<ms>[-<n>].<ext>.
function withFallbackNames(files) {
  const stamp = Date.now();
  const numbered = files.length > 1;
  return files.map((file, position) => {
    if (file.name?.trim()) return file;
    const ordinal = numbered ? `-${position + 1}` : '';
    const name = `clipboard-${stamp}${ordinal}.${extensionForMime(file.type)}`;
    return new File([file], name, { type: file.type, lastModified: file.lastModified });
  });
}

/**
 * Describes a paste as { kind: 'files', files }, { kind: 'html', html, text },
 * { kind: 'text', text } or { kind: 'empty' }. Files win over markup; HTML wins over plain
 * text when it embeds media or is all there is.
 */
export function readPastePayload(transfer) {
  if (!transfer) return { kind: 'empty' };
  const files = pastedFiles(transfer);
  if (files.length) return { kind: 'files', files: withFallbackNames(files) };
  const html = transfer.getData('text/html');
  const text = transfer.getData('text/plain');
  if (html && (!text || htmlHasMedia(html))) return { kind: 'html', html, text };
  return text ? { kind: 'text', text } : { kind: 'empty' };
}
