// The WebRTC session with the host: offer/answer through /api/offer, teardown, automatic
// reconnection, first-picture recovery, foreground recovery and tab hand-over.
//
// A session moves through these stages; every arrow that leaves the picture also ends in
// "retired" (peer connection closed, host told with DELETE /api/sessions/<id>):
//
//   connect() -> offering -> answered -> connected -> showing
//     connected | showing --'disconnected' for the grace period, or 'failed'--> reconnect loop
//     connected --no picture--> StartupWatch (keyframe, reconnect, H.264 fallback, give up)
//     any --stop() | leavePage() | another tab's claim | host switched direction--> retired
//
// `epoch` counts connection attempts and teardowns: asynchronous steps of connect() compare
// it with the value they started with and stop quietly once it has moved on.
import { attachNativeVideo, detachNativeVideo, nativeVideoPossible, tapModeForNewLink } from '../app/native-video.js';
import { colourChoice } from '../app/preferences.js';
import { byId } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { hostUpdate } from '../ui/host-update.js';
import { createControlRouter } from './host-messages.js';
import { Link } from './link.js';
import { applyTunedOffer, offerBody, orderReceiverCodecs, settleCodec, streamPicture } from './local-offer.js';
import { Playback } from './playback.js';
import { ReconnectLoop } from './reconnect-loop.js';
import { colourNeedsHevc, effectiveColour, probeColours } from './colour-format.js';
import { createStallRecovery, DecodeWatch } from './decode-watch.js';
import { countDecodedFrames, readVideoInbound, sampleRtcStats } from './rtc-stats.js';
import { live } from './session-store.js';
import { StartupLedger, StartupWatch } from './startup-watch.js';
import { createTabClaims } from './tab-claims.js';

/** When a picture is already shown, the connecting notice waits this long. */
const NOTICE_DELAY_MS = 1500;
/** Back in the foreground, a stream that decodes nothing new within this window is reconnected. */
const FOREGROUND_CHECK_MS = 1200;

const LOST_STATES = new Set(['disconnected', 'failed', 'closed']);
const RECEIVE_ONLY = { direction: 'recvonly' };
const inForeground = () => document.visibilityState === 'visible';

/**
 * Creates the session controller. The live session is kept in live.session.
 * onDisplayChange(session) returns the handler for 'display-configuration-changed' and
 * onWindowChange(session) the one for the host's 'window' messages. getWindowFields() gives
 * the offer fields of the shared window; the host's answer about it goes to
 * onWindowAnswer(windowId, window), and onWindowGone(windowId) runs when the host no longer
 * has the window that was asked for. onDecoderBehind(session) runs when this device's decoder
 * falls behind for several seconds. onSessionStart(sessionId) runs once the host has named a
 * new session.
 */
