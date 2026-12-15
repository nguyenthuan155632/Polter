// Once-a-second stream sampling: the stats badge text, the network colour of the reveal
// handle, the relay marker, and the Data Saver suggestion on a congested link.
import { byId } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { describeNetworkPath } from './network-path.js';
import { createCongestionDetector } from './weak-network.js';

/** The host's network path is fetched again after this long. */
const PATH_REFRESH_MS = 5000;

export function createStatsHud({ getPrefs, getPanels, getTransfer, getSession, rememberRtcStats }) {
  let sampleTimer;
  let previous = null;
  let networkPath = '';
  let pathSession = null;
  let pathFetchedAt = 0;
  const congestion = createCongestionDetector();
  let congestionSession = null;

  function setHandleNetState(state) {
    const handle = byId('reveal-handle');
    if (!handle) return;
    if (!state || state === 'ok') delete handle.dataset.net;
    else handle.dataset.net = state;
  }

  function setHandleRelayState(path) {
    const handle = byId('reveal-handle');
    if (!handle) return;
    const isRelay = typeof path === 'string' && path.startsWith('relay:');
    if (isRelay) {
      handle.dataset.relay = 'true';
      handle.title = t('toolbar.showControls') + ' (' + describeNetworkPath(path) + ')';
    } else {
      delete handle.dataset.relay;
      handle.title = t('toolbar.showControls');
    }
  }

  /** Starts congestion detection over for the current session. */
  function resetCongestion() {
    congestion.reset();
    congestionSession = getSession() || null;
  }

  async function sample() {
    if (document.visibilityState !== 'visible') return;
    const session = getSession();
    if (!session) {
      setHandleNetState('ok');
      setHandleRelayState('');
      networkPath = '';
      pathSession = null;
      if (congestionSession !== null) {
        congestion.reset();
        congestionSession = null;
      }
      return;
    }
    if (session !== congestionSession) {
      congestion.reset();
      congestionSession = session;
    }
    if (session.pc.connectionState === 'disconnected' || session.pc.connectionState === 'failed') {
      setHandleNetState('err');
      congestion.reset();
      congestionSession = null;
      return;
    }
    if (session.id) {
      const now = Date.now();
      if (pathSession !== session || now - pathFetchedAt >= PATH_REFRESH_MS) {
        pathSession = session;
        pathFetchedAt = now;
        hostRequest('/api/sessions/' + encodeURIComponent(session.id) + '/stats')
          .then((record) => {
            if (getSession() !== session) return;
            networkPath = record.networkPath || '';
            setHandleRelayState(networkPath);
          })
          .catch(() => {});
      }
    }
    try {
      const report = await session.pc.getStats();
      if (session !== getSession()) return;
      rememberRtcStats?.(report, session.pc);
      let videoIn;
      let codec;
      let pair;
      for (const entry of report.values()) {
        if (entry.type === 'inbound-rtp' && entry.kind === 'video') videoIn = entry;
        if (entry.type === 'candidate-pair' && entry.nominated && entry.state === 'succeeded') pair = entry;
      }
      if (videoIn?.codecId) codec = report.get(videoIn.codecId);
      if (!videoIn) return;
      const now = videoIn.timestamp;
      const bytes = videoIn.bytesReceived ?? 0;
      const received = videoIn.packetsReceived ?? 0;
      const lost = videoIn.packetsLost ?? 0;
      const dropped = videoIn.framesDropped ?? 0;
      let mbps = null;
      let lossPct = 0;
      let pktsDelta = 0;
      let framesDroppedDelta = 0;
      let hasDelta = false;
      if (previous && previous.session === session && now > previous.now) {
        hasDelta = true;
        const seconds = (now - previous.now) / 1000;
        mbps = ((bytes - previous.bytes) * 8) / (seconds * 1e6);
        const receivedDelta = Math.max(0, received - previous.received);
        const lostDelta = Math.max(0, lost - previous.lost);
        pktsDelta = receivedDelta + lostDelta;
        lossPct = pktsDelta > 0 ? (lostDelta * 100) / pktsDelta : 0;
        framesDroppedDelta = Math.max(0, dropped - previous.dropped);
      }
      previous = { session, now, bytes, received, lost, dropped };
      const fps = Number.isFinite(videoIn.framesPerSecond) ? Math.round(videoIn.framesPerSecond) : null;
      const rtt = Number.isFinite(pair?.currentRoundTripTime) ? Math.round(pair.currentRoundTripTime * 1000) : null;
      const handleState =
        (rtt !== null && rtt >= 260) || lossPct >= 4
          ? 'err'
          : (rtt !== null && rtt >= 120) || lossPct >= 1
            ? 'warn'
            : 'ok';
      setHandleNetState(handleState);
      if (hasDelta && session.pc.connectionState === 'connected') {
        const prefs = getPrefs();
        const transfer = getTransfer?.();
        const canShow = Boolean(prefs && transfer && !transfer.hasActionToast?.());
        const check = congestion.sample({
          rttMs: rtt,
          lossPct,
          pktsDelta,
          framesDroppedDelta,
          canTrigger: canShow,
        });
        if (check.trigger) {
          if (!prefs.dataSaver) {
            transfer.showToast(t('net.slowHint'), {
              actionLabel: t('panel.dataSaver'),
              onAction: () => {
                getPanels()?.setDataSaver?.(true);
                transfer.hideToast?.();
              },
              autoHideMs: 12000,
            });
          } else {
            transfer.showToast(t('net.slowHintCheckRelay'), { autoHideMs: 10000 });
          }
        }
      }
      if (!getPrefs()?.hud) return;
      const relayLabel = networkPath.startsWith('relay:') ? describeNetworkPath(networkPath) : null;
      const parts = [
        codec?.mimeType ? codec.mimeType.split('/')[1]?.toUpperCase() : null,
        fps !== null ? fps + ' fps' : null,
        rtt !== null ? rtt + ' ms' : null,
        relayLabel,
        mbps !== null ? mbps.toFixed(1) + ' Mbps' : null,
        lossPct >= 0.1 ? t('hud.loss', { pct: lossPct.toFixed(1) }) : t('hud.loss', { pct: '0' }),
      ].filter(Boolean);
      byId('stats-badge-text').textContent = parts.join(' · ') || t('hud.waiting');
      const badgeState =
        (rtt !== null && rtt >= 100) || lossPct >= 3
          ? 'err'
          : (rtt !== null && rtt >= 40) || lossPct >= 1
            ? 'warn'
            : 'ok';
      byId('stats-badge-dot').className = 'stats-dot ' + badgeState;
    } catch {
      // Stats can fail while reconnecting; the next tick tries again.
    }
  }

  /** Restarts sampling; shows or hides the badge from the preferences. */
  function refresh() {
    clearInterval(sampleTimer);
    previous = null;
    const badge = byId('stats-badge');
    const showBadge = Boolean(getPrefs()?.hud);
    badge.hidden = !showBadge;
    if (showBadge) {
      byId('stats-badge-text').textContent = t('hud.connecting');
      byId('stats-badge-dot').className = 'stats-dot';
    }
    if (document.visibilityState !== 'visible') return;
    sample();
    sampleTimer = setInterval(sample, 1000);
  }

  /** Stops sampling while the page is hidden and restarts it when it shows again. */
  function watchVisibility() {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState !== 'visible') {
        clearInterval(sampleTimer);
        sampleTimer = null;
        return;
      }
      if (getPrefs()) refresh();
    });
  }

  return { refresh, resetCongestion, watchVisibility };
}
