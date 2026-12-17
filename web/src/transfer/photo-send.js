// Photos from this phone to the host: the phone's own picker (camera included) chooses them,
// the file transfer saves them in the host's Downloads folder, and the saved files' paths are
// typed at the cursor, quoted for a shell and followed by a space, never by Enter.
//
// The picker hides the page for a while on Android. The upload goes over HTTP and does not
// need the stream; the typing waits until the stream is back (reconnected if need be) and
// still shows the window or display the photos were picked for, and is dropped otherwise.
import { make } from '../core/dom.js';
import { t } from '../i18n/translate.js';
import { newTransferId, sendEntry } from './upload.js';

/** How long the saved paths wait for the session to be ready to type them. */
export const TYPE_WAIT_MS = 20_000;
/** How often readiness is checked while waiting. */
const READY_POLL_MS = 200;
const DONE_TOAST_MS = 3000;
const ERROR_TOAST_MS = 6000;

const CONTROL_CHARACTERS = /[\u0000-\u001f\u007f-\u009f]/;
/** Characters a POSIX shell takes literally outside quotes. */
const SHELL_PLAIN = /^[A-Za-z0-9_\/.,:@%+=-]+$/;

/**
 * `path` as one word for the host's shell: unchanged when it only has characters no shell
 * treats specially, else in single quotes (POSIX shells, macOS and Linux), where every
 * character is literal and a single quote is written as '\''. Windows hosts get double
 * quotes, which Windows file names cannot contain. Null for a path that must not be typed.
 */
export function shellQuote(path, platform = 'macos') {
  if (typeof path !== 'string' || !path || CONTROL_CHARACTERS.test(path)) return null;
  if (platform === 'windows') return /[\s&()^%!;,'`=+[\]{}]/.test(path) ? `"${path}"` : path;
  if (SHELL_PLAIN.test(path)) return path;
  return `'${path.replaceAll("'", `'\\''`)}'`;
}

const absolute = (path) => typeof path === 'string' && (path.startsWith('/') || /^[A-Za-z]:\\/.test(path));

/**
 * The absolute path of the saved file in an upload answer: `absolutePath`, or `path` when the
 * host itself gave an absolute one there. Null otherwise: a relative path is never typed.
 */
export function absolutePathOf(answer) {
  if (absolute(answer?.absolutePath)) return answer.absolutePath;
  return absolute(answer?.path) ? answer.path : null;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * The photo sender. Collaborators:
 * - `flushTyping()` sends the word being composed before the picker takes the focus away;
 * - `typeText(text)` types through the same path as the on-screen keyboard;
 * - `currentTarget()` describes what is shown now, `stillShows(target)` whether it still is;
 * - `inputReady()` whether input reaches the host now (connected, page visible);
 * - `getPlatform()` the host's platform, for the quoting;
 * - `showToast(text, options)` shows progress and results;
 * - `upload(entry)` and `wait(ms)` stand in for the transfer and the clock in tests.
 * Answers { prepare(), send(files, target) }.
 */
export function createPhotoSender({
  flushTyping,
  typeText,
  currentTarget,
  stillShows,
  inputReady,
  getPlatform = () => 'macos',
  showToast,
  upload = sendEntry,
  wait = sleep,
  typeWaitMs = TYPE_WAIT_MS,
}) {
  // Batches run one after the other, so their paths are typed in the order they were picked.
  let line = Promise.resolve();

  async function readyFor(target) {
    for (let waited = 0; ; waited += READY_POLL_MS) {
      if (!stillShows(target)) return false;
      if (inputReady()) return true;
      if (waited >= typeWaitMs) return false;
      await wait(READY_POLL_MS);
    }
  }

  async function uploadAll(files) {
    const saved = [];
    const failures = [];
    let unnamed = 0;
    const count = files.length;
    for (const [index, file] of files.entries()) {
      const progress = (loaded) => {
        const percent = file.size > 0 ? Math.min(100, Math.round((loaded / file.size) * 100)) : 0;
        showToast(t('photo.sending', { n: index + 1, count, percent }));
      };
      progress(0);
      try {
        const answer = await upload({
          file,
          relPath: '',
          destination: 'downloads',
          transferId: newTransferId(),
          onProgress: progress,
        });
        const path = absolutePathOf(answer);
        if (path) saved.push(path);
        else unnamed += 1;
      } catch (error) {
        failures.push(error?.message || t('files.uploadFailed'));
      }
    }
    return { saved, failures, unnamed };
  }

  async function deliver(files, target) {
    const { saved, failures, unnamed } = await uploadAll(files);
    const platform = getPlatform();
    const words = saved.map((path) => shellQuote(path, platform)).filter(Boolean);
    let typed = false;
    if (words.length && (await readyFor(target))) {
      typeText(`${words.join(' ')} `);
      typed = true;
    }
    if (failures.length) {
      showToast(t('photo.failed', { error: failures[0] }), { autoHideMs: ERROR_TOAST_MS });
    } else if (unnamed || words.length < saved.length) {
      showToast(t('photo.noPath'), { autoHideMs: ERROR_TOAST_MS });
    } else if (words.length && !typed) {
      showToast(t('photo.notTyped'), { autoHideMs: ERROR_TOAST_MS });
    } else if (typed) {
      showToast(t('photo.typed', { count: words.length }), { autoHideMs: DONE_TOAST_MS });
    }
    return { typed, saved, failures, unnamed };
  }

  return {
    /**
     * Runs right before the picker opens: the composing word goes out now (the picker takes the
     * focus, which would drop it) and what is shown now becomes the target of the paths.
     */
    prepare() {
      flushTyping();
      return currentTarget();
    },
    /** Uploads `files` and types their paths into `target`; resolves to what happened. */
    send(files, target) {
      const list = Array.from(files ?? []);
      if (!list.length) return Promise.resolve(null);
      const run = line.then(() => deliver(list, target));
      line = run.catch(() => {});
      return run;
    },
  };
}

/**
 * Puts the hidden file input of the picker on the page and answers open(), to be called from
 * a button's click (the browser only opens a picker during a tap). Images only, several at a
 * time; without a `capture` attribute Android offers the camera next to the gallery.
 */
export function attachPhotoPicker(sender) {
  const input = make('input');
  input.type = 'file';
  input.accept = 'image/*';
  input.multiple = true;
  input.hidden = true;
  input.tabIndex = -1;
  document.body.append(input);
  let target = null;
  input.addEventListener('change', () => {
    const files = Array.from(input.files ?? []);
    // Emptied so that the same photo can be picked again.
    input.value = '';
    if (files.length && target) void sender.send(files, target);
  });
  return {
    open() {
      target = sender.prepare();
      input.click();
    },
  };
}
