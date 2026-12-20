// File and clipboard transfer between this browser and the host: the toast, the upload
// queue, file drops and clipboard sync.
import { ClipboardBridge } from './clipboard-sync.js';
import { withLatestWindow } from './drop-plan.js';
import { attachDropZone } from './drop-zone.js';
import { createUploadQueue } from './queue.js';
import { NoticeToast } from './toast.js';

/** Stage events that count as the user acting on the remote desktop. */
const STAGE_INPUT_EVENTS = ['pointerdown', 'keydown', 'wheel'];

/**
 * Installs transfer handling. getSession() returns the live session (null when none),
 * getDisplay() the shown display, getWindow() the shared window of it (or null) and
 * getHostName() the host's name for messages and getHost() its latest status.
 */
export function createTransferHub({ stage, viewport, getSession, getDisplay, getWindow, getHostName, getHost = () => null }) {
  // A running count of stage input. A drop remembers the count, and the automatic paste
  // that follows the upload is skipped when the user has acted on the stage since.
  let stageInputs = 0;
  for (const type of STAGE_INPUT_EVENTS) {
    stage?.addEventListener?.(type, () => void stageInputs++, { capture: true, passive: true });
  }
  const inputMark = () => stageInputs;

  const toast = new NoticeToast();
  const clipboard = new ClipboardBridge({
    getSession,
    getHostName,
    getProblem: () => getHost()?.clipboardProblem,
    showToast: toast.present,
    hideToast: toast.dismiss,
  });
  const enqueue = createUploadQueue(toast.present, (paths, pasteInto) =>
    clipboard.putDroppedFiles(paths, withLatestWindow(pasteInto, getWindow?.()), inputMark()));

  attachDropZone({
    stage,
    viewport,
    getSession,
    getDisplay,
    getWindow,
    getHost,
    showToast: toast.present,
    enqueue,
    inputMark,
    sessionKey: clipboard.sessionKey,
  });

  return {
    /** Shows a toast; the second argument is a hide delay in ms or the toast options. */
    showToast(text, options) {
      toast.present(text, typeof options === 'number' ? { autoHideMs: options } : options || {});
    },
    hideToast: toast.dismiss,
    hasActionToast: () => toast.offersAction,
    syncBeforePaste: clipboard.beforePaste,
    noteRemoteCopy: clipboard.noteHostCopy,
    handleRemoteMessage: clipboard.onHostMessage,
  };
}
