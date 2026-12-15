// Everything drawn over the remote picture that is not a control: the connection screen,
// host update progress, the stats badge and the remote cursor shape.
import { byId } from '../core/dom.js';
import { createConnectionOverlay } from './connection-overlay.js';
import { createHostUpdateFollower } from './host-update.js';
import { createRemoteCursor } from './remote-cursor.js';
import { createStatsHud } from './stats-hud.js';

export function createOverlay({
  getHost,
  getPrefs,
  getPanels,
  getTransfer,
  getSession,
  getConnStates,
  getRtcSummary,
  refreshRtcSummary,
  rememberRtcStats,
  clearConnectOverlay,
  reveal,
  load,
}) {
  const stage = byId('remote-stage');
  const pointerEl = byId('touch-pointer');

  // Late-bound: the host update follower and the screen call each other.
  let screen;
  const showConnection = (...args) => screen.show(...args);

  const receiveHostUpdate = createHostUpdateFollower({ getPanels, getSession, getTransfer, showConnection });
  const hud = createStatsHud({ getPrefs, getPanels, getTransfer, getSession, rememberRtcStats });
  screen = createConnectionOverlay({
    getHost,
    getPrefs,
    getSession,
    getConnStates,
    getRtcSummary,
    refreshRtcSummary,
    rememberRtcStats,
    clearConnectOverlay,
    reveal,
    load,
  });
  const cursor = createRemoteCursor(stage, pointerEl);
  hud.watchVisibility();

  return {
    receiveHostUpdate,
    refreshHud: hud.refresh,
    resetWeakNetworkDetector: hud.resetCongestion,
    showConnection,
    showAuth: screen.showAuth,
    clearSlowConnect: screen.clearSlowConnect,
    startSlowConnectHints: screen.startSlowConnectHints,
    setTouchCursorShape: cursor.setTouchShape,
    resetRemoteCursor: cursor.reset,
  };
}
