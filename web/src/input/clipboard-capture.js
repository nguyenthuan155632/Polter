// Reads the payload of a local paste event.
import { extensionForMime, htmlHasMedia } from '../core/mime.js';

/**
 * Classifies a DataTransfer as { kind: 'files', files }, { kind: 'html', html, text },
 * { kind: 'text', text } or { kind: 'empty' }. Unnamed files (pasted images) get a name of
 * the form clipboard-<ms>[-<n>].<ext>. HTML wins over text when it embeds media or when
 * there is no plain text.
 */
export function readPastePayload(transfer) {
  if (!transfer) return { kind: 'empty' };
  const rawFiles = Array.from(transfer.files || []);
  if (!rawFiles.length && transfer.items) {
    for (const item of transfer.items) {
      if (item.kind === 'file') {
        const file = item.getAsFile();
        if (file) rawFiles.push(file);
      }
    }
  }
  if (rawFiles.length) {
    const stamp = Date.now();
    const files = rawFiles.map((file, index) => {
      if (file.name && file.name.trim()) return file;
      const extension = extensionForMime(file.type);
      const suffix = rawFiles.length > 1 ? `-${index + 1}` : '';
      return new File([file], `clipboard-${stamp}${suffix}.${extension}`, {
        type: file.type,
        lastModified: file.lastModified,
      });
    });
    return { kind: 'files', files };
  }
  const html = transfer.getData('text/html');
  const text = transfer.getData('text/plain');
  if (html && (htmlHasMedia(html) || !text)) return { kind: 'html', html, text };
  if (text) return { kind: 'text', text };
  return { kind: 'empty' };
}
