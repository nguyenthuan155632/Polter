// Keeps the local and the host clipboard in step.
//
// Local -> host: before a paste reaches the host, the local clipboard (or the browser paste
// event's payload) is sent to the host unless it is unchanged or the host's value is the
// current one. Host -> local: text the host reports is written with the async Clipboard
// API; when that is not allowed a toast offers a Copy button.
//
// Every change of the clipboard state starts a new epoch, and answers that belong to an
// older epoch are ignored. A change of session starts over.
import { describeHostError, describeUnexpectedResponse } from '../core/host-errors.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { readLocalClipboard, snapshotOfPaste, textSignature } from './clipboard-content.js';
import { DeferredWrites } from './deferred-writes.js';
import { pasteRequestFields } from './drop-plan.js';
import { EchoLedger } from './echo-ledger.js';
import { formatByteSize } from './format.js';
import { stagePastedFiles } from './upload.js';

/** Host text is written locally after this pause, so that a burst costs one write. */
const HOST_TEXT_PAUSE_MS = 25;
const ERROR_TOAST_MS = 4000;
const COPY_OFFER_MS = 5000;
const DOWNLOAD_OFFER_MS = 12000;

const CLIPBOARD_PATH = '/api/clipboard';

// GET or POST /api/clipboard. Like hostRequest, but abortable and without the status shortcut.
async function clipboardCall(method, body, signal) {
  const hasBody = body !== undefined;
  const response = await fetch(CLIPBOARD_PATH, {
    method,
    cache: 'no-store',
    headers: hasBody ? { 'Content-Type': 'application/json' } : {},
    body: hasBody ? JSON.stringify(body) : undefined,
    signal,
  });
  const raw = await response.text();
  let answer = {};
  try {
    if (raw) answer = JSON.parse(raw);
  } catch {
    throw new Error(describeUnexpectedResponse(response.status));
  }
  if (response.ok) return answer;
  const { status } = response;
  throw Object.assign(new Error(describeHostError(answer.error, answer.code, status)), { status, code: answer.code });
}

/** How each kind of local snapshot reaches the host clipboard. */
const SEND = {
  files: ({ files }) => stagePastedFiles(files),
  html: ({ html, text }) => clipboardCall('POST', { html, text }),
  text: ({ text }) => clipboardCall('POST', { text }),
};

// Sessions are told apart by id; a session without an id field stands for itself.
function identityOf(session) {
  if (!session) return null;
  return session.id === undefined ? session : session.id;
}

// The Clipboard API refuses writes from a page that is hidden or not focused.
const pageIsAway = () => Boolean(document.hidden || (typeof document.hasFocus === 'function' && !document.hasFocus()));

function saveFromHost({ token, name }) {
  const link = document.createElement('a');
  link.href = `/api/files/download?token=${encodeURIComponent(token)}`;
  link.download = name;
  document.body.append(link);
  link.click();
  link.remove();
}

export class ClipboardBridge {
  #getSession;
  #getHostName;
  #notify;
  #dismissNotice;

  #sessionSeen = null;
  #epoch = 0;
  /** The host's clipboard is the newer one, and whether the page was left since it became so. */
  #hostHolds = false;
  #awaySince = false;
  /** Signature of the local value the host is known to have (or to have replaced). */
  #syncedSignature = null;
  /** Settles when the local value has been read after the host took the clipboard over. */
  #localNoted = Promise.resolve();

  #echoes = new EchoLedger();
  #writes = new DeferredWrites((job) => this.#writeLocally(job));
  /** Reading the host clipboard: the running pass, a repeat request and its abort handle. */
  #pull = { pass: null, again: false, abort: null };
  /** Sending to the host: posts run in a chain; `active` is { key, signature, echoed }. */
  #push = { chain: Promise.resolve(), active: null, pullAfter: null };
  /** Why the host cannot sync its clipboard, and whether that was shown already. */
  #getProblem;
  #problemTold = false;

