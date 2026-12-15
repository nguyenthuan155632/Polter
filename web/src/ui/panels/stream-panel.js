// The stream popover: Auto / Data Saver, the stats badge switch, Ctrl+Alt+Del for Windows
// hosts, the codec choice with live encoder/decoder/network readings, and Wake-on-LAN.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';
import { describeNetworkPath } from '../network-path.js';
import { segmentedField, selectField } from './fields.js';

const RELAY_COPIED_MS = 1800;

const joinParts = (...values) => values.filter(Boolean).join(' · ');

// 'just now', 'N min ago', 'N h ago' or 'N d ago' for an ISO time; '' when unknown or before 2000.
function lastSeenText(raw) {
  if (!raw || typeof raw !== 'string') return '';
  const time = Date.parse(raw);
  if (!Number.isFinite(time) || new Date(time).getUTCFullYear() < 2000) return '';
  const elapsed = Math.max(0, Math.floor((Date.now() - time) / 1000));
  if (elapsed < 60) return t('time.justNow');
  if (elapsed < 3600) return t('time.minAgo', { n: Math.floor(elapsed / 60) });
  if (elapsed < 86400) return t('time.hourAgo', { n: Math.floor(elapsed / 3600) });
  return t('time.dayAgo', { n: Math.floor(elapsed / 86400) });
}

// Implementation, HW flag, frame size, fps and average time per frame since `previous`.
function mediaReadout(record, implementation, efficient, timeKey, frameKey, previous) {
  const count = record[frameKey] - (previous?.[frameKey] ?? 0);
  const seconds = record[timeKey] - (previous?.[timeKey] ?? 0);
  return joinParts(
    record[implementation],
    record[efficient] === true && 'HW',
    record.frameWidth && record.frameHeight && record.frameWidth + ' × ' + record.frameHeight,
    Number.isFinite(record.framesPerSecond) && Math.round(record.framesPerSecond) + ' fps',
    count > 0 && seconds >= 0 && `${((seconds * 1000) / count).toFixed(1)} ms/f`,
  );
}

