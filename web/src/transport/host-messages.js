// Messages the host sends on the control channel: JSON objects with a `type`, and one
// plain-text signal.
import { t } from '../i18n/translate.js';
import { createCursorPictures, HOST_CURSOR_NAMES } from '../ui/remote-cursor.js';

/**
 * Returns the control channel's message handler for one session. JSON messages without a
 * handler here (clipboard and file transfer) go to the transfer hub; malformed ones are
 * ignored. `onSwitched()` runs when the host reversed the control direction. `onEncoderFailed()`
 * runs when the host can no longer encode the negotiated codec, `onScreenSharing(state)` when the
 * desktop's screen sharing question changes (Linux portal desktops), `onWindow(message)` when
 * the shared window was closed, hidden, shown again or resized.
 */
export function createControlRouter({
  isCurrent,
  stage,
  overlay,
  getTransfer,
  onSwitched,
  onEncoderFailed = () => {},
  onScreenSharing = () => {},
  onWindow = () => {},
}) {
  const cursorPictures = createCursorPictures();
  // Counts cursor changes, so a cursor picture still being redrawn does not undo a later one.
  let cursorChanges = 0;
  // A handler that returns false leaves the message to the transfer hub.
  const byType = new Map([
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
      cursorChanges += 1;
      const shape = HOST_CURSOR_NAMES.has(cursor) ? cursor : null;
      stage.style.cursor = shape ?? '';
      overlay.setTouchCursorShape(shape ?? 'default');
      return undefined;
    }],
    // The host's own cursor picture (Wayland desktops), drawn as the local cursor.
    ['cursor-image', async (message) => {
      const change = ++cursorChanges;
      overlay.setTouchCursorShape('default');
      const css = await cursorPictures.css(message);
      if (change === cursorChanges) stage.style.cursor = css ?? '';
      return undefined;
    }],
  ]);

  async function routeJson(text) {
    try {
      const message = JSON.parse(text);
      const handle = byType.get(message?.type);
      if (handle && (await handle(message)) !== false) return;
      await getTransfer().handleRemoteMessage(message);
    } catch {
      // Malformed control messages are ignored.
    }
  }

  return async ({ data }) => {
    if (!isCurrent()) return;
    if (typeof data !== 'string') return;
    if (data.startsWith('{')) await routeJson(data);
    else if (data === 'direction-switched') onSwitched();
  };
}
