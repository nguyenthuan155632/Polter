// Once-a-second stream sampling: the stats badge text, the network colour of the reveal
// handle, the relay marker, the Data Saver suggestion on a congested link, and the alert when
// a long job on the host has finished.
import {
  inNativeShell,
  notifyJobDone,
  onShellTick,
  tellShellJobWatch,
  tellShellWorking,
  watchedInBackground,
} from '../app/native-shell.js';
import { nativeVideoLine } from '../app/native-video.js';
import { byId } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { paceLine, watchFramePace } from './frame-pace.js';
import { describeNetworkPath, isRelayPath } from './network-path.js';
import { PictureMeter, captureBadgeNote, hostQp, pictureBadgeLine, shownScaleOf } from './picture-quality.js';
import { alertFor, createQuietWatch, createWorkWatch } from './quiet-watch.js';
import { StreamMeter, gradeLink } from './stream-meter.js';
import { createCongestionDetector } from './weak-network.js';

const SAMPLE_EVERY_MS = 1000;
/** Samples closer than this are one: the page's timer and the app's tick may both ask. */
const SAMPLE_MIN_GAP_MS = 700;
/** The host's network path is fetched again after this long. */
const PATH_MAX_AGE_MS = 5000;
/** The reveal handle only warns of a link that disturbs use; the badge is stricter. */
const HANDLE_LIMITS = { fair: { rttMs: 120, lossPct: 1 }, bad: { rttMs: 260, lossPct: 4 } };
const BADGE_LIMITS = { fair: { rttMs: 40, lossPct: 1 }, bad: { rttMs: 100, lossPct: 3 } };
const BROKEN_STATES = ['disconnected', 'failed'];
/** Two short buzzes when a long job has finished. */
const DONE_BUZZ_MS = [90, 70, 90];
const DONE_TOAST_MS = 6000;

// The Android app keeps a session alive in the background; sampling goes on there so that a
// finished job is still noticed. A hidden page's timers stop after about a minute, so there the
// app's once-a-second tick takes the samples.
const onScreen = () => document.visibilityState === 'visible';
const pageIsVisible = () => onScreen() || watchedInBackground();

// The reveal handle carries the link quality as a colour and marks relayed connections.
const handleMarks = {
  quality(grade) {
    const handle = byId('reveal-handle');
    if (!handle) return;
    if (grade === 'ok') delete handle.dataset.net;
    else handle.dataset.net = grade;
  },
  route(path) {
    const handle = byId('reveal-handle');
    if (!handle) return;
    const title = t('bar.reveal');
    if (isRelayPath(path)) {
      handle.dataset.relay = 'true';
      handle.title = `${title} (${describeNetworkPath(path)})`;
    } else {
      delete handle.dataset.relay;
      handle.title = title;
    }
  },
};

function badgeLine(reading, path) {
  const { codec, fps, rttMs, mbps, lossPct } = reading;
  const facts = [
    codec,
    fps !== null && `${fps} fps`,
    rttMs !== null && `${rttMs} ms`,
    isRelayPath(path) && describeNetworkPath(path),
    mbps !== null && `${mbps.toFixed(1)} Mbps`,
    t('badge.loss', { pct: lossPct >= 0.1 ? lossPct.toFixed(1) : '0' }),
  ];
  return facts.filter(Boolean).join(' · ') || t('badge.waiting');
}

export class StatsHud {
  #getPrefs;
  #getPanels;
  #getTransfer;
  #getSession;
  #rememberRtcStats;
  #timer = null;
  #meter = new StreamMeter();
  /** The picture's QP, size and stalls, read against the previous record. */
  #picture = new PictureMeter();
  #congestion = createCongestionDetector();
  #quiet = createQuietWatch();
  #work = createWorkWatch();
  /** Presented frames of the picture, counted only while the badge shows. */
  #pace = watchFramePace(byId('remote-video'));
  #userActive;
  /** When the last sample was taken (performance.now()). */
  #sampledAt = -Infinity;
  /** The session the congestion detector has been watching. */
  #watched = null;
  /**
   * The host-reported network path, the note of a lowered capture size, the QP the host read
   * from its encoded frames, the session they are for and when they were asked for.
   */
  #path = { value: '', captureNote: '', qp: null, session: null, askedAt: 0 };