export function attachStreamPanel({
  popover,
  input,
  getHost,
  getPrefs,
  getSession,
  save,
  streamProfile,
  normalizeCodecName,
  connect,
  refreshBadges,
  refreshHud,
  onCodecChange,
  showToast,
}) {
  const { panel, content, slots } = popover;
  let streamUpdates = Promise.resolve();

  // Changes a preference that needs a new session.
  function setPreference(key, value) {
    const prefs = getPrefs();
    if (prefs[key] === value) return;
    prefs[key] = value;
    if (key === 'codec') onCodecChange?.();
    save();
    refreshBadges();
    connect();
  }

  // Applies stream settings to the running session in order; reconnects when that fails.
  function updateLiveStream(payload) {
    const session = getSession();
    streamUpdates = streamUpdates.then(async () => {
      if (getSession() !== session) return;
      await applyLiveStream(payload);
    });
  }

  async function applyLiveStream(payload) {
    const session = getSession();
    if (session?.id) {
      try {
        await hostRequest('/api/sessions/' + encodeURIComponent(session.id) + '/stream', 'POST', payload);
        return;
      } catch {
      }
    }
    if (session !== getSession()) return;
    connect();
  }

  function setDataSaver(enabled) {
    const prefs = getPrefs();
    if (!prefs) return;
    prefs.dataSaver = Boolean(enabled);
    const profile = streamProfile(prefs);
    prefs.fps = profile.fps;
    save();
    refreshBadges();
    slots.syncDataSaver?.(prefs.dataSaver);
    updateLiveStream({
      fps: profile.fps,
      updateBitrate: true,
      maxBitrateMbps: profile.maxBitrateMbps,
    });
  }

  byId('stream-button').onclick = () => {
    if (!popover.open(t('toolbar.stream'), byId('stream-button'))) return;
    const prefs = getPrefs();
    const modeRow = segmentedField(
      content,
      t('panel.streamMode'),
      [
        ['auto', t('panel.auto')],
        ['saver', t('panel.dataSaver')],
      ],
      prefs.dataSaver ? 'saver' : 'auto',
      (value) => setDataSaver(value === 'saver'),
    );
    const modeButtons = [...modeRow.querySelectorAll('.segmented button')];
    slots.syncDataSaver = (isSaver) => {
      if (modeButtons[0]) modeButtons[0].setAttribute('aria-pressed', String(!isSaver));
      if (modeButtons[1]) modeButtons[1].setAttribute('aria-pressed', String(Boolean(isSaver)));
    };
    content.append(make('p', t('panel.streamModeDesc'), 'sub'));
    segmentedField(
      content,
      t('panel.statsHud'),
      [
        ['off', t('panel.off')],
        ['on', t('panel.on')],
      ],
      prefs.hud ? 'on' : 'off',
      (value) => {
        const currentPrefs = getPrefs();
        if (!currentPrefs) return;
        currentPrefs.hud = value === 'on';
        save();
        refreshHud();
      },
    );
    if (getHost()?.platform === 'windows') {
      const sasButton = make('button', t('panel.sendCad'), 'popover-action');
      sasButton.type = 'button';
      sasButton.onclick = () => {
        input?.sendSecureAttention?.();
        popover.close();
      };
      content.append(sasButton);
    }
    const details = make('details');
    details.append(make('summary', t('panel.advanced')));
    const browserCodecs = window.RTCRtpReceiver?.getCapabilities?.('video')?.codecs;
    const supported = (getHost().codecs || []).filter(
      (codec) => !browserCodecs || browserCodecs.some((item) => normalizeCodecName(item.mimeType) === normalizeCodecName(codec)),
    );
    const codecRow = selectField(
      details,
      t('panel.codec'),
      [['auto', t('panel.automatic')], ...supported.map((codec) => [codec, codec])],
      prefs.codec,
      (value) => setPreference('codec', value),
    );
    const codecSelect = codecRow.querySelector('select');
    const readings = make('dl', null, 'readings');
    const reading = (label) => {
      const value = make('dd', 'Waiting for media…');
      readings.append(make('dt', label), value);
      return value;
    };
    const senderValue = reading('Host Encoder');
    const receiverValue = reading('Browser Decoder');
    const networkValue = reading('Connection');
    const relayHintRow = make('dd', null, 'relay-hint-row');
    relayHintRow.hidden = true;
    const relayHintButton = make('button', t('panel.relayFixAction'), 'relay-hint-button');
    relayHintButton.type = 'button';
    let relayCopiedTimer = null;
    relayHintButton.onclick = async () => {
      const path = describeNetworkPath(lastNetworkPath) || 'DERP';
      const detail = lastRttText ? ' (' + lastRttText + ')' : '';
      const host = getHost().name || 'this host';
      const prompt = t('panel.relayFixPrompt', { path, detail, host });
      try {
        await navigator.clipboard.writeText(prompt);
      } catch {
        const field = document.createElement('textarea');
        field.value = prompt;
        field.style.position = 'fixed';
        field.style.opacity = '0';
        document.body.append(field);
        field.select();
        document.execCommand('copy');
        field.remove();
      }
      relayHintButton.textContent = t('panel.relayFixCopied');
      clearTimeout(relayCopiedTimer);
      relayCopiedTimer = setTimeout(() => {
        relayHintButton.textContent = t('panel.relayFixAction');
      }, RELAY_COPIED_MS);
    };
    relayHintRow.append(relayHintButton);
    readings.append(relayHintRow);
    details.append(readings);
    content.append(details);
    const wakeablePeers = getHost()?.wakeablePeers;
    if (Array.isArray(wakeablePeers) && wakeablePeers.length > 0) {
      const wakeSection = make('div', null, 'wake-section');
      wakeSection.append(make('div', t('wol.section'), 'wake-title'));
      const wakeList = make('div', null, 'wake-list');
      for (const peer of wakeablePeers) {
        if (!peer?.mac) continue;
        const row = make('div', null, 'wake-row');
        const info = make('div', null, 'wake-info');
        const seen = lastSeenText(peer.lastSeen);
        const meta = seen ? `${t('wol.offline')} · ${seen}` : t('wol.offline');
        info.append(make('span', peer.name || peer.mac, 'wake-name'), make('span', meta, 'wake-meta'));
        const wakeButton = make('button', t('wol.wake'), 'wake-button');
        wakeButton.type = 'button';
        wakeButton.onclick = async () => {
          wakeButton.disabled = true;
          try {
            const payload = { mac: peer.mac };
            if (peer.broadcast) payload.broadcast = peer.broadcast;
            const result = await hostRequest('/api/wake', 'POST', payload);
            const via = result?.via || getHost()?.name || '';
            if (showToast) showToast(t('wol.sentVia', { host: via }), 4000);
          } catch (error) {
            if (showToast) showToast(error?.message || t('wol.failed'), 5000);
          } finally {
            wakeButton.disabled = false;
          }
        };
        row.append(info, wakeButton);
        wakeList.append(row);
      }
      if (wakeList.childElementCount > 0) {
        wakeSection.append(wakeList);
        content.append(wakeSection);
      }
    }
    let previousSession;
    let previousSender;
    let previousReceiver;
    let sampling;
    let lastNetworkPath = '';
    let lastRttText = '';
    let lastMbpsText = '';
    const renderNetwork = () => {
      networkValue.textContent = joinParts(describeNetworkPath(lastNetworkPath), lastRttText, lastMbpsText) || 'Waiting for network…';
      relayHintRow.hidden = !lastNetworkPath.startsWith('relay:');
    };
    const isVisible = (session) =>
      document.visibilityState === 'visible' &&
      session === getSession() &&
      panel.open &&
      details.open &&
      details.isConnected;

    async function readSender(session) {
      const record = await hostRequest('/api/sessions/' + encodeURIComponent(session.id) + '/stats');
      if (!isVisible(session)) return;
      senderValue.textContent =
        mediaReadout(
          record,
          'encoderImplementation',
          'powerEfficientEncoder',
          'totalEncodeTime',
          'framesEncoded',
          previousSender,
        ) || 'Waiting for encoder…';
      lastNetworkPath = record.networkPath || '';
      renderNetwork();
      previousSender = record;
    }

    async function readReceiver(session) {
      const report = await session.pc.getStats();
      if (session !== getSession() || !panel.open || !details.isConnected) return;
      const inbound = [...report.values()].find(
        (entry) => entry.type === 'inbound-rtp' && entry.kind === 'video',
      );
      if (!inbound) return;
      const codec = report.get(inbound.codecId)?.mimeType?.split('/')[1];
      if (codec && getPrefs()?.codec === 'auto') {
        codecSelect.options[0].text = t('panel.automaticCodec', { codec });
      }
      if (!details.open) return;
      const pair = report.get(report.get(inbound.transportId)?.selectedCandidatePairId);
      const seconds = previousReceiver ? (inbound.timestamp - previousReceiver.timestamp) / 1000 : 0;
      const bits = (inbound.bytesReceived - previousReceiver?.bytesReceived) * 8;
      receiverValue.textContent = joinParts(
        codec,
        mediaReadout(
          inbound,
          'decoderImplementation',
          'powerEfficientDecoder',
          'totalDecodeTime',
          'framesDecoded',
          previousReceiver,
        ),
        Number.isFinite(inbound.framesDropped) && `dropped ${inbound.framesDropped}`,
      );
      lastRttText = Number.isFinite(pair?.currentRoundTripTime)
        ? `${Math.round(pair.currentRoundTripTime * 1000)} ms RTT`
        : '';
      lastMbpsText = seconds > 0 && bits >= 0 ? (bits / 1e6 / seconds).toFixed(1) + ' Mbps' : '';
      renderNetwork();
      previousReceiver = inbound;
    }

    async function sample() {
      const session = getSession();
      if (sampling || !session?.id || !isVisible(session)) return;
      if (session !== previousSession) {
        previousSession = session;
        previousReceiver = previousSender = null;
        lastNetworkPath = lastRttText = lastMbpsText = '';
      }
      sampling = true;
      const results = await Promise.allSettled([readSender(session), readReceiver(session)]);
      if (isVisible(session)) {
        for (const [index, result] of results.entries()) {
          if (result.status === 'rejected') {
            [senderValue, receiverValue][index].textContent = result.reason?.message || String(result.reason);
          }
        }
      }
      sampling = false;
    }

    details.ontoggle = () => {
      clearInterval(slots.statTimer);
      if (!details.open) return;
      sample();
      slots.statTimer = setInterval(sample, 1000);
    };
    const session = getSession();
    if (session) readReceiver(session).catch((error) => (receiverValue.textContent = error.message));
  };

  return { setDataSaver };
}
