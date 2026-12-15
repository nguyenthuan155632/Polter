// File and clipboard transfer between this browser and the host: the toast, the upload
// queue, file drops and clipboard sync.
import { createClipboardBridge } from './clipboard-sync.js';
import { attachDropZone } from './drop-zone.js';
import { createUploadQueue } from './queue.js';
import { createToast } from './toast.js';

/**
 * Installs transfer handling. getSession() returns the live session (null when none),
 * getDisplay() the shown display and getHostName() the host's name for messages.
 */
export function createTransferHub({ stage, viewport, getSession, getDisplay, getHostName }) {
  // Counts stage input; an automatic paste after a drop is skipped if the user acted meanwhile.
  let stageInteractions = 0;
  const noteStageInteraction = () => {
    stageInteractions++;
  };
  stage?.addEventListener?.('pointerdown', noteStageInteraction, { capture: true, passive: true });
  stage?.addEventListener?.('keydown', noteStageInteraction, { capture: true, passive: true });
  stage?.addEventListener?.('wheel', noteStageInteraction, { capture: true, passive: true });

  const toast = createToast();
  const clipboard = createClipboardBridge({
    getSession,
    getHostName,
    showToast: toast.show,
    hideToast: toast.hide,
  });
  const enqueue = createUploadQueue(toast.show, (files, autoPaste) =>
    clipboard.commitDroppedFiles(files, autoPaste, stageInteractions));

  attachDropZone({
    stage,
    viewport,
    getSession,
    getDisplay,
    showToast: toast.show,
    enqueue,
    interactionCount: () => stageInteractions,
    sessionKey: clipboard.currentSessionKey,
  });

  return {
    /** Shows a toast; the second argument is a hide delay in ms or the toast options. */
    showToast: (text, options) =>
      toast.show(text, typeof options === 'number' ? { autoHideMs: options } : (options || {})),
    hideToast: toast.hide,
    hasActionToast: toast.hasAction,
    syncBeforePaste: clipboard.syncBeforePaste,
    noteRemoteCopy: clipboard.noteRemoteCopy,
    handleRemoteMessage: clipboard.handleRemoteMessage,
  };
}
