// Messages the host sends on the control channel: JSON objects with a `type`, and two
// plain-text signals.
import { t } from '../i18n/translate.js';
import { HOST_CURSOR_NAMES } from '../ui/remote-cursor.js';

/**
 * Returns the control channel's message handler for one session. JSON messages without a
 * handler here (clipboard and file transfer) go to the transfer hub; malformed ones are
 * ignored. `onSwitched()` runs when the host reversed the control direction and
 * `onDisplaysChanged()` when its display configuration changed.
 */
export function createControlRouter({ isCurrent, stage, overlay, getTransfer, onSwitched, onDisplaysChanged }) {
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
