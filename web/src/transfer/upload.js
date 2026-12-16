// File uploads to POST /api/files/upload.
import { describeHostError } from '../core/host-errors.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';

/** Groups the files of one drop or paste on the host: 'xfer-<base36 time>-<6 random chars>'. */
export function newTransferId() {
  const stamp = Date.now().toString(36);
  const salt = Math.random().toString(36).slice(2, 8);
  return ['xfer', stamp, salt].join('-');
}

// Request headers of one entry, in the order they are set. Names and paths are URI-encoded.
function entryHeaders(leaf, { isDir, relPath, transferId, destination, destPath }) {
  return [
    ['X-Filename', encodeURIComponent(leaf)],
    isDir && ['X-Entry-Type', 'directory'],
    relPath && ['X-Relative-Path', encodeURIComponent(relPath)],
    transferId && ['X-Transfer-Id', transferId],
    ['X-Destination', destination],
    destination === 'folder' && destPath && ['X-Destination-Path', encodeURIComponent(destPath)],
  ].filter(Boolean);
}

function parseJson(text) {
  try {
    return { parsed: true, value: JSON.parse(text) };
  } catch {
    return { parsed: false, value: null };
  }
}

// The Error for a non-2xx answer: the host's own description when it sent one.
function rejection(xhr) {
  const { value } = parseJson(xhr.responseText);
  return new Error(value?.error ? describeHostError(value.error, value.code, xhr.status) : t('files.uploadFailed'));
}

/**
 * Uploads one file, or creates one empty directory (isDir); the body is the raw file.
 * `destination` is downloads | desktop | clipboard | folder, and 'folder' also takes destPath.
 * onRegister(xhr) receives the request before it is opened, onProgress(loaded, total) its
 * upload progress. Resolves to the host's { name, path }; rejects with a localized Error
 * (an aborted upload carries `aborted: true`).
 */
export function sendEntry({ file, isDir = false, name = '', relPath, destination, destPath = '', transferId, onProgress, onRegister }) {
  const leaf = isDir ? name || 'folder' : file?.name || name || 'file';
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    onRegister?.(xhr);
    xhr.open('POST', '/api/files/upload');
    for (const [header, value] of entryHeaders(leaf, { isDir, relPath, transferId, destination, destPath })) {
      xhr.setRequestHeader(header, value);
    }
    xhr.upload.onprogress = ({ lengthComputable, loaded, total }) => {
      if (lengthComputable) onProgress?.(loaded, total);
    };
    xhr.onload = () => {
      const accepted = xhr.status >= 200 && xhr.status <= 299;
      if (!accepted) return reject(rejection(xhr));
      const body = parseJson(xhr.responseText);
      resolve(body.parsed ? body.value : { name: leaf, path: relPath || leaf });
    };
    xhr.onerror = () => reject(new Error(t('files.networkError')));
    xhr.onabort = () => {
      const stopped = new Error(t('files.cancelled'));
      stopped.aborted = true;
      reject(stopped);
    };
    xhr.send(isDir ? null : file);
  });
}

/** Path the host stored an entry under, with the conventional one as a fallback. */
export const storedPath = (stored, transferId, fallbackName) =>
  stored?.path || `${transferId}/${stored?.name || fallbackName}`;

/** Uploads pasted files to the clipboard staging area, then puts them on the host clipboard. */
export async function stagePastedFiles(files) {
  const batch = newTransferId();
  const paths = [];
  for (const file of files) {
    const stored = await sendEntry({ file, relPath: '', destination: 'clipboard', transferId: batch });
    paths.push(storedPath(stored, batch, file.name));
  }
  if (paths.length > 0) await hostRequest('/api/clipboard', 'POST', { files: paths });
}
