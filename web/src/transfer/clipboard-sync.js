// Keeps the local and the host clipboard in step.
//
// Local -> host: before a paste reaches the host, the local clipboard (or the browser paste
// event's payload) is posted to /api/clipboard unless it is unchanged or the host owns the
// clipboard. Host -> local: 'clipboard-text' messages are written with the async Clipboard
// API; when that is not allowed a toast offers a Copy button. Every change bumps
// `clipboardVersion` so that late answers for an older state are ignored, and all state
// resets when the session changes.
import { hostRequest } from '../core/http.js';
import { htmlHasMedia, extensionForMime } from '../core/mime.js';
import { describeHostError, describeUnexpectedResponse, t } from '../i18n/translate.js';
import { formatByteSize } from './format.js';
import { uploadClipboardFiles } from './upload.js';

/** How long a posted value may come back from the host as an echo. */
const ECHO_WINDOW_MS = 500;
const MAX_EXPECTED_ECHOES = 16;
/** Host clipboard writes are coalesced for this long. */
const REMOTE_WRITE_DELAY_MS = 25;

const textSignature = (text) => `text:${text.length}:${text}`;
const htmlSignature = (html, text) => `html:${html.length}:${html}|${text.length}:${text}`;
const filesSignature = (files) => 'files:' + files.map((file) => `${file.name}:${file.size}:${file.lastModified}`).join('|');

// Signature of an image: type, size and the hex of its first and last 64 bytes.
async function imageSignature(blob, type) {
  const head = new Uint8Array(await blob.slice(0, 64).arrayBuffer());
  const tail = new Uint8Array(await blob.slice(Math.max(0, blob.size - 64)).arrayBuffer());
  let hex = '';
  for (const byte of head) hex += byte.toString(16).padStart(2, '0');
  hex += ':';
  for (const byte of tail) hex += byte.toString(16).padStart(2, '0');
  return `image:${type}:${blob.size}:${hex}`;
}

// Reads the local clipboard: an image first, then HTML with media (or without text), then text.
// Resolves to null when the clipboard cannot be read.
async function readLocalClipboard() {
  if (!navigator.clipboard) return null;
  try {
    if (navigator.clipboard.read) {
      const items = await navigator.clipboard.read();
      for (const item of items) {
        const imageType =
          item.types.find((type) => type === 'image/png') ||
          item.types.find((type) => type === 'image/jpeg') ||
          item.types.find((type) => type.startsWith('image/'));
        if (imageType) {
          const blob = await item.getType(imageType);
          const extension = extensionForMime(imageType);
          const file = new File([blob], `clipboard-${Date.now()}.${extension}`, { type: imageType });
          return { kind: 'files', files: [file], sig: await imageSignature(blob, imageType) };
        }
      }
      for (const item of items) {
        if (item.types.includes('text/html')) {
          const html = await (await item.getType('text/html')).text();
          let text = '';
          if (item.types.includes('text/plain')) {
            text = await (await item.getType('text/plain')).text();
          } else if (navigator.clipboard.readText) {
            try {
              text = await navigator.clipboard.readText();
            } catch {}
          }
          if (html && (htmlHasMedia(html) || !text)) {
            return { kind: 'html', html, text, sig: htmlSignature(html, text) };
          }
        }
      }
    }
    const text = await navigator.clipboard.readText();
    if (text) return { kind: 'text', text, sig: textSignature(text) };
    return { kind: 'empty', sig: '' };
  } catch {
    return null;
  }
}

// GET or POST /api/clipboard. Like hostRequest, but abortable and without the status shortcut.
async function clipboardRequest(method = 'GET', body, signal) {
  const response = await fetch('/api/clipboard', {
    method,
    cache: 'no-store',
    headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  });
  const text = await response.text();
  let data;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    throw new Error(describeUnexpectedResponse(response.status));
  }
  if (!response.ok) {
    const failure = new Error(describeHostError(data.error, data.code, response.status));
    failure.status = response.status;
    failure.code = data.code;
    throw failure;
  }
  return data;
}

