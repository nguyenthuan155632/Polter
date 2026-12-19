// The live diagnostics list of the stream popover: what the host encoder, the browser decoder
// and the network path are doing, sampled once a second while the list is unfolded.
import { byId, copyText, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';
import { describeNetworkPath, isRelayPath } from '../network-path.js';
import {
  StallCount,
  captureDetailLine,
  colourDetailLine,
  hostQp,
  pictureDetailLine,
  pictureReading,
  priorityDetailLine,
  shownScaleOf,
} from '../picture-quality.js';

const SAMPLE_EVERY_MS = 1000;
const COPIED_LABEL_MS = 1800;

/** Field names of one end of the video pipeline in an RTC stats record. */
const PIPELINE_ENDS = {
  encoder: { impl: 'encoderImplementation', hw: 'powerEfficientEncoder', time: 'totalEncodeTime', frames: 'framesEncoded' },
  decoder: { impl: 'decoderImplementation', hw: 'powerEfficientDecoder', time: 'totalDecodeTime', frames: 'framesDecoded' },
};

const dotted = (...parts) => parts.filter(Boolean).join(' · ');

/**
 * One end of the pipeline in a line: implementation, a HW mark, frame size, frame rate and
 * the mean time spent per frame since the `earlier` record.
 */
export function pipelineLine(stats, end, earlier) {
  const f = PIPELINE_ENDS[end];
  const frames = stats[f.frames] - (earlier?.[f.frames] ?? 0);
  const seconds = stats[f.time] - (earlier?.[f.time] ?? 0);
  const size = stats.frameWidth && stats.frameHeight && `${stats.frameWidth} × ${stats.frameHeight}`;
  const rate = Number.isFinite(stats.framesPerSecond) && `${Math.round(stats.framesPerSecond)} fps`;
  const perFrame = frames > 0 && seconds >= 0 && `${((seconds * 1000) / frames).toFixed(1)} ms/f`;
  return dotted(stats[f.impl], stats[f.hw] === true && 'HW', size, rate, perFrame);
}

/**
 * The receiver's jitter buffer and key frames, from a video inbound-rtp report and the one
 * read before it: 'jb 3/20 ms · kf 4', the mean wait per frame since then over the wait it
 * aimed at, and the key frames decoded so far (key frames while the screen is still point at
 * stream timeouts). Parts the browser does not report are left out.
 */
export function bufferLine(video, earlier) {
  const emitted = video.jitterBufferEmittedCount - (earlier?.jitterBufferEmittedCount ?? 0);
  const perFrame = (field) => ((video[field] - (earlier?.[field] ?? 0)) * 1000) / emitted;
  const wait = perFrame('jitterBufferDelay');
  const target = perFrame('jitterBufferTargetDelay');
  return dotted(
    emitted > 0 && Number.isFinite(wait) && (Number.isFinite(target)
      ? `jb ${wait.toFixed(0)}/${target.toFixed(0)} ms`
      : `jb ${wait.toFixed(0)} ms`),
    Number.isFinite(video.keyFramesDecoded) && `kf ${video.keyFramesDecoded}`,
  );
}

export class MediaReadings {
  /** Earlier records and the latest network figures, all tied to `#session`. */
  #session;
  #hostStats = null;
  #videoStats = null;
  #stalls = new StallCount();
  #path = '';
  #rtt = '';
  #rate = '';
  #busy = false;
  #timer = null;

  /**
   * `fold` is the <details> element that holds the list; `codecMenu` the codec <select> whose
   * first option names the codec picked automatically. isShown() tells whether the popover
   * still shows this list.
   */
  constructor({ fold, codecMenu, getSession, getHost, getPrefs, isShown }) {
    Object.assign(this, { fold, codecMenu, getSession, getHost, getPrefs, isShown });
    this.list = make('dl', null, 'live-readings');
    const row = (label, waiting) => {
      const value = make('dd', waiting);
      this.list.append(make('dt', label), value);
      return value;
    };
    this.encoder = row('Host Encoder', 'Waiting for media…');
    this.decoder = row('Browser Decoder', 'Waiting for media…');
    this.picture = row(t('stream.picture'), 'Waiting for media…');
    this.capture = row(t('stream.capture'), '');
    this.#showCapture(null);
    this.priority = row(t('stream.priorityInForce'), '');
    this.#showPriority(null);
    this.colour = row(t('stream.colourFormat'), '');
    this.#showColour(null);
    this.network = row('Connection', 'Waiting for media…');
    this.relayRow = make('dd', null, 'relay-row');
    this.relayRow.hidden = true;
    this.relayRow.append(this.#relayButton());
    this.list.append(this.relayRow);
    fold.append(this.list);
    fold.ontoggle = () => {
      this.stop();
      if (!fold.open) return;
      this.sample();
      this.#timer = setInterval(() => this.sample(), SAMPLE_EVERY_MS);
    };
  }

  stop() {
    clearInterval(this.#timer);
  }

  // Copies a prompt that asks an AI assistant why the stream is relayed.
  #relayButton() {
    const button = make('button', t('stream.relayCopy'), 'relay-copy');
    button.type = 'button';
    let restore = null;
    button.onclick = async () => {
      await copyText(
        t('stream.relayPrompt', {
          path: describeNetworkPath(this.#path) || 'DERP',
          detail: this.#rtt ? ` (${this.#rtt})` : '',
          host: this.getHost().name || 'this host',
        }),
      );
      button.textContent = t('stream.relayCopied');
      clearTimeout(restore);
      restore = setTimeout(() => (button.textContent = t('stream.relayCopy')), COPIED_LABEL_MS);
    };
    return button;
  }

  #live(session) {
    return (
      session === this.getSession() &&
      document.visibilityState === 'visible' &&
      this.isShown() &&
      this.fold.open &&
      this.fold.isConnected
    );
  }

  // The host's capture size against its full size; the row is left out for hosts that do not
  // lower it (they report no step).
  #showCapture(stats) {
    const line = captureDetailLine(stats);
    this.capture.textContent = line;
    this.capture.hidden = !line;
    this.capture.previousElementSibling.hidden = !line;
  }

  // What the host encoder favours; the row is left out for hosts that do not report it.
  #showPriority(stats) {
    const line = priorityDetailLine(stats);
    this.priority.textContent = line;
    this.priority.hidden = !line;
    this.priority.previousElementSibling.hidden = !line;
  }

  // The colour format the host encodes in; the row is left out for hosts that do not report it.
  #showColour(stats) {
    const line = colourDetailLine(stats);
    this.colour.textContent = line;
    this.colour.hidden = !line;
    this.colour.previousElementSibling.hidden = !line;
  }

  #showNetwork() {
    this.network.textContent = dotted(describeNetworkPath(this.#path), this.#rtt, this.#rate) || 'Waiting for network…';
    this.relayRow.hidden = !isRelayPath(this.#path);
  }

  async #readHost(session) {
    const stats = await hostRequest(`/api/sessions/${encodeURIComponent(session.id)}/stats`);
    if (!this.#live(session)) return;
    this.encoder.textContent = pipelineLine(stats, 'encoder', this.#hostStats) || 'Waiting for encoder…';
    this.#showCapture(stats);
    this.#showPriority(stats);
    this.#showColour(stats);
    this.#path = stats.networkPath || '';
    this.#showNetwork();
    this.#hostStats = stats;
  }

  /** Reads the browser side; also names the automatic codec while the list is folded. */
  async readBrowser(session) {
    const report = await session.pc.getStats();
    if (session !== this.getSession() || !this.isShown() || !this.fold.isConnected) return;
    let video;
    for (const entry of report.values()) {
      if (entry.type === 'inbound-rtp' && entry.kind === 'video') {
        video = entry;
        break;
      }
    }
    if (!video) return;
    const codec = report.get(video.codecId)?.mimeType?.split('/')[1];
    if (codec && this.getPrefs()?.codec === 'auto') {
      this.codecMenu.options[0].text = t('stream.codecAutoNamed', { codec });
    }
    if (!this.fold.open) return;
    const earlier = this.#videoStats;
    const pair = report.get(report.get(video.transportId)?.selectedCandidatePairId);
    this.decoder.textContent = dotted(
      codec,
      pipelineLine(video, 'decoder', earlier),
      Number.isFinite(video.framesDropped) && `dropped ${video.framesDropped}`,
      bufferLine(video, earlier),
    );
    this.#showPicture(video, earlier, codec);
    const rtt = pair?.currentRoundTripTime;
    this.#rtt = Number.isFinite(rtt) ? `${Math.round(rtt * 1000)} ms RTT` : '';
    const seconds = earlier ? (video.timestamp - earlier.timestamp) / 1000 : 0;
    const bits = (video.bytesReceived - earlier?.bytesReceived) * 8;
    this.#rate = seconds > 0 && bits >= 0 ? `${(bits / 1e6 / seconds).toFixed(1)} Mbps` : '';
    this.#showNetwork();
    this.#videoStats = video;
  }

  // QP and its meaning (the browser's and the host's), the stream's size against the size it is
  // shown at, stalls, key frames and repair requests. While the Android app shows the picture,
  // stalls read from the browser's decoder do not describe the screen and are left out.
  #showPicture(video, earlier, codec) {
    const reading = pictureReading(video, earlier);
    this.#stalls.add(reading);
    const native = document.body?.classList?.contains('native-video');
    const stalls = native ? { stalls: null, stallSeconds: null } : this.#stalls.totals;
    const element = byId('remote-video');
    const width = reading.width || element?.videoWidth;
    const height = reading.height || element?.videoHeight;
    const shown = shownScaleOf(element, width, height);
    const line = pictureDetailLine({ ...reading, width, height, ...stalls }, codec, shown, hostQp(this.#hostStats));
    this.picture.textContent = line || 'Waiting for media…';
  }

  async sample() {
    const session = this.getSession();
    if (this.#busy || !session?.id || !this.#live(session)) return;
    if (session !== this.#session) {
      this.#session = session;
      this.#hostStats = this.#videoStats = null;
      this.#stalls = new StallCount();
      this.#path = this.#rtt = this.#rate = '';
      this.#showCapture(null);
      this.#showPriority(null);
      this.#showColour(null);
    }
    this.#busy = true;
    const [host, browser] = await Promise.allSettled([this.#readHost(session), this.readBrowser(session)]);
    if (this.#live(session)) {
      if (host.status === 'rejected') this.encoder.textContent = host.reason?.message || String(host.reason);
      if (browser.status === 'rejected') this.decoder.textContent = browser.reason?.message || String(browser.reason);
    }
    this.#busy = false;
  }
}