  constructor({ getSession, getHostName, showToast, hideToast, getProblem = () => null }) {
    this.#getProblem = getProblem;
    this.#getSession = getSession;
    this.#getHostName = getHostName;
    this.#notify = showToast;
    this.#dismissNotice = hideToast;
    const noteAway = () => {
      if (this.#hostHolds) this.#awaySince = true;
    };
    window.addEventListener('blur', noteAway);
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) noteAway();
    });
  }

  // Shows once why the host cannot sync its clipboard (its `clipboardProblem`), if it says so.
  #tellProblem() {
    const problem = this.#getProblem();
    if (this.#problemTold || typeof problem !== 'string' || !problem) return;
    this.#problemTold = true;
    this.#notify(problem, { autoHideMs: ERROR_TOAST_MS });
  }

  /** Key of the current session; a change of session resets the clipboard state. */
  sessionKey = () => {
    const key = identityOf(typeof this.#getSession === 'function' ? this.#getSession() : null);
    if (key !== this.#sessionSeen) {
      this.#sessionSeen = key;
      this.#advance();
      this.#releaseHost();
      this.#echoes.clear();
      if (this.#push.active) this.#push.active.echoed = false;
    }
    return key;
  };

  // Starts a new epoch: the pending local write and any reading of the host clipboard
  // belong to the old one.
  #advance() {
    this.#writes.discard();
    this.#push.pullAfter = null;
    this.#stopPull();
    return ++this.#epoch;
  }

  #stopPull() {
    this.#pull.again = false;
    try {
      this.#pull.abort?.abort();
    } catch {}
  }

  #releaseHost() {
    this.#hostHolds = false;
    this.#awaySince = false;
  }

  // The host now owns the clipboard; the local value is noted so it is not sent back.
  #hostTookOver(epoch) {
    this.#hostHolds = true;
    this.#awaySince = pageIsAway();
    this.#localNoted = readLocalClipboard().then((local) => {
      if (epoch === this.#epoch && local && local.kind !== 'empty') this.#syncedSignature = local.sig;
    });
  }

  get #hostValueStands() {
    return this.#hostHolds && !this.#awaySince;
  }

  #nothingToSend(local) {
    return this.#hostValueStands || (this.#syncedSignature !== null && local.sig === this.#syncedSignature);
  }

  #isPostingFor(key) {
    return this.#push.active?.key === key;
  }

  // True when the host is only reporting back a value this page just sent.
  #claimEcho(signature, key) {
    const attempt = this.#push.active;
    if (attempt?.key === key && !attempt.echoed && attempt.signature === signature) {
      attempt.echoed = true;
      return true;
    }
    return this.#echoes.claim(signature);
  }

  /**
   * Puts dropped files (already uploaded to the clipboard area) on the host clipboard and,
   * for a drop onto an app, asks the host to paste them at the drop point (see
   * pasteRequestFields). Resolves to whether the host pasted or will paste.
   */
  async putDroppedFiles(files, pasteInto, inputMark) {
    const key = this.sessionKey();
    const body = { files, ...pasteRequestFields(pasteInto, key, inputMark) };
    const epoch = this.#advance();
    const answer = await hostRequest(CLIPBOARD_PATH, 'POST', body);
    if (key && this.sessionKey() === key && epoch === this.#epoch) this.#releaseHost();
    return Boolean(answer?.pasted || answer?.dropped || answer?.pending);
  }

  /**
   * Runs before a paste is sent to the host. `pasted` is the paste event's payload (from
   * readPastePayload), a promise of it, or undefined to read the local clipboard.
   * Resolves to false when the paste must not be sent (session changed, cancelled, post failed).
   */
  beforePaste = async (pasted) => {
    const key = this.sessionKey();
    if (!key) return false;
    this.#tellProblem();
    if (typeof pasted?.then === 'function') {
      pasted = await pasted;
      if (this.sessionKey() !== key || pasted?.cancelled) return false;
    }
    await this.#localNoted;
    if (this.sessionKey() !== key) return false;
    if (this.#hostValueStands) {
      // The host's own value is being pasted; it only has to arrive here first.
      await this.#writes.settle((job) => job.key === key && job.epoch === this.#epoch);
      return this.sessionKey() === key;
    }
    this.#writes.discard();
    const source = pasted === undefined ? readLocalClipboard() : snapshotOfPaste(pasted);
    const local = source instanceof Promise ? await source : source;
    if (this.sessionKey() !== key) return false;
    if (!local || local.kind === 'empty' || this.#nothingToSend(local)) return true;

    const post = () => this.#post(local, key);
    const posted = this.#push.chain.then(post, post);
    this.#push.chain = posted.catch(() => {});
    return posted;
  };

  async #post(local, key) {
    if (this.sessionKey() !== key) return false;
    await this.#localNoted;
    const writing = this.#writes.running;
    if (writing) await writing.catch(() => {});
    if (this.sessionKey() !== key) return false;
    if (this.#nothingToSend(local)) return true;

    const epoch = this.#advance();
    const attempt = { key, signature: local.sig, echoed: false };
    this.#push.active = attempt;
    try {
      await SEND[local.kind](local);
      if (this.sessionKey() !== key) return false;
      if (epoch === this.#epoch) {
        this.#releaseHost();
        this.#syncedSignature = local.sig;
        if (!attempt.echoed) this.#echoes.expect(local.sig);
      }
      return true;
    } catch (error) {
      if (this.sessionKey() === key) this.#notify(error.message, { autoHideMs: ERROR_TOAST_MS });
      return false;
    } finally {
      this.#push.active = null;
      this.#pullIfAskedMeanwhile();
    }
  }

  // A host change notice that arrived during a post is followed up once the post is over.
  #pullIfAskedMeanwhile() {
    const asked = this.#push.pullAfter;
    if (!asked) return;
    this.#push.pullAfter = null;
    if (asked.key && this.sessionKey() === asked.key && asked.epoch === this.#epoch) void this.#pullHostText(asked.key);
  }

  // The session a host text of `epoch` may be written for, or null when it is out of date.
  #sessionForHostText(text, epoch, key) {
    const live = this.sessionKey();
    if (!live || (key && live !== key)) return null;
    if (epoch !== this.#epoch || typeof text !== 'string') return null;
    return this.#isPostingFor(live) ? null : live;
  }

  // Takes a text the host reported and schedules its local write.
  #acceptHostText(text, epoch, key) {
    this.#writes.discard();
    const live = this.#sessionForHostText(text, epoch, key);
    if (!live || this.#echoes.claim(textSignature(text))) return;
    this.#echoes.clear();
    this.#hostHolds = true;
    this.#awaySince = pageIsAway();
    this.#writes.hold({ text, epoch, key: live }, HOST_TEXT_PAUSE_MS, () => this.sessionKey() === live);
  }

  async #writeLocally({ text, epoch, key }) {
    const live = this.#sessionForHostText(text, epoch, key);
    if (!live) return;
    const stillCurrent = () => this.sessionKey() === live && epoch === this.#epoch;
    // Without permission to write, the user can still copy with a click on the toast.
    const leaveToUser = (offer) => {
      this.#hostTookOver(epoch);
      if (!offer) return;
      this.#notify(t('files.copiedOn', { name: this.#getHostName() }), {
        actionLabel: t('files.copy'),
        onAction: () => {
          if (stillCurrent()) this.#writes.submit({ text, epoch, key: live });
        },
        autoHideMs: COPY_OFFER_MS,
      });
    };
    const writable = Boolean(navigator.clipboard?.writeText);
    if (!writable || pageIsAway()) {
      leaveToUser(writable);
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      if (stillCurrent()) leaveToUser(true);
      return;
    }
    if (stillCurrent()) {
      this.#releaseHost();
      this.#syncedSignature = textSignature(text);
    }
  }

  // Reads the host clipboard; a request made while a read is under way repeats the read.
  #pullHostText(forKey) {
    const key = forKey || this.sessionKey();
    if (!key) return Promise.resolve();
    const pull = this.#pull;
    if (pull.pass) {
      pull.again = true;
      return pull.pass;
    }
    const pass = this.#pullUntilQuiet(key);
    pull.pass = pass;
    pass.finally(() => {
      if (pull.pass !== pass) return;
      pull.pass = null;
      if (pull.again && this.sessionKey()) void this.#pullHostText();
    });
    return pass;
  }

  // One GET of the host clipboard: { answer } or { failure }.
  async #askHost() {
    const abort = new AbortController();
    this.#pull.abort = abort;
    try {
      return { answer: await clipboardCall('GET', undefined, abort.signal) };
    } catch (failure) {
      return { failure };
    } finally {
      if (this.#pull.abort === abort) this.#pull.abort = null;
    }
  }

  async #pullUntilQuiet(key) {
    const pull = this.#pull;
    const sameSession = () => this.sessionKey() === key;
    while (sameSession()) {
      pull.again = false;
      const epoch = this.#epoch;
      const result = await this.#askHost();
      if ('failure' in result) {
        const { failure } = result;
        if (failure?.name !== 'AbortError' && sameSession() && epoch === this.#epoch) {
          this.#notify(failure.message, { autoHideMs: ERROR_TOAST_MS });
        }
        if (pull.again && sameSession()) continue;
        return;
      }
      if (!sameSession()) return;
      if (pull.again) continue;
      const { text } = result.answer ?? {};
      if (epoch === this.#epoch && typeof text === 'string') this.#acceptHostText(text, epoch, key);
      return;
    }
  }

  /** Handles 'clipboard-text', 'clipboard-rich' and 'clipboard-file' messages from the host. */
  onHostMessage = async (message) => {
    const key = this.sessionKey();
    if (!key) return;
    switch (message.type) {
      case 'clipboard-rich':
        this.#hostCopiedContent();
        break;
      case 'clipboard-file':
        this.#hostCopiedContent();
        if (message.token && message.name) this.#offerDownload(message);
        break;
      case 'clipboard-text':
        await this.#hostTextChanged(message, key);
        break;
    }
  };

  // The host clipboard holds something that is not mirrored locally.
  #hostCopiedContent() {
    this.#echoes.clear();
    this.#hostTookOver(this.#advance());
  }

  #offerDownload(file) {
    const label = t('files.downloadLabel', { name: file.name, size: formatByteSize(file.size) });
    this.#notify(label, {
      actionLabel: t('files.download'),
      onAction: () => {
        saveFromHost(file);
        this.#dismissNotice();
      },
      autoHideMs: DOWNLOAD_OFFER_MS,
    });
  }

  async #hostTextChanged({ text, fetch: mustFetch }, key) {
    const carriesText = typeof text === 'string';
    if (this.#isPostingFor(key)) {
      // During a post only its own echo is expected; anything else is looked at afterwards.
      const isEcho = carriesText && this.#claimEcho(textSignature(text), key);
      if (!isEcho) this.#push.pullAfter = { key, epoch: this.#epoch };
      return;
    }
    this.#writes.discard();
    const epoch = ++this.#epoch;
    if (mustFetch === true && !carriesText) {
      await this.#pullHostText(key);
      return;
    }
    this.#stopPull();
    this.#acceptHostText(text, epoch, key);
  }

  /** Called on Cmd/Ctrl+C or X sent to the host: the host is about to own the clipboard. */
  noteHostCopy = () => {
    if (!this.sessionKey()) return;
    this.#tellProblem();
    this.#hostTookOver(this.#advance());
  };
}
