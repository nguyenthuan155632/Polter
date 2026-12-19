// How sharp the incoming picture is: the encoder's quantizer (QP) per frame, the bitrate, the
// stream's size against the size it is shown at in device pixels, and stalls. Read from the
// video inbound-rtp record of getStats(); browsers leave several fields out (Firefox and
// Safari more than Chromium, and a stream may not report QP at all), so every figure is null
// when it cannot be read and is then left out of the lines. Where the browser gives no QP,
// the QP the host read from its own encoded frames stands in (`encodeQp` of the host stats).
//
// Stalls are not the browser's freezes: freezeCount counts every gap much longer than the
// mean frame interval, and a remote desktop sends frames only when the screen changes, so a
// still screen counts as frozen. A stall here is a stretch of samples in which the link was
// failing the picture: the viewer asked for a key frame (its picture broke), or video data
// arrived and packets were lost or asked for again, yet no frame came out of the decoder. A
// still screen sends nothing and a healthy link loses nothing, so neither can count as one.
import { t } from '../i18n/translate.js';
import { deviceScale, scaleLabel } from '../display/pixel-scale.js';

/** QP grades of H.264 and H.265, whose QP runs 0..51 (lower is sharper): highest QP of each. */
const QP_GRADES = [
  ['sharp', 22],
  ['good', 28],
  ['soft', 35],
];
const QP_CODECS = /^(h264|h265|hevc)$/i;
/** Phrase of each grade. */
const GRADE_PHRASES = { sharp: 'badge.qpSharp', good: 'badge.qpGood', soft: 'badge.qpSoft', blocky: 'badge.qpBlocky' };
export const QP_MAX = 51;
/** Records further apart than this (a hidden page, a folded list) are not read for stalls. */
const STALL_GAP_MAX_S = 5;

const finite = (value) => (Number.isFinite(value) ? value : null);

/** Growth of counter `field` from `earlier` to `now`, or null when either lacks it or it fell. */
function growth(now, earlier, field) {
  const after = finite(now?.[field]);
  const before = finite(earlier?.[field]);
  return after !== null && before !== null && after >= before ? after - before : null;
}

