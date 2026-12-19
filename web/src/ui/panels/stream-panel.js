// The stream popover: the quality mode, the stats badge switch, on touch screens how a finger
// steers, Ctrl+Alt+Del for Windows hosts, the codec menu with its live diagnostics, and
// Wake-on-LAN.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';
import { choiceRow, menuRow } from './fields.js';
import { MediaReadings } from './media-readings.js';
import { wakeSection } from './wake-list.js';

/** Codecs the host offers that this browser can also decode, in the host's order. */
function playableCodecs(offered, normalizeCodecName) {
  const decodable = window.RTCRtpReceiver?.getCapabilities?.('video')?.codecs;
  if (!decodable) return offered;
  const names = new Set(decodable.map((codec) => normalizeCodecName(codec.mimeType)));
  return offered.filter((codec) => names.has(normalizeCodecName(codec)));
}

export function mountStreamPanel(popover, deps) {
  const { getPrefs, getSession, getHost, save, refreshBadges, connect } = deps;
  const button = byId('stream-button');
  // Presses the matching mode button while the popover shows it.
  let showSaver = null;
  // Stream changes reach the session one after the other.
  let pending = Promise.resolve();

  // Sends new stream settings to the running session; a new session is the fallback.
  function retuneStream(settings) {
    const session = getSession();
    pending = pending.then(async () => {
      if (getSession() !== session) return;
      if (session?.id) {
        try {
          await hostRequest(`/api/sessions/${encodeURIComponent(session.id)}/stream`, 'POST', settings);
          return;
        } catch {
          // The session may be gone; reconnecting below applies the settings instead.
        }
      }
      if (session === getSession()) connect();
    });
  }

  function setDataSaver(enabled) {
    const prefs = getPrefs();
    if (!prefs) return;
    prefs.dataSaver = Boolean(enabled);
    const { fps, maxBitrateMbps } = deps.streamProfile(prefs);
    prefs.fps = fps;
    save();
    refreshBadges();
    showSaver?.(prefs.dataSaver);
    retuneStream({ fps, updateBitrate: true, maxBitrateMbps });
  }

  function chooseCodec(codec) {
    const prefs = getPrefs();
    if (prefs.codec === codec) return;
    prefs.codec = codec;
    deps.onCodecChange?.();
    save();
    refreshBadges();
    connect();
  }

  function setHud(choice) {
    const prefs = getPrefs();
    if (!prefs) return;
    prefs.hud = choice === 'on';
    save();
    deps.refreshHud();
  }

  // A touch choice: stored, then the on-screen controls follow it.
  function setTouch(name, value) {
    const prefs = getPrefs();
    if (!prefs) return;
    prefs[name] = value;
    save();
    deps.refreshTouchMode?.();
  }

  function touchRows(prefs) {
    const steer = choiceRow(
      t('stream.touch'),
      [['trackpad', t('stream.trackpad')], ['direct', t('stream.direct')]],
      prefs.touch === 'direct' ? 'direct' : 'trackpad',
      (choice) => setTouch('touch', choice),
    );
    return [steer.row];
  }

  function fill(body) {
    const prefs = getPrefs();
    const host = getHost();
    const mode = choiceRow(
      t('stream.mode'),
      [['auto', t('stream.max')], ['saver', t('stream.saver')]],
      prefs.dataSaver ? 'saver' : 'auto',
      (choice) => setDataSaver(choice === 'saver'),
    );
    showSaver = (saver) => mode.select(saver ? 'saver' : 'auto');
    const hud = choiceRow(
      t('stream.hud'),
      [['off', t('stream.off')], ['on', t('stream.on')]],
      prefs.hud ? 'on' : 'off',
      setHud,
    );
    body.append(mode.row, make('p', t('stream.modeNote'), 'sub'));
    if (!prefs.dataSaver && deps.getFpsCeiling?.() < Infinity) {
      body.append(make('p', t('stream.lowered', { fps: prefs.fps }), 'sub'));
    }
    body.append(hud.row);
    if (deps.touchUi) body.append(...touchRows(prefs));

    if (host?.platform === 'windows') {
      const cad = make('button', t('stream.sendCad'), 'pop-wide-button');
      cad.type = 'button';
      cad.onclick = () => {
        deps.input?.sendSecureAttention?.();
        popover.close();
      };
      body.append(cad);
    }

    const fold = make('details');
    fold.append(make('summary', t('stream.advanced')));
    const codecs = playableCodecs(host.codecs || [], deps.normalizeCodecName);
    const codec = menuRow(
      t('stream.codec'),
      [['auto', t('stream.codecAuto')], ...codecs.map((name) => [name, name])],
      prefs.codec,
      chooseCodec,
    );
    fold.append(codec.row);
    const readings = new MediaReadings({
      fold,
      codecMenu: codec.select,
      getSession,
      getHost,
      getPrefs,
      isShown: () => popover.isShowing(button),
    });
    body.append(fold);

    const wake = wakeSection(host?.wakeablePeers, { getHost, showToast: deps.showToast });
    if (wake) body.append(wake);

    popover.untilRetired(() => {
      readings.stop();
      showSaver = null;
    });
    const session = getSession();
    if (session) readings.readBrowser(session).catch((error) => (readings.decoder.textContent = error.message));
  }

  button.onclick = () => {
    if (popover.open(t('bar.stream'), button)) fill(popover.body);
  };

  return { setDataSaver };
}
