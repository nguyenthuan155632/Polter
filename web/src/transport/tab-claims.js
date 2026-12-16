// Coordinates browser tabs so that one display is streamed in one tab at a time.
import { SESSION_CHANNEL_NAME } from '../core/storage-keys.js';

/**
 * Opens the shared channel (when BroadcastChannel exists). claim(displayId) tells the other
 * tabs that this tab now shows that display; onClaimedElsewhere(displayId) runs when another
 * tab claims one. Messages are { type: 'claim', tabId, displayId }.
 */
export function createTabClaims(onClaimedElsewhere) {
  if (typeof BroadcastChannel !== 'function') return { claim() {} };
  const self = Math.random().toString(36).slice(2);
  const channel = new BroadcastChannel(SESSION_CHANNEL_NAME);
  channel.onmessage = ({ data }) => {
    const fromOtherTab = data?.type === 'claim' && data.tabId !== self;
    if (fromOtherTab) onClaimedElsewhere(data.displayId);
  };
  return {
    claim: (displayId) => channel.postMessage({ type: 'claim', tabId: self, displayId }),
  };
}
