// Hints for a connection that takes long: after a few seconds without a picture the
// connection screen says, once a second, what the connection is waiting for, and offers
// the H.264 fallback where that could help.
import { byId } from '../core/dom.js';
import { t } from '../i18n/translate.js';
import { hostUpdate } from './host-update.js';

const HINTS_AFTER_MS = 4000;
const HINT_REFRESH_MS = 1000;
const ICE_READY_STATES = ['connected', 'completed'];

// Packets received and frames decoded of the incoming video; zeros while unknown.
async function videoProgress(peer, rememberRtcStats) {
  try {
    const report = await peer.getStats();
    rememberRtcStats?.(report, peer);
    for (const entry of report.values()) {
      if (entry.type !== 'inbound-rtp' || entry.kind !== 'video') continue;
      return { packets: entry.packetsReceived || 0, decoded: entry.framesDecoded || 0 };
    }
  } catch {}
  return { packets: 0, decoded: 0 };
}

// What the connection is stuck on: ICE, the first video packet, or the decoder.
function describeWait(iceState, { packets, decoded }) {
  if (!ICE_READY_STATES.includes(iceState)) return t('probe.ice', { state: iceState });
  if (packets === 0) return t('probe.noVideo');
  return t('probe.decode', { pkts: packets, decoded });
}

// Falling back helps unless the session already runs H.264 in Data Saver mode, or the host
// cannot encode H.264 at all (a host that lists no codecs is assumed to).
function fallbackWouldHelp(host, prefs) {
  if (!prefs) return false;
  const offered = Array.isArray(host?.codecs) ? host.codecs : [];
  const hostHasH264 = offered.length === 0 || offered.includes('H264');
  return hostHasH264 && !(prefs.codec === 'H264' && prefs.dataSaver);
}

export class SlowConnectHints {
  #getHost;
  #getPrefs;
  #getSession;
  #rememberRtcStats;
  #startTimer = null;
  #refreshTimer = null;

  constructor({ getHost, getPrefs, getSession, rememberRtcStats }) {
    this.#getHost = getHost;
    this.#getPrefs = getPrefs;
    this.#getSession = getSession;
    this.#rememberRtcStats = rememberRtcStats;
  }

  /** Stops the hints and withdraws the fallback offer. */
  stop = () => {
    clearTimeout(this.#startTimer);
    clearInterval(this.#refreshTimer);
    this.#startTimer = this.#refreshTimer = null;
    byId('h264-fallback-button').hidden = true;
  };

  /** Starts the wait for `session`; hints follow unless the picture arrives or the attempt ends. */
  watch = (session) => {
    this.stop();
    const hint = () => this.#hint(session);
    this.#startTimer = setTimeout(() => {
      this.#startTimer = null;
      hint();
      this.#refreshTimer = setInterval(hint, HINT_REFRESH_MS);
    }, HINTS_AFTER_MS);
  };

  // The hints belong to a connection attempt that is still on screen and still undecided.
  #isOver(session) {
    const screen = byId('connect-overlay');
    return hostUpdate.updating || this.#getSession() !== session || screen.hidden || screen.classList.contains('failed');
  }

  async #hint(session) {
    if (this.#isOver(session)) {
      this.stop();
      return;
    }
    const iceState = session.pc.iceConnectionState || 'new';
    const progress = await videoProgress(session.pc, this.#rememberRtcStats);
    if (this.#isOver(session)) return;
    const detail = byId('connect-detail');
    detail.textContent = describeWait(iceState, progress);
    detail.hidden = false;
    byId('h264-fallback-button').hidden = !fallbackWouldHelp(this.#getHost(), this.#getPrefs());
  }
}