/** The codec name of a MIME type or name: 'video/H264' -> 'H264'. */
export const codecName = (mime) => String(mime || '').replace(/^video\//i, '').toUpperCase();

/**
 * Whether the picture stalled between inbound video records `earlier` and `now` (see the top of
 * the file): true when a key frame was asked for, or when video data arrived with packets lost
 * or asked for again and no frame was decoded; null when the records cannot tell.
 */
export function stalledBetween(now, earlier) {
  const bytes = growth(now, earlier, 'bytesReceived');
  const decoded = growth(now, earlier, 'framesDecoded');
  const plis = growth(now, earlier, 'pliCount');
  const lost = growth(now, earlier, 'packetsLost');
  const nacks = growth(now, earlier, 'nackCount');
  if (bytes === null || decoded === null || (plis === null && lost === null && nacks === null)) return null;
  if (plis > 0) return true;
  return bytes > 0 && decoded === 0 && (lost > 0 || nacks > 0);
}

/**
 * Readings of a video inbound-rtp record `now` against the record `earlier` of the same stream
 * (null on the first read): { qp, mbps, width, height, jitterMs, stalled, seconds,
 * keyFramesPerSecond, nacks, plis }.
 * - qp: mean QP per decoded frame since `earlier` (qpSum over framesDecoded).
 * - mbps: received video bitrate since `earlier`.
 * - jitterMs: mean wait of a frame in the jitter buffer since `earlier`.
 * - keyFramesPerSecond: key frames decoded per second since `earlier`.
 * - stalled: whether the picture stalled since `earlier` (stalledBetween); null on the first
 *   read and when the records lie too far apart to tell when it happened.
 * - seconds: the time since `earlier` (0 on the first read).
 * - width, height, nacks, plis: as reported now (totals).
 */
export function pictureReading(now, earlier) {
  if (!now) return null;
  const seconds = earlier && now.timestamp > earlier.timestamp ? (now.timestamp - earlier.timestamp) / 1000 : 0;
  const decoded = growth(now, earlier, 'framesDecoded');
  const qpSum = growth(now, earlier, 'qpSum');
  const bytes = growth(now, earlier, 'bytesReceived');
  const emitted = growth(now, earlier, 'jitterBufferEmittedCount');
  const waited = growth(now, earlier, 'jitterBufferDelay');
  const keyFrames = growth(now, earlier, 'keyFramesDecoded');
  const width = finite(now.frameWidth);
  const height = finite(now.frameHeight);
  return {
    qp: decoded > 0 && qpSum !== null ? qpSum / decoded : null,
    mbps: seconds > 0 && bytes !== null ? (bytes * 8) / (seconds * 1e6) : null,
    width: width > 0 ? width : null,
    height: height > 0 ? height : null,
    jitterMs: emitted > 0 && waited !== null ? (waited * 1000) / emitted : null,
    stalled: seconds > 0 && seconds <= STALL_GAP_MAX_S ? stalledBetween(now, earlier) : null,
    seconds,
    keyFramesPerSecond: seconds > 0 && keyFrames !== null ? keyFrames / seconds : null,
    nacks: finite(now.nackCount),
    plis: finite(now.pliCount),
  };
}

/**
 * The QP the host read from its encoded frames, from a host stats record: { last, mean } (the
 * QP of the last frame sent, the picture on screen, and the mean over recent frames), or null
 * when the host does not report it.
 */
export function hostQp(stats) {
  const last = stats?.encodeQp;
  if (!Number.isFinite(last)) return null;
  const mean = Number.isFinite(stats.encodeQpMean) ? stats.encodeQpMean : null;
  return { last, mean };
}

/**
 * What a mean QP means for `codec`: 'sharp', 'good', 'soft' or 'blocky' for H.264 and H.265
 * (0..51, lower is sharper); null for other codecs, whose QP runs on other scales.
 */
export function qpGrade(qp, codec) {
  if (!Number.isFinite(qp) || !QP_CODECS.test(codecName(codec))) return null;
  return QP_GRADES.find(([, highest]) => qp <= highest)?.[0] ?? 'blocky';
}

/**
 * How the stream of `width` × `height` pixels is shown in a box of `cssWidth` × `cssHeight`
 * CSS pixels at `density`: { scale, shownWidth, shownHeight } (device pixels per stream pixel,
 * and the picture's size in device pixels), or null when a size is unknown.
 */
export function shownScale({ width, height, cssWidth, cssHeight, density }) {
  const scale = deviceScale({ streamWidth: width, streamHeight: height, cssWidth, cssHeight, density });
  if (scale === null) return null;
  return { scale, shownWidth: Math.round(width * scale), shownHeight: Math.round(height * scale) };
}

const sizeText = (width, height, gap = '×') => `${width}${gap}${height}`;

/**
 * The badge's picture line: 'QP 24 good · 2560×1440 → 0.75× · stalled 2×'. The browser's QP
 * comes first; without it, the host's QP of the last frame (`host`, see hostQp), marked as the
 * host's. Stalls (`reading.stalls`, see StallCount) show once there has been one. Parts that
 * cannot be read are left out; '' when nothing can.
 */
export function pictureBadgeLine(reading, codec, shown, host = null) {
  if (!reading) return '';
  const fromHost = reading.qp === null && host ? host.last : null;
  const value = reading.qp ?? fromHost;
  const grade = qpGrade(value, codec);
  const qp = value !== null && [
    `QP ${Math.round(value)}`,
    fromHost !== null && t('picture.qpHost'),
    grade && t(GRADE_PHRASES[grade]),
  ].filter(Boolean).join(' ');
  const size = reading.width && reading.height && sizeText(reading.width, reading.height);
  return [
    qp,
    size && (shown ? `${size} → ${scaleLabel(shown.scale)}` : size),
    reading.stalls > 0 && t('picture.stalls', { count: reading.stalls }),
  ].filter(Boolean).join(' · ');
}

/**
 * The diagnostics line of the picture: 'QP 24.4 · host QP 25 (mean 24.8) · good, lower is
 * sharper (0–51) · 2560 × 1440 shown at 0.75× (1920 × 1080 device px) · stalled 2× (3.0 s) ·
 * kf 0.2/s · NACK 3 · PLI 1'. The browser's QP and the host's (`host`, see hostQp) are both
 * shown when both are known; the grade follows the browser's, else the host's.
 */
export function pictureDetailLine(reading, codec, shown, host = null) {
  if (!reading) return '';
  const grade = qpGrade(reading.qp ?? host?.last ?? null, codec);
  const hostText = host && (host.mean !== null
    ? t('picture.hostQpMean', { qp: host.last, mean: host.mean.toFixed(1) })
    : t('picture.hostQp', { qp: host.last }));
  const qp = [
    reading.qp !== null && `QP ${reading.qp.toFixed(1)}`,
    hostText,
    (reading.qp !== null || host) && grade && t('stream.qpHint', { grade: t(GRADE_PHRASES[grade]), max: QP_MAX }),
  ].filter(Boolean).join(' · ');
  const size = reading.width && reading.height && sizeText(reading.width, reading.height, ' × ');
  const where = size && shown && t('stream.shownAt', {
    size,
    scale: scaleLabel(shown.scale),
    shown: sizeText(shown.shownWidth, shown.shownHeight, ' × '),
  });
  const stalls = Number.isFinite(reading.stalls) &&
    t('picture.stallsDetail', { count: reading.stalls, seconds: (reading.stallSeconds ?? 0).toFixed(1) });
  return [
    qp,
    where || size,
    stalls,
    reading.keyFramesPerSecond !== null && `kf ${reading.keyFramesPerSecond.toFixed(1)}/s`,
    reading.nacks !== null && `NACK ${reading.nacks}`,
    reading.plis !== null && `PLI ${reading.plis}`,
  ].filter(Boolean).join(' · ');
}

/** A capture scale as a fraction of the full size: 0.75 -> '3/4', 2/3 -> '2/3'; else a percentage. */
export function scaleFraction(scale) {
  if (!(scale > 0)) return '';
  for (let den = 1; den <= 4; den += 1) {
    const num = Math.round(scale * den);
    if (num > 0 && Math.abs(scale * den - num) < 0.01) return num === den ? '1' : `${num}/${den}`;
  }
  return `${Math.round(scale * 100)}%`;
}

/** The size ladder's step and scale from a host stats record, or null when not reported. */
export function captureStep(stats) {
  const step = stats?.captureStep;
  if (!Number.isInteger(step) || step < 0) return null;
  const scale = Number.isFinite(stats.captureScale) && stats.captureScale > 0 ? stats.captureScale : 1;
  return { step, scale };
}

/** The badge's note while the host has lowered the capture size for the link; '' otherwise. */
export function captureBadgeNote(stats) {
  const reading = captureStep(stats);
  if (!reading || reading.step === 0) return '';
  return t('badge.reduced', { scale: scaleFraction(reading.scale) });
}

/** The diagnostics line of what the host encoder favours, or '' when the host does not say. */
export function priorityDetailLine(stats) {
  const priority = stats?.contentPriority;
  if (priority === 'text') return t('stream.sharpText');
  if (priority === 'motion') return t('stream.smoothMotion');
  return '';
}

/** The diagnostics line of the colour format in force ('10-bit 4:2:0, video range'), or '' when the host does not say. */
export function colourDetailLine(stats) {
  const format = stats?.colourFormat;
  return typeof format === 'string' ? format.trim() : '';
}

/** The diagnostics line of the capture size: 'full size' or '2/3 of full size (step 2), …'. */
export function captureDetailLine(stats) {
  const reading = captureStep(stats);
  if (!reading) return '';
  if (reading.step === 0) return t('stream.captureFull');
  return t('stream.captureReduced', { scale: scaleFraction(reading.scale), step: reading.step });
}

/**
 * The scale the picture in `video` (an element whose box is the picture, as both viewports
 * lay it out) is shown at, for a stream of `width` × `height`; null when unknown.
 */
export function shownScaleOf(video, width, height) {
  const box = video?.getBoundingClientRect?.();
  const density = globalThis.window?.devicePixelRatio || 1;
  return box ? shownScale({ width, height, cssWidth: box.width, cssHeight: box.height, density }) : null;
}

/**
 * Counts stalls over successive readings (see stalledBetween): a run of stalled samples is one
 * stall, and its samples' time adds up to the stall time.
 */
export class StallCount {
  #stalls = 0;
  #seconds = 0;
  #inStall = false;
  #known = false;

  /** Takes in one reading ({ stalled, seconds }, see pictureReading). */
  add({ stalled, seconds }) {
    if (stalled === null || stalled === undefined) return;
    this.#known = true;
    if (stalled) {
      if (!this.#inStall) this.#stalls += 1;
      this.#seconds += seconds;
    }
    this.#inStall = stalled;
  }

  /** { stalls, stallSeconds } so far, both null until a sample could tell. */
  get totals() {
    return this.#known ? { stalls: this.#stalls, stallSeconds: this.#seconds } : { stalls: null, stallSeconds: null };
  }
}

/**
 * Keeps the previous inbound video record of a session, to read the picture against it, and
 * counts the session's stalls.
 */
export class PictureMeter {
  #last = null;
  #session = null;
  #stalls = new StallCount();

  forget() {
    this.#last = this.#session = null;
    this.#stalls = new StallCount();
  }

  /**
   * The reading of video record `video` of `session` (see pictureReading), with the session's
   * stalls so far ({ stalls, stallSeconds }).
   */
  read(video, session) {
    if (this.#session !== session) this.forget();
    const earlier = this.#last;
    this.#last = video;
    this.#session = session;
    const reading = pictureReading(video, earlier);
    if (!reading) return null;
    this.#stalls.add(reading);
    return { ...reading, ...this.#stalls.totals };
  }
}
