// Coordinates browser tabs so that one display is streamed in one tab at a time.
import { SESSION_CHANNEL_NAME } from '../core/storage-keys.js';

/**
 * Opens the shared channel (when BroadcastChannel exists). claim(displayId) tells the other
 * tabs that this tab now shows that display; onClaimedElsewhere(displayId) runs when another
 * tab claims one. Messages are { type: 'claim', tabId, displayId }.
 */
export function createTabClaims(onClaimedElsewhere) {
  const tabId = Math.random().toString(36).slice(2);
  const channel = typeof BroadcastChannel === 'function' ? new BroadcastChannel(SESSION_CHANNEL_NAME) : null;
  if (channel) {
    channel.onmessage = ({ data }) => {
      if (!data || data.type !== 'claim' || data.tabId === tabId) return;
      onClaimedElsewhere(data.displayId);
    };
  }
  return {
    claim: (displayId) => channel?.postMessage({ type: 'claim', tabId, displayId }),
  };
}