  constructor({ getPrefs, getPanels, getTransfer, getSession, rememberRtcStats, userActive }) {
    this.#getPrefs = getPrefs;
    this.#getPanels = getPanels;
    this.#getTransfer = getTransfer;
    this.#getSession = getSession;
    this.#rememberRtcStats = rememberRtcStats;
    this.#userActive = userActive;
  }

  /** Starts congestion detection over for the current session. */
  restartCongestionWatch = () => this.#watchCongestionOf(this.#getSession() || null);

  #watchCongestionOf(session) {
    this.#congestion.reset();
    this.#quiet.reset();
    this.#work.reset();
    tellShellWorking(false);
    this.#watched = session;
  }

  /** Restarts sampling; shows or hides the badge from the preferences. */
  refresh = () => {
    clearInterval(this.#timer);
    this.#meter.forget();
    this.#picture.forget();
    this.#pace.stop();
    const wanted = Boolean(this.#getPrefs()?.hud);
    byId('stats-badge').hidden = !wanted;
    if (wanted) {
      byId('stats-badge-text').textContent = t('badge.connecting');
      byId('stats-badge-dot').className = 'badge-lamp';
    }
    if (!pageIsVisible()) return;
    if (wanted) this.#pace.start();
    this.#sample();
    this.#timer = setInterval(() => this.#sample(), SAMPLE_EVERY_MS);
  };

  /** Stops sampling while the page is hidden and restarts it when it shows again. */
  pauseWhileHidden() {
    onShellTick(() => {
      if (!onScreen()) this.#sample();
    });
    document.addEventListener('visibilitychange', () => {
      this.#quiet.noteVisibility();
      if (pageIsVisible()) {
        if (this.#getPrefs()) this.refresh();
        return;
      }
      clearInterval(this.#timer);
      this.#timer = null;
      this.#pace.stop();
    });
  }

  async #sample() {
    if (!pageIsVisible()) return;
    const now = performance.now();
    if (now - this.#sampledAt < SAMPLE_MIN_GAP_MS) return;
    this.#sampledAt = now;
    const session = this.#getSession();
    if (!session) {
      this.#showIdle();
      return;
    }
    if (session !== this.#watched) this.#watchCongestionOf(session);
    if (BROKEN_STATES.includes(session.pc.connectionState)) {
      handleMarks.quality('err');
      this.#watchCongestionOf(null);
      return;
    }
    this.#refreshPath(session);
    try {
      const report = await session.pc.getStats();
      if (session !== this.#getSession()) return;
      this.#rememberRtcStats?.(report, session.pc);
      const reading = this.#meter.read(report, session);
      if (!reading) return;
      handleMarks.quality(gradeLink(reading, HANDLE_LIMITS));
      if (reading.compared && session.pc.connectionState === 'connected') {
        this.#checkCongestion(reading);
        this.#checkQuiet(reading);
      }
      if (!this.#getPrefs()?.hud) return;
      const pace = this.#pace.read();
      // While the Android app draws the picture, the page's frame callbacks no longer describe
      // what is on the screen: the app's own figures take their place.
      const native = nativeVideoLine();
      const lines = [
        badgeLine(reading, this.#path.value),
        this.#pictureLine(report, session, reading.codec, Boolean(native)),
        native || (pace?.shown > 0 && paceLine(pace, reading)),
      ];
      byId('stats-badge-text').textContent = lines.filter(Boolean).join('\n');
      byId('stats-badge-dot').className = `badge-lamp ${gradeLink(reading, BADGE_LIMITS)}`;
    } catch {
      // Stats can fail while reconnecting; the next tick tries again.
    }
  }

  // QP, the stream's size against the size it is shown at, and stalls. In the Android app's
  // native video the browser keeps decoding the same stream, so its QP and sizes still hold,
  // but the picture on screen is the app's: stalls read from the browser's decoder are left out.
  #pictureLine(report, session, codec, native) {
    let video = null;
    for (const entry of report.values()) {
      if (entry.type === 'inbound-rtp' && entry.kind === 'video') video = entry;
    }
    const reading = this.#picture.read(video, session);
    if (!reading) return '';
    const element = byId('remote-video');
    const width = reading.width || element?.videoWidth;
    const height = reading.height || element?.videoHeight;
    const stalls = native ? { stalls: null, stallSeconds: null } : {};
    const shown = shownScaleOf(element, width, height);
    const line = pictureBadgeLine({ ...reading, width, height, ...stalls }, codec, shown, this.#path.qp);
    return [line, this.#path.captureNote].filter(Boolean).join(' · ');
  }

  #showIdle() {
    handleMarks.quality('ok');
    handleMarks.route('');
    this.#path.value = '';
    this.#path.captureNote = '';
    this.#path.qp = null;
    this.#path.session = null;
    if (this.#watched !== null) this.#watchCongestionOf(null);
  }

  // Asks the host, now and then, whether the stream runs direct or through a relay.
  #refreshPath(session) {
    if (!session.id) return;
    const path = this.#path;
    const now = Date.now();
    if (path.session === session && now - path.askedAt < PATH_MAX_AGE_MS) return;
    path.session = session;
    path.askedAt = now;
    hostRequest(`/api/sessions/${encodeURIComponent(session.id)}/stats`)
      .then((record) => {
        if (this.#getSession() !== session) return;
        path.value = record.networkPath || '';
        path.captureNote = captureBadgeNote(record);
        path.qp = hostQp(record);
        handleMarks.route(path.value);
      })
      .catch(() => {});
  }

  // A picture that kept changing by itself and then went still: the job is probably done.
  #checkQuiet({ frames, bytes, keyAsks }) {
    const userActive = Boolean(this.#userActive?.());
    tellShellWorking(this.#work.sample({ frames, bytes, keyAsks, userActive }));
    if (this.#getPrefs()?.doneAlert === false) {
      this.#quiet.reset();
      return;
    }
    const visible = onScreen();
    const verdict = this.#quiet.sample({ frames, bytes, keyAsks, userActive, visible, at: performance.now() });
    const inShell = inNativeShell();
    const alert = alertFor(verdict, { inShell, visible });
    if (verdict.event && inShell) {
      const { event, busy, ranSeconds, quietSeconds, seen } = verdict;
      tellShellJobWatch({ event, busy, ranSeconds, quietSeconds, seen, visible, alert });
    }
    if (alert === 'notify') {
      notifyJobDone(t('notice.jobDone'), {
        busySeconds: verdict.busy,
        ranSeconds: verdict.ranSeconds,
        quietSeconds: verdict.quietSeconds,
      });
      return;
    }
    if (alert !== 'toast') return;
    // The app's user is looking at the page: a toast is enough there.
    if (!inShell) {
      try {
        navigator.vibrate?.(DONE_BUZZ_MS);
      } catch {}
    }
    const transfer = this.#getTransfer?.();
    if (transfer && !transfer.hasActionToast?.()) transfer.showToast(t('notice.jobDone'), DONE_TOAST_MS);
  }

  // A link that stays congested gets one suggestion: Data Saver, or a look at the relay.
  #checkCongestion({ rttMs, lossPct, packets, framesDropped }) {
    const prefs = this.#getPrefs();
    const transfer = this.#getTransfer?.();
    const verdict = this.#congestion.sample({
      rttMs,
      lossPct,
      pktsDelta: packets,
      framesDroppedDelta: framesDropped,
      canTrigger: Boolean(prefs && transfer && !transfer.hasActionToast?.()),
    });
    if (!verdict.trigger) return;
    if (prefs.dataSaver) {
      transfer.showToast(t('link.slowViaRelay'), { autoHideMs: 10000 });
      return;
    }
    transfer.showToast(t('link.slow'), {
      actionLabel: t('stream.saver'),
      onAction: () => {
        this.#getPanels()?.setDataSaver?.(true);
        transfer.hideToast?.();
      },
      autoHideMs: 12000,
    });
  }
}