export function createSessionController({
  touchUi,
  getHost,
  getDisplay,
  getPrefs,
  refreshSound,
  scheduleHide,
  onFirstFrame,
  onDisplayChange,
  onWindowChange,
  getWindowFields,
  onWindowAnswer,
  onWindowGone,
  onDecoderBehind = () => {},
  onSessionStart = () => {},
  getInput,
  getTransfer,
  overlay,
}) {
  const video = byId('remote-video');
  const stage = byId('remote-stage');
  const popover = byId('popover');
  const soundButton = byId('sound-button');
  const startup = new StartupLedger();
  let epoch = 0;
  let noticeTimer;
  let foregroundTimer = null;
  /** Set when the session ended for a reason that a retry would not cure. */
  let paused = false;

  const mayReconnect = () => !hostUpdate.updating && !paused && Boolean(getDisplay());

  const retries = new ReconnectLoop({
    mayRun: mayReconnect,
    attempt: () => connect(),
    announce() {
      const name = getHost()?.name;
      overlay.showConnection(name ? t('start.connectingTo', { name }) : t('start.connecting'), false);
    },
    exhausted(reason) {
      overlay.showConnection(t('start.lost'), true, {
        context: 'Web Viewer reconnect',
        error: reason || 'Auto-reconnect exhausted',
      });
    },
  });

  function reconnectNow() {
    retries.cancel(true);
    connect();
  }

  // Ends reconnecting for good and shows why.
  function park(show) {
    paused = true;
    retries.cancel(true);
    show();
  }

  // ---- Teardown -------------------------------------------------------------------------

  // Closes a link and tells the host (with keepalive when the page is going away).
  function retire(link, keepalive = false) {
    if (!link) return;
    detachNativeVideo(link);
    link.playout.stop();
    link.decodeWatch?.stop();
    link.watch?.disarm();
    link.sendInput.cancelPending?.();
    if (link.current) getInput().releaseAll({ cancelPaste: true });
    link.pc.close();
    if (!link.id) return;
    fetch(`/api/sessions/${encodeURIComponent(link.id)}`, { method: 'DELETE', keepalive }).catch(() => {});
  }

  function retireLive(keepalive = false) {
    retire(live.session, keepalive);
    live.session = null;
    overlay.resetRemoteCursor();
  }

  function blankPicture() {
    video.srcObject = null;
    soundButton.disabled = true;
  }

  function stop() {
    overlay.clearSlowConnect();
    retries.cancel(true);
    startup.clearFailures();
    epoch += 1;
    clearTimeout(noticeTimer);
    retireLive();
    blankPicture();
  }

  function leavePage() {
    epoch += 1;
    retireLive(true);
  }

  // Another tab took this display: stop here without reconnecting.
  const tabs = createTabClaims((displayId) => {
    const display = getDisplay();
    if (!live.session || !display || display.id !== displayId) return;
    park(() => {
      epoch += 1;
      retireLive();
      blankPicture();
      overlay.showConnection(t('start.otherTab'), true);
    });
  });

  // The host now controls this device instead. It has already dropped the session, so the
  // link closes without a DELETE and without sending key releases.
  function yieldToHost(link) {
    if (!link.current) return;
    park(() => {
      link.watch.disarm();
      link.decodeWatch.stop();
      startup.clearFailures();
      epoch += 1;
      live.session = null;
      detachNativeVideo(link);
      link.sendInput.cancelPending?.();
      getInput().releaseAll({ cancelPaste: true });
      link.pc.close();
      video.srcObject = null;
      overlay.resetRemoteCursor();
      overlay.showConnection(t('start.handedOver'), true);
    });
  }

  // ---- A new link and its events --------------------------------------------------------

  function openLink(prefs) {
    if (!window.RTCPeerConnection) throw new Error(t('start.noWebRtc'));
    const link = new Link(prefs.audio, tapModeForNewLink());
    const { pc, stream } = link;
    live.session = link;
    overlay.startSlowConnectHints(link);

    link.control.onmessage = createControlRouter({
      isCurrent: () => link.current,
      stage,
      overlay,
      getTransfer,
      onSwitched: () => yieldToHost(link),
      onDisplaysChanged: onDisplayChange(link),
      onEncoderFailed() {
        if (!link.current) return;
        startup.hostEncoderFailed();
        retries.cancel(false);
        const transfer = getTransfer?.();
        if (transfer && !transfer.hasActionToast?.()) transfer.showToast(t('link.nowH264'), 6000);
        connect();
      },
      onScreenSharing: (state) => followScreenSharing(link, state),
      onWindow: onWindowChange(link),
    });
    link.playback = new Playback(video, stream, {
      isCurrent: () => link.current,
      wantsAudio: () => getPrefs()?.audio,
      onMuteChange: refreshSound,
    });
    link.watch = new StartupWatch(link, video, startup, {
      isPaused: () => paused || link.awaitingApproval,
      hostCodecList: () => (Array.isArray(getHost()?.codecs) ? getHost().codecs : []),
      codecChoice: () => getPrefs()?.codec,
      colourInForce: () => link.colour,
      onColourStall() {
        retries.cancel(false);
        const transfer = getTransfer?.();
        if (transfer && !transfer.hasActionToast?.()) transfer.showToast(t('link.nowStandardColour'), 6000);
        connect();
      },
      onHevcStall() {
        retries.cancel(false);
        const transfer = getTransfer?.();
        if (transfer && !transfer.hasActionToast?.()) transfer.showToast(t('link.nowH264'), 6000);
        connect();
      },
      onRetry() {
        retries.cancel(false);
        connect();
      },
      onGiveUp(h264Offered) {
        stop();
        overlay.showConnection(t('start.lost'), true, {
          context: 'WebRTC video stream',
          error: 'No video frames decoded after recovery retries',
        });
        const now = getPrefs();
        const lighterOption = now && h264Offered && (now.codec !== 'H264' || !now.dataSaver);
        if (lighterOption) byId('h264-fallback-button').hidden = false;
      },
    });
    // ui/host-update.js re-arms the watch under this name once an update has finished.
    link.armFirstFrameWatchdog = () => link.watch.arm();
    link.decodeWatch = new DecodeWatch({
      read: () => readVideoInbound(pc),
      active: () =>
        link.current &&
        pc.connectionState === 'connected' &&
        inForeground() &&
        Boolean(link.watch.confirmed) &&
        !hostUpdate.updating &&
        !paused,
      fps: () => getPrefs()?.fps,
      askKeyframe: () => link.sendText('request-keyframe'),
      onStall: (sample) => recoverFromStall(link, sample),
      onBehind: () => {
        if (link.current) onDecoderBehind(link);
      },
    });

    video.onloadeddata = () => {
      if (!link.current || video.srcObject !== stream || !video.videoWidth) return;
      clearTimeout(noticeTimer);
      video.onloadeddata = null;
      link.watch.confirm();
    };
    pc.ontrack = ({ track, receiver }) => {
      // Tapped even when no longer current: the legacy tap must pipe every receiver.
      attachNativeVideo(link, receiver, track.kind, () => link.sendText('request-keyframe'));
      if (!link.current) return;
      stream.addTrack(track);
      if (track.kind !== 'video') return;
      link.playout.attach(receiver);
      video.srcObject = stream;
      link.playback.resume();
      track.onunmute = () => {
        if (link.current && video.paused) link.playback.resume();
      };
    };
    pc.oniceconnectionstatechange = () => {
      if (!link.current) return;
      live.iceState = pc.iceConnectionState || 'none';
      if (live.iceState === 'failed' || live.iceState === 'disconnected') sampleRtcStats(pc);
    };
    pc.onconnectionstatechange = () => {
      if (!link.current) return;
      live.connState = pc.connectionState || 'none';
      live.iceState = pc.iceConnectionState || live.iceState;
      onConnectionState[pc.connectionState]?.(link);
    };
    return link;
  }

  // Video kept arriving and nothing was decoded, even after a key frame: a new session for
  // the same display or window, with H.264 if HEVC was in use (the saved codec choice stays).
  // Once per page, so it never loops.
  const recoverFromStall = createStallRecovery({
    ledger: startup,
    isCurrent: (link) => link.current,
    notify: () => getTransfer?.()?.showToast(t('link.hevcStopped'), 6000),
    notifyColour: () => getTransfer?.()?.showToast(t('link.nowStandardColour'), 6000),
    reconnect() {
      retries.cancel(false);
      connect();
    },
  });

  function reportTrouble(link) {
    link.playout.stop();
    sampleRtcStats(link.pc);
  }

  const onConnectionState = {
    connected(link) {
      retries.cancel(true);
      if (!video.srcObject && link.stream.getVideoTracks().length > 0) video.srcObject = link.stream;
      link.playback.resume();
      link.watch.arm();
      link.decodeWatch.start();
      scheduleHide();
      link.playout.start();
    },
    // Often recovers by itself: reconnect only when it lasts through the grace period.
    disconnected(link) {
      reportTrouble(link);
      if (hostUpdate.updating) return;
      retries.afterGrace(() => {
        const recovered = !link.current || link.pc.connectionState !== 'disconnected';
        if (!hostUpdate.updating && !recovered) retries.request(t('start.lost'));
      });
    },
    failed(link) {
      reportTrouble(link);
      if (hostUpdate.updating || retries.request(t('start.lost'))) return;
      video.pause();
      video.srcObject = null;
      overlay.showConnection(t('start.lost'), true, {
        context: 'WebRTC session',
        error: `PeerConnection failed (ice=${link.pc.iceConnectionState || 'unknown'})`,
      });
    },
  };

  // ---- Connecting -----------------------------------------------------------------------

  function announceConnecting(host, keepPicture, attempt) {
    const showConnecting = () => overlay.showConnection(t('start.connectingTo', { name: host.name }));
    if (keepPicture) {
      noticeTimer = setTimeout(() => {
        if (attempt === epoch) showConnecting();
      }, NOTICE_DELAY_MS);
    } else if (hostUpdate.completedVersion) {
      overlay.showConnection(t('upgrade.restartTitle', { version: hostUpdate.completedVersion }));
      const detail = byId('connect-detail');
      detail.textContent = t('upgrade.restartNote');
      detail.hidden = false;
    } else {
      showConnecting();
    }
  }

  // The desktop asks at the computer before its screen is shared (Linux portal desktops):
  // say so instead of reconnecting while nobody has answered yet.
  function followScreenSharing(link, state) {
    if (!link.current) return;
    if (state === 'waiting') {
      if (link.watch?.confirmed) return;
      link.awaitingApproval = true;
      link.watch?.disarm();
      overlay.showConnection(t('start.approveOnHost'));
    } else if (state === 'ready') {
      if (!link.awaitingApproval) return;
      link.awaitingApproval = false;
      const name = getHost()?.name;
      overlay.showConnection(name ? t('start.connectingTo', { name }) : t('start.connecting'));
      link.watch?.arm();
    } else if (state === 'failed' || state === 'closed') {
      link.awaitingApproval = false;
      stop();
      overlay.showConnection(t(state === 'failed' ? 'start.sharingRefused' : 'start.sharingStopped'), true);
    }
  }

  // The colour format a new link asks for: the stored choice where this host, this browser,
  // the codec in use and the decoder that shows the picture all allow it (the Android app's
  // decoder is not told about colour formats), unless it already failed to decode here.
  async function colourForLink(host, prefs, codecChoice) {
    const choice = startup.colourFor(colourChoice(prefs));
    if (choice === 'standard') return choice;
    return effectiveColour({
      choice,
      host,
      decodable: await probeColours(),
      codecChoice: startup.avoidHevc && codecChoice === 'auto' ? 'H264' : codecChoice,
      nativeVideo: nativeVideoPossible(),
    });
  }

  // Adds the receive-only transceivers and sets the tuned local description. Resolves to
  // the codec decision (with its colour format) and the HEVC level the decoder confirmed.
  async function describeLocally(link, host, display, prefs) {
    const { pc } = link;
    const transceiver = pc.addTransceiver('video', RECEIVE_ONLY);
    const decoderCodecs = RTCRtpReceiver.getCapabilities?.('video')?.codecs || [];
    const picture = streamPicture(display);
    const choice = startup.codecFor(prefs.codec);
    let colour = await colourForLink(host, prefs, choice);
    // Without codec preferences the offer cannot single out the HEVC profile of the colour.
    const shapeable = decoderCodecs.length > 0 && Boolean(transceiver.setCodecPreferences);
    if (colourNeedsHevc(colour) && !shapeable) colour = 'standard';
    link.colour = colour;
    const codec = await settleCodec({
      choice,
      avoidHevc: startup.avoidHevc,
      hostCodecs: host.codecs,
      receiverCodecs: decoderCodecs,
      picture,
      fps: prefs.fps,
      colour,
    });
    if (shapeable) {
      transceiver.setCodecPreferences(orderReceiverCodecs(decoderCodecs, codec));
    }
    if (prefs.audio) pc.addTransceiver('audio', RECEIVE_ONLY);
    const { hevcLevel } = await applyTunedOffer(pc, picture, prefs.fps, codec.asked);
    return { codec, hevcLevel };
  }

  function connectFailed(failure, host, windowId) {
    retireLive();
    const { status } = failure;
    if (windowId && status === 404) {
      // The window is gone: the picker falls back to its display.
      onWindowGone(windowId);
    } else if (status === 401 || failure.authRequired) {
      park(() => overlay.showAuth());
    } else if (failure.code === 'reverse-control') {
      park(() => {
        overlay.showConnection(t('start.controlledBy', { name: host.name }), true);
        byId('reconnect-button').hidden = byId('add-virtual-button').hidden = true;
        byId('take-over-button').hidden = byId('keep-direction-button').hidden = false;
      });
    } else if (status && status >= 400 && status < 500) {
      park(() => overlay.showConnection(t('start.failed'), true, {
        context: 'WebRTC signaling',
        error: failure.message || `HTTP ${status}`,
      }));
    } else if (!retries.request(failure.message)) {
      overlay.showConnection(t('start.failed'), true, {
        context: 'WebRTC signaling',
        error: failure.message || String(failure),
      });
    }
  }

  /** Replaces the live session with a new one; `switchDirection` takes control back from the host. */
  async function connect(switchDirection = false) {
    paused = false;
    retries.cancel(false);
    epoch += 1;
    const attempt = epoch;
    const superseded = () => attempt !== epoch;
    const keepPicture = Boolean(video.srcObject && video.videoWidth > 0 && byId('connect-overlay').hidden);
    clearTimeout(noticeTimer);
    retireLive();
    live.rtcSummary = null;
    if (!keepPicture) video.srcObject = null;
    soundButton.disabled = true;
    const host = getHost();
    const display = getDisplay();
    const prefs = getPrefs();
    if (!display || !prefs) return;
    tabs.claim(display.id);
    announceConnecting(host, keepPicture, attempt);
    let asked = {};
    try {
      const link = openLink(prefs);
      const local = await describeLocally(link, host, display, prefs);
      // The host answer carries its private UDP candidate; no ICE servers are needed.
      if (superseded()) return;
      asked = getWindowFields();
      const answer = await hostRequest('/api/offer', 'POST', offerBody({
        sdp: link.pc.localDescription.sdp,
        display,
        prefs: { ...prefs, codec: startup.codecFor(prefs.codec) },
        codec: local.codec,
        avoidHevc: startup.avoidHevc,
        hevcLevel: local.hevcLevel,
        switchDirection,
        touchUi,
        windowFields: asked,
      }));
      link.id = answer.sessionID;
      if (superseded()) {
        // Retired before the host named the session: retire it again so the host hears of it.
        retire(link);
        return;
      }
      onWindowAnswer(asked.windowId, answer.window);
      onSessionStart(link.id);
      await link.pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
      if (superseded()) return;
      soundButton.disabled = false;
      link.playback.resume();
    } catch (failure) {
      if (!superseded()) connectFailed(failure, host, asked.windowId);
    }
  }

  // ---- Page-level events ----------------------------------------------------------------

  const onGesture = () => live.session?.playback?.unmuteOnGesture();
  stage.addEventListener('pointerdown', onGesture, { capture: true, passive: true });
  window.addEventListener('keydown', onGesture, { capture: true, passive: true });

  video.onplaying = () => {
    if (hostUpdate.updating) return;
    live.session?.watch?.confirmIfPainted();
    retries.cancel(true);
    const version = hostUpdate.completedVersion;
    if (version !== null) {
      getTransfer().showToast(t('upgrade.done', { version }), 5000);
      hostUpdate.completedVersion = null;
    }
    clearTimeout(noticeTimer);
    overlay.clearSlowConnect();
    byId('connect-overlay').hidden = true;
    refreshSound();
    if (!popover.open) stage.focus({ preventScroll: true });
    onFirstFrame();
  };

  // Mobile browsers may keep a frozen frame after a background stay: detaching and
  // re-attaching the stream on the next animation frame makes them paint again.
  function reattachStream(link) {
    const stream = video.srcObject;
    video.srcObject = null;
    requestAnimationFrame(() => {
      if (!link.current || !inForeground()) return;
      video.srcObject ||= stream;
      link.playback.nudge();
    });
  }

  // Reconnects when no new frame is decoded within the check window.
  async function expectFreshFrames(link) {
    clearTimeout(foregroundTimer);
    const before = await countDecodedFrames(link.pc);
    if (before === null || !link.current) return;
    foregroundTimer = setTimeout(async () => {
      if (!link.current || !inForeground() || hostUpdate.updating || paused) return;
      const after = await countDecodedFrames(link.pc);
      if (!link.current || !inForeground()) return;
      if (after !== null && after <= before) reconnectNow();
    }, FOREGROUND_CHECK_MS);
  }

  // Back in the foreground or online: reconnect a lost session, or restart playback.
  function regainConnection(event) {
    if (!inForeground() || !mayReconnect()) return;
    const link = live.session;
    const state = link?.pc?.connectionState;
    if (retries.owedWhenVisible || !link || LOST_STATES.has(state)) {
      reconnectNow();
      return;
    }
    if (state !== 'connected') return;
    link.watch.arm();
    if (!video.srcObject) return;
    if (event?.type !== 'visibilitychange') {
      if (video.paused) link.playback.nudge();
      return;
    }
    link.sendText('request-keyframe');
    if (touchUi) reattachStream(link);
    else if (video.paused) link.playback.nudge();
    expectFreshFrames(link);
  }
  document.addEventListener('visibilitychange', regainConnection);
  window.addEventListener('online', regainConnection);

  return {
    connect,
    stop,
    leavePage,
    claimDisplay: tabs.claim,
    cancelNotice: () => clearTimeout(noticeTimer),
    /** Keeps a session that ends from being reconnected, until the next connect(). */
    holdReconnects() {
      paused = true;
    },
    forgetStartupFailures: () => startup.clearFailures(),
    allowHevcAgain: () => startup.allowHevc(),
    allowColourAgain: () => startup.allowColour(),
  };
}