export function createClipboardBridge({ getSession, getHostName, showToast, hideToast }) {
  let lastLocalSignature = null;
  let hostOwnsClipboard = false;
  let leftSinceHostOwnership = false;
  let clipboardVersion = 0;
  let localSnapshot = Promise.resolve();
  let fetchInFlight = null;
  let fetchDirty = false;
  let fetchAbort = null;
  let postChain = Promise.resolve();
  let postsInFlight = 0;
  let postSessionKey = null;
  let inFlightPostSignature = null;
  let inFlightEchoConsumed = false;
  const expectedEchoes = [];
  let fetchAfterPost = false;
  let fetchAfterPostSessionKey = null;
  let fetchAfterPostVersion = 0;
  let writeInFlight = null;
  let writeTimer = null;
  let queuedWrite = null;
  let lastSessionKey = null;

  function isPostingFor(key) {
    return postsInFlight > 0 && postSessionKey === key;
  }

  function pruneExpectedEchoes(now = performance.now()) {
    for (let i = expectedEchoes.length - 1; i >= 0; i--) {
      if (expectedEchoes[i].expiresAt <= now) expectedEchoes.splice(i, 1);
    }
  }

  function forgetExpectedEchoes() {
    expectedEchoes.length = 0;
  }

  function expectEcho(signature) {
    if (!signature) return;
    const now = performance.now();
    pruneExpectedEchoes(now);
    expectedEchoes.push({ sig: signature, expiresAt: now + ECHO_WINDOW_MS });
    if (expectedEchoes.length > MAX_EXPECTED_ECHOES) expectedEchoes.shift();
  }

  // True when the host is only reporting back a value this page just posted.
  function takeExpectedEcho(signature, key) {
    if (isPostingFor(key) && !inFlightEchoConsumed && signature === inFlightPostSignature) {
      inFlightEchoConsumed = true;
      return true;
    }
    const now = performance.now();
    pruneExpectedEchoes(now);
    const index = expectedEchoes.findIndex((entry) => entry.sig === signature);
    if (index !== -1) {
      expectedEchoes.splice(index, 1);
      return true;
    }
    return false;
  }

  function dropQueuedWrite() {
    if (writeTimer) {
      clearTimeout(writeTimer);
      writeTimer = null;
    }
    queuedWrite = null;
  }

  function drainWrites() {
    if (writeInFlight) return writeInFlight;
    const run = (async () => {
      while (queuedWrite && !writeTimer) {
        const next = queuedWrite;
        queuedWrite = null;
        await writeHostTextLocally(next.text, next.version, next.sessKey);
      }
    })();
    writeInFlight = run;
    run.finally(() => {
      if (writeInFlight === run) {
        writeInFlight = null;
        if (queuedWrite && !writeTimer) {
          void drainWrites();
        }
      }
    });
    return run;
  }

  async function finishQueuedWrite(key) {
    if (writeTimer) {
      clearTimeout(writeTimer);
      writeTimer = null;
    }
    if (queuedWrite && (queuedWrite.sessKey !== key || queuedWrite.version !== clipboardVersion)) {
      queuedWrite = null;
    }
    if (writeInFlight || queuedWrite) {
      await drainWrites();
    }
  }

  function keyOf(session) {
    if (!session) return null;
    return session.id !== undefined ? session.id : session;
  }

  /** Key of the current session; a change of session resets the clipboard state. */
  function currentSessionKey() {
    const key = keyOf(typeof getSession === 'function' ? getSession() : null);
    if (key !== lastSessionKey) {
      lastSessionKey = key;
      clipboardVersion++;
      hostOwnsClipboard = false;
      leftSinceHostOwnership = false;
      dropQueuedWrite();
      forgetExpectedEchoes();
      inFlightEchoConsumed = false;
      fetchAfterPost = false;
      fetchAfterPostSessionKey = null;
      fetchDirty = false;
      try {
        fetchAbort?.abort();
      } catch {}
    }
    return key;
  }

  window.addEventListener('blur', () => {
    if (hostOwnsClipboard) leftSinceHostOwnership = true;
  });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && hostOwnsClipboard) leftSinceHostOwnership = true;
  });

  /**
   * Puts dropped files (already uploaded to the clipboard area) on the host clipboard and,
   * for a drop onto an app, asks the host to paste them at the drop point. The paste is only
   * requested in the same session and, unless the target window is tracked, when the stage
   * saw no input since the drop. Resolves to whether the host pasted or will paste.
   */
  async function commitDroppedFiles(files, autoPaste, stageInteractionCount) {
    const payload = { files };
    const commitKey = currentSessionKey();
    const sameSession = Boolean(commitKey && autoPaste?.sessionKey && commitKey === autoPaste.sessionKey);
    const interacted = Boolean(autoPaste && stageInteractionCount !== autoPaste.interactionSeq);
    const windowTrack = autoPaste?.windowTrack || null;
    if (autoPaste && sameSession && (!interacted || windowTrack)) {
      payload.paste = true;
      payload.x = autoPaste.x;
      payload.y = autoPaste.y;
      if (autoPaste.display) payload.display = autoPaste.display;
      if (windowTrack) {
        payload.windowId = windowTrack.windowId;
        payload.relX = windowTrack.relX;
        payload.relY = windowTrack.relY;
        payload.winW = windowTrack.winW;
        payload.winH = windowTrack.winH;
        payload.interacted = interacted;
      }
    }
    const commitVersion = ++clipboardVersion;
    dropQueuedWrite();
    fetchAfterPost = false;
    fetchAfterPostSessionKey = null;
    fetchDirty = false;
    try {
      fetchAbort?.abort();
    } catch {}
    const answer = await hostRequest('/api/clipboard', 'POST', payload);
    if (commitKey && currentSessionKey() === commitKey && commitVersion === clipboardVersion) {
      hostOwnsClipboard = false;
      leftSinceHostOwnership = false;
    }
    return Boolean(answer?.pasted || answer?.dropped || answer?.pending);
  }

  /**
   * Runs before a paste is sent to the host. `pastedPayload` is the paste event's payload
   * (from readPastePayload), a promise of it, or undefined to read the local clipboard.
   * Resolves to false when the paste must not be sent (session changed, cancelled, post failed).
   */
  async function syncBeforePaste(pastedPayload) {
    const key = currentSessionKey();
    if (!key) return false;
    if (typeof pastedPayload?.then === 'function') {
      pastedPayload = await pastedPayload;
      if (currentSessionKey() !== key) return false;
      if (pastedPayload?.cancelled) return false;
    }
    await localSnapshot;
    if (currentSessionKey() !== key) return false;
    if (hostOwnsClipboard && !leftSinceHostOwnership) {
      await finishQueuedWrite(key);
      if (currentSessionKey() !== key) return false;
      return true;
    }
    dropQueuedWrite();
    let local;
    if (pastedPayload !== undefined) {
      if (pastedPayload?.kind === 'files' && pastedPayload.files?.length > 0) {
        const { files } = pastedPayload;
        const sig =
          files.length === 1 && files[0].type?.startsWith('image/')
            ? await imageSignature(files[0], files[0].type)
            : filesSignature(files);
        local = { kind: 'files', files, sig };
      } else if (pastedPayload?.kind === 'html' && pastedPayload.html) {
        const text = pastedPayload.text || '';
        local = { kind: 'html', html: pastedPayload.html, text, sig: htmlSignature(pastedPayload.html, text) };
      } else if (pastedPayload?.kind === 'text' && pastedPayload.text) {
        local = { kind: 'text', text: pastedPayload.text, sig: textSignature(pastedPayload.text) };
      } else {
        local = { kind: 'empty', sig: '' };
      }
    } else {
      local = await readLocalClipboard();
    }
    if (currentSessionKey() !== key) return false;
    if (!local || local.kind === 'empty') return true;
    if (hostOwnsClipboard && !leftSinceHostOwnership) return true;
    if (lastLocalSignature !== null && local.sig === lastLocalSignature) return true;

    const post = async () => {
      if (currentSessionKey() !== key) return false;
      await localSnapshot;
      if (writeInFlight) {
        try {
          await writeInFlight;
        } catch {}
      }
      if (currentSessionKey() !== key) return false;
      if (hostOwnsClipboard && !leftSinceHostOwnership) return true;
      if (lastLocalSignature !== null && local.sig === lastLocalSignature) return true;

      const postVersion = ++clipboardVersion;
      dropQueuedWrite();
      fetchAfterPost = false;
      fetchAfterPostSessionKey = null;
      fetchDirty = false;
      try {
        fetchAbort?.abort();
      } catch {}
      inFlightPostSignature = local.sig;
      inFlightEchoConsumed = false;
      postSessionKey = key;
      postsInFlight++;
      try {
        if (local.kind === 'files') {
          await uploadClipboardFiles(local.files);
        } else if (local.kind === 'html') {
          await clipboardRequest('POST', { html: local.html, text: local.text });
        } else if (local.kind === 'text') {
          await clipboardRequest('POST', { text: local.text });
        }
        if (currentSessionKey() !== key) return false;
        if (postVersion === clipboardVersion) {
          hostOwnsClipboard = false;
          leftSinceHostOwnership = false;
          lastLocalSignature = local.sig;
          if (!inFlightEchoConsumed) expectEcho(local.sig);
        }
        return true;
      } catch (error) {
        if (currentSessionKey() === key) {
          showToast(error.message, { autoHideMs: 4000 });
        }
        return false;
      } finally {
        if (inFlightPostSignature === local.sig) {
          inFlightPostSignature = null;
          inFlightEchoConsumed = false;
        }
        postsInFlight--;
        if (postsInFlight === 0) {
          postSessionKey = null;
          if (fetchAfterPost) {
            const targetKey = fetchAfterPostSessionKey;
            const targetVersion = fetchAfterPostVersion;
            fetchAfterPost = false;
            fetchAfterPostSessionKey = null;
            if (targetKey && currentSessionKey() === targetKey && targetVersion === clipboardVersion) {
              void fetchHostClipboard(targetKey);
            }
          }
        }
      }
    };

    const next = postChain.then(post, post);
    postChain = next.then(() => {}, () => {});
    return next;
  }

  // The host now owns the clipboard; remember the local value so it is not posted back.
  function takeHostOwnership(version) {
    hostOwnsClipboard = true;
    leftSinceHostOwnership = Boolean(document.hidden || (typeof document.hasFocus === 'function' && !document.hasFocus()));
    localSnapshot = (async () => {
      const local = await readLocalClipboard();
      if (version === clipboardVersion && local && local.kind !== 'empty') {
        lastLocalSignature = local.sig;
      }
    })();
  }

  function queueHostTextWrite(text, version, key) {
    dropQueuedWrite();
    const current = currentSessionKey();
    if (!current || (key && current !== key)) return;
    if (version !== clipboardVersion || typeof text !== 'string') return;
    if (isPostingFor(current)) return;
    const signature = textSignature(text);
    if (takeExpectedEcho(signature, current)) return;
    forgetExpectedEchoes();
    hostOwnsClipboard = true;
    leftSinceHostOwnership = Boolean(document.hidden || (typeof document.hasFocus === 'function' && !document.hasFocus()));
    queuedWrite = { text, version, sessKey: current };
    writeTimer = setTimeout(() => {
      writeTimer = null;
      if (currentSessionKey() !== current) {
        queuedWrite = null;
        return;
      }
      void drainWrites();
    }, REMOTE_WRITE_DELAY_MS);
  }

  async function writeHostTextLocally(text, version, key) {
    const current = currentSessionKey();
    if (!current || (key && current !== key)) return;
    if (version !== clipboardVersion || typeof text !== 'string') return;
    if (isPostingFor(current)) return;
    const signature = textSignature(text);
    const offerCopy = () => showToast(t('transfer.copiedOn', { name: getHostName() }), {
      actionLabel: t('transfer.copy'),
      onAction: () => {
        if (currentSessionKey() !== current || version !== clipboardVersion) return;
        dropQueuedWrite();
        queuedWrite = { text, version, sessKey: current };
        void drainWrites();
      },
      autoHideMs: 5000,
    });
    if (!navigator.clipboard?.writeText || document.hidden || (typeof document.hasFocus === 'function' && !document.hasFocus())) {
      takeHostOwnership(version);
      if (navigator.clipboard?.writeText) offerCopy();
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      if (currentSessionKey() === current && version === clipboardVersion) {
        hostOwnsClipboard = false;
        leftSinceHostOwnership = false;
        lastLocalSignature = signature;
      }
    } catch {
      if (currentSessionKey() !== current || version !== clipboardVersion) return;
      takeHostOwnership(version);
      offerCopy();
    }
  }

  // GET /api/clipboard, repeated while new change notices arrive during the request.
  function fetchHostClipboard(key) {
    const current = key || currentSessionKey();
    if (!current) return Promise.resolve();
    if (fetchInFlight) {
      fetchDirty = true;
      return fetchInFlight;
    }
    const run = (async () => {
      while (true) {
        if (currentSessionKey() !== current) break;
        fetchDirty = false;
        const version = clipboardVersion;
        const controller = new AbortController();
        fetchAbort = controller;
        let data;
        try {
          data = await clipboardRequest('GET', undefined, controller.signal);
        } catch (error) {
          if (error?.name !== 'AbortError' && currentSessionKey() === current && version === clipboardVersion) {
            showToast(error.message, { autoHideMs: 4000 });
          }
          if (!fetchDirty || currentSessionKey() !== current) break;
          continue;
        } finally {
          if (fetchAbort === controller) fetchAbort = null;
        }
        if (currentSessionKey() !== current) break;
        if (fetchDirty) continue;
        if (version === clipboardVersion && typeof data?.text === 'string') {
          queueHostTextWrite(data.text, version, current);
        }
        if (!fetchDirty) break;
      }
    })();
    fetchInFlight = run;
    run.finally(() => {
      if (fetchInFlight === run) {
        fetchInFlight = null;
        if (fetchDirty && currentSessionKey()) {
          void fetchHostClipboard();
        }
      }
    });
    return run;
  }

  /** Handles 'clipboard-text', 'clipboard-rich' and 'clipboard-file' messages from the host. */
  async function handleRemoteMessage(message) {
    const key = currentSessionKey();
    if (!key) return;
    if (message.type === 'clipboard-rich') {
      dropQueuedWrite();
      forgetExpectedEchoes();
      fetchAfterPost = false;
      fetchAfterPostSessionKey = null;
      fetchDirty = false;
      try {
        fetchAbort?.abort();
      } catch {}
      takeHostOwnership(++clipboardVersion);
      return;
    }
    if (message.type === 'clipboard-file') {
      dropQueuedWrite();
      forgetExpectedEchoes();
      fetchAfterPost = false;
      fetchAfterPostSessionKey = null;
      fetchDirty = false;
      try {
        fetchAbort?.abort();
      } catch {}
      takeHostOwnership(++clipboardVersion);
    }
    if (message.type === 'clipboard-text') {
      if (isPostingFor(key)) {
        if (typeof message.text !== 'string' || !takeExpectedEcho(textSignature(message.text), key)) {
          fetchAfterPost = true;
          fetchAfterPostSessionKey = key;
          fetchAfterPostVersion = clipboardVersion;
        }
        return;
      }
      dropQueuedWrite();
      const version = ++clipboardVersion;
      if (message.fetch === true && typeof message.text !== 'string') {
        await fetchHostClipboard(key);
        return;
      }
      fetchDirty = false;
      try {
        fetchAbort?.abort();
      } catch {}
      queueHostTextWrite(message.text, version, key);
      return;
    }
    if (message.type === 'clipboard-file' && message.token && message.name) {
      const label = t('transfer.downloadLabel', { name: message.name, size: formatByteSize(message.size) });
      showToast(label, {
        actionLabel: t('transfer.download'),
        onAction: () => {
          const link = document.createElement('a');
          link.href = '/api/files/download?token=' + encodeURIComponent(message.token);
          link.download = message.name;
          document.body.append(link);
          link.click();
          link.remove();
          hideToast();
        },
        autoHideMs: 12000,
      });
    }
  }

  /** Called on Cmd/Ctrl+C or X sent to the host: the host is about to own the clipboard. */
  function noteRemoteCopy() {
    if (!currentSessionKey()) return;
    dropQueuedWrite();
    fetchAfterPost = false;
    fetchAfterPostSessionKey = null;
    fetchDirty = false;
    try {
      fetchAbort?.abort();
    } catch {}
    takeHostOwnership(++clipboardVersion);
  }

  return { currentSessionKey, commitDroppedFiles, syncBeforePaste, noteRemoteCopy, handleRemoteMessage };
}
