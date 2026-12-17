// Messages the host sends on the control channel: JSON objects with a `type`, and two
// plain-text signals.
import { t } from '../i18n/translate.js';
import { HOST_CURSOR_NAMES } from '../ui/remote-cursor.js';

/**
 * Returns the control channel's message handler for one session. JSON messages without a
 * handler here (clipboard and file transfer) go to the transfer hub; malformed ones are
 * ignored. `onSwitched()` runs when the host reversed the control direction and
 * `onDisplaysChanged()` when its display configuration changed. `onEncoderFailed()` runs
 * when the host can no longer encode the negotiated codec, `onScreenSharing(state)` when the
 * desktop's screen sharing question changes (Linux portal desktops), `onWindow(message)` when
 * the shared window was closed, hidden, shown again or resized.
 */
export function createControlRouter({
  isCurrent,
  stage,
  overlay,
  getTransfer,
  onSwitched,
  onDisplaysChanged,
  onEncoderFailed = () => {},
  onScreenSharing = () => {},
  onWindow = () => {},
}) {
  // A handler that returns false leaves the message to the transfer hub.
  const byType = new Map([
    ['host-update-state', ({ update }) => {
      overlay.receiveHostUpdate(update);
    }],
    ['direction-switched', () => {
      onSwitched();
    }],
    ['sas-result', ({ ok }) => {
      if (ok === false) getTransfer?.()?.showToast(t('stream.cadNeedsUnlock'), 5000);
    }],
    ['encoder-failed', () => {
      onEncoderFailed();
    }],
    ['screen-sharing', ({ state }) => {
      if (typeof state !== 'string') return false;
      onScreenSharing(state);
      return undefined;
    }],
    ['window', (message) => {
      if (typeof message.state !== 'string') return false;
      onWindow(message);
      return undefined;
    }],
    ['host-problem', ({ area, message }) => {
      if (area !== 'input' || typeof message !== 'string') return false;
      getTransfer?.()?.showToast(t('stream.inputUnavailable', { reason: message }), 8000);
      return undefined;
    }],
    ['cursor-embedded', ({ embedded }) => {
      stage.classList.toggle('cursor-in-video', !!embedded);
    }],
    ['cursor-shape', ({ cursor }) => {
      if (typeof cursor !== 'string') return false;
      const shape = HOST_CURSOR_NAMES.has(cursor) ? cursor : null;
      stage.style.cursor = shape ?? '';
      overlay.setTouchCursorShape(shape ?? 'default');
      return undefined;
    }],
  ]);

  async function routeJson(text) {
    try {
      const message = JSON.parse(text);
      const handle = byType.get(message?.type);
      if (handle && handle(message) !== false) return;
      await getTransfer().handleRemoteMessage(message);
    } catch {
      // Malformed control messages are ignored.
    }
  }

  return async ({ data }) => {
    if (!isCurrent()) return;
    if (typeof data !== 'string') return;
    if (data.startsWith('{')) await routeJson(data);
    else if (data === 'display-configuration-changed') await onDisplaysChanged();
    else if (data === 'direction-switched') onSwitched();
  };
}
