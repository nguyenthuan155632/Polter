// File uploads to POST /api/files/upload.
import { hostRequest } from '../core/http.js';
import { describeHostError, t } from '../i18n/translate.js';

/** Groups the files of one drop or paste on the host: 'xfer-<base36 time>-<6 random chars>'. */
export function newTransferId() {
  return `xfer-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

/**
 * Uploads one file, or creates one empty directory (isDir). The body is the raw file.
 * Headers: X-Filename (URI-encoded leaf name), X-Entry-Type: directory for directories,
 * X-Relative-Path (URI-encoded), X-Transfer-Id, X-Destination (downloads | desktop |
 * clipboard | folder) and, for 'folder', X-Destination-Path (URI-encoded).
 * Resolves to the host's { name, path }; rejects with a localized Error (aborted ones carry
 * `aborted: true`).
 */
export function uploadEntry({ file, isDir = false, name = '', relPath, destination, destPath = '', transferId, onProgress, onRegister }) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    if (onRegister) onRegister(xhr);
    xhr.open('POST', '/api/files/upload');
    const leafName = isDir ? (name || 'folder') : (file?.name || name || 'file');
    xhr.setRequestHeader('X-Filename', encodeURIComponent(leafName));
    if (isDir) xhr.setRequestHeader('X-Entry-Type', 'directory');
    if (relPath) xhr.setRequestHeader('X-Relative-Path', encodeURIComponent(relPath));
    if (transferId) xhr.setRequestHeader('X-Transfer-Id', transferId);
    xhr.setRequestHeader('X-Destination', destination);
    if (destination === 'folder' && destPath) {
      xhr.setRequestHeader('X-Destination-Path', encodeURIComponent(destPath));
    }
    xhr.upload.onprogress = (event) => {
      if (onProgress && event.lengthComputable) onProgress(event.loaded, event.total);
    };
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        try {
          resolve(JSON.parse(xhr.responseText));
        } catch {
          resolve({ name: leafName, path: relPath || leafName });
        }
      } else {
        let message = t('transfer.uploadFailed');
        try {
          const parsed = JSON.parse(xhr.responseText);
          if (parsed?.error) message = describeHostError(parsed.error, parsed.code, xhr.status);
        } catch {}
        reject(new Error(message));
      }
    };
    xhr.onerror = () => reject(new Error(t('transfer.networkError')));
    xhr.onabort = () => reject(Object.assign(new Error(t('transfer.cancelled')), { aborted: true }));
    xhr.send(isDir ? null : file);
  });
}

/** Uploads pasted files to the clipboard staging area, then puts them on the host clipboard. */
export async function uploadClipboardFiles(files) {
  const transferId = newTransferId();
  const storedPaths = [];
  for (const file of files) {
    const stored = await uploadEntry({
      file,
      relPath: '',
      destination: 'clipboard',
      transferId,
    });
    storedPaths.push(stored?.path || `${transferId}/${stored?.name || file.name}`);
  }
  if (storedPaths.length > 0) {
    await hostRequest('/api/clipboard', 'POST', { files: storedPaths });
  }
}
