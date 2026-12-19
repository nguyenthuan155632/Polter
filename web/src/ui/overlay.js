// Everything drawn over the remote picture that is not a control: the connection screen,
// host update progress, the stats badge and the remote cursor shape.
import { byId } from '../core/dom.js';
import { ConnectionScreen } from './connection-overlay.js';
import { HostUpdateFollower } from './host-update.js';
import { watchUserActivity } from './quiet-watch.js';
import { RemoteCursor } from './remote-cursor.js';
import { SlowConnectHints } from './slow-connect.js';
import { StatsHud } from './stats-hud.js';

export function createOverlay(deps) {
  const { getHost, getPrefs, getPanels, getTransfer, getSession, rememberRtcStats } = deps;
  const slowHints = new SlowConnectHints({ getHost, getPrefs, getSession, rememberRtcStats });
  const screen = new ConnectionScreen(deps, slowHints.stop);
  const follower = new HostUpdateFollower({ getPanels, getSession, getTransfer, showConnection: screen.show });
  const userActive = watchUserActivity();
  const hud = new StatsHud({ getPrefs, getPanels, getTransfer, getSession, rememberRtcStats, userActive });
  const cursor = new RemoteCursor(byId('remote-stage'), byId('touch-pointer'));
  hud.pauseWhileHidden();

  return {
    receiveHostUpdate: follower.receive,
    refreshHud: hud.refresh,
    resetWeakNetworkDetector: hud.restartCongestionWatch,
    showConnection: screen.show,
    showAuth: screen.showAuth,
    clearSlowConnect: slowHints.stop,
    startSlowConnectHints: slowHints.watch,
    setTouchCursorShape: cursor.setTouchShape,
    resetRemoteCursor: cursor.reset,
  };
}
