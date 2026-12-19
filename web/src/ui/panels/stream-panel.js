// The stream popover: the quality mode, sharp text or smooth motion, the stats badge switch,
// the alert for a finished job, hiding the host's screen where the host can, on touch screens
// how a finger steers, Ctrl+Alt+Del for Windows hosts, the codec and colour format menus with
// their live diagnostics, and Wake-on-LAN.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { nativeVideoPossible } from '../../app/native-video.js';
import { applyFrost, choosePriority, colourChoice, contentPriority } from '../../app/preferences.js';
import { t } from '../../i18n/translate.js';
import { colourOptions, knownColours, probeColours } from '../../transport/colour-format.js';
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

const COLOUR_TITLES = {
  standard: 'stream.colourStandard',
  full: 'stream.colourFull',
  '10bit': 'stream.colour10bit',
  '444': 'stream.colour444',
};

/**
 * [value, title] choices of the colour menu with `codec` as the codec choice, or null when
 * only Standard would be listed. The browser's decoders are as far as they are known yet.
 */
export function colourMenuChoices(host, codec, { decodable = knownColours(), nativeVideo = nativeVideoPossible() } = {}) {
  const names = colourOptions({ host, decodable, codecChoice: codec, nativeVideo });
  return names.length > 1 ? names.map((name) => [name, t(COLOUR_TITLES[name])]) : null;
}

export function mountStreamPanel(popover, deps) {
  const { getPrefs, getSession, getHost, save, refreshBadges, connect } = deps;
  // The decoders are asked once per page, early, so the menu is complete when first shown.
  probeColours().catch(() => {});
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
    deps.dataSaverChanged?.();
  }

  // Sharp text or smooth motion: the running session's encoder switches on its next frame.
  function setPriority(choice) {
    const settings = choosePriority(getPrefs(), choice);
    if (!settings) return;
    save();
    retuneStream(settings);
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

  // A colour format is chosen when the session starts: a new session applies it.
  function chooseColour(colour) {
    const prefs = getPrefs();
    if (!prefs || colourChoice(prefs) === colour) return;
    prefs.colour = colour;
    deps.onColourChange?.();
    save();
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

  // Hiding the host's screen: the choice shows again as it was when the host refused it.
  function privacyRow(prefs) {
    const row = choiceRow(
      t('stream.privacy'),
      [['off', t('stream.off')], ['on', t('stream.on')]],
      prefs.privacy === true ? 'on' : 'off',
      async (choice) => {
        const kept = await deps.privacy.choose(choice === 'on');
        if (!kept) row.select(getPrefs()?.privacy === true ? 'on' : 'off');
      },
    );
    return row;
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
    const priority = choiceRow(
      t('stream.priority'),
      [['text', t('stream.sharpText')], ['motion', t('stream.smoothMotion')]],
      contentPriority(prefs),
      setPriority,
    );
    body.append(priority.row, make('p', t('stream.priorityNote'), 'sub'));
    const doneAlert = choiceRow(
      t('stream.doneAlert'),
      [['off', t('stream.off')], ['on', t('stream.on')]],
      prefs.doneAlert === false ? 'off' : 'on',
      (choice) => {
        getPrefs().doneAlert = choice === 'on';
        save();
      },
    );
    body.append(hud.row, doneAlert.row);
    if (deps.privacy?.offered()) body.append(privacyRow(prefs).row);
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
    const colours = colourMenuChoices(host, prefs.codec);
    if (colours) {
      const chosen = colourChoice(prefs);
      const colour = menuRow(
        t('stream.colour'),
        colours,
        colours.some(([name]) => name === chosen) ? chosen : 'standard',
        chooseColour,
      );
      fold.append(colour.row, make('p', t('stream.colourNote'), 'sub'));
    }
    // Blur over a moving picture is redrawn with every frame; turning it off tells its cost.
    // Not offered where the Android app draws the picture itself: the page has nothing to blur.
    const frost = nativeVideoPossible() ? null : choiceRow(
      t('stream.frost'),
      [['off', t('stream.off')], ['on', t('stream.on')]],
      prefs.frost === false ? 'off' : 'on',
      (choice) => {
        getPrefs().frost = choice === 'on';
        save();
        applyFrost(getPrefs());
      },
    );
    if (frost) fold.append(frost.row);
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
