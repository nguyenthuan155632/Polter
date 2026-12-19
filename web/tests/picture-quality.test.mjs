import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.document ??= { documentElement: { lang: 'en' }, getElementById: () => null };
const { deviceScale, onDevicePixel, scaleLabel, snapZoom, wholeScale } = await import('../src/display/pixel-scale.js');
const {
  PictureMeter, captureBadgeNote, captureDetailLine, codecName, pictureBadgeLine, pictureDetailLine, pictureReading, qpGrade,
  scaleFraction, shownScale,
} = await import('../src/ui/picture-quality.js');
const { t } = await import('../src/i18n/translate.js');

const chromeRecord = (at, values) => ({
  type: 'inbound-rtp',
  kind: 'video',
  timestamp: at,
  frameWidth: 2560,
  frameHeight: 1440,
  freezeCount: 0,
  totalFreezesDuration: 0,
  nackCount: 3,
  pliCount: 1,
  ...values,
});

test('pictureReading averages QP per decoded frame and rates over the interval', () => {
  const earlier = chromeRecord(1000, {
    framesDecoded: 600, qpSum: 15000, bytesReceived: 1_000_000,
    jitterBufferDelay: 6, jitterBufferEmittedCount: 600, keyFramesDecoded: 2,
  });
  const now = chromeRecord(2000, {
    framesDecoded: 660, qpSum: 16440, bytesReceived: 2_250_000,
    jitterBufferDelay: 7.2, jitterBufferEmittedCount: 660, keyFramesDecoded: 3,
    freezeCount: 2, totalFreezesDuration: 1.4,
  });
  const reading = pictureReading(now, earlier);
  assert.equal(reading.qp, 24);
  assert.equal(reading.mbps, 10);
  assert.ok(Math.abs(reading.jitterMs - 20) < 1e-9);
  assert.equal(reading.keyFramesPerSecond, 1);
  assert.deepEqual(
    [reading.width, reading.height, reading.freezes, reading.freezeSeconds, reading.nacks, reading.plis],
    [2560, 1440, 2, 1.4, 3, 1],
  );
});

test('pictureReading leaves out what the browser does not report', () => {
  // The first read, and a browser without QP, freezes or repair counters (Firefox, Safari).
  const bare = { timestamp: 1000, framesDecoded: 60, bytesReceived: 100 };
  assert.deepEqual(pictureReading(bare, null), {
    qp: null, mbps: null, width: null, height: null, jitterMs: null, freezes: null,
    freezeSeconds: null, keyFramesPerSecond: null, nacks: null, plis: null,
  });
  const later = { timestamp: 2000, framesDecoded: 120, bytesReceived: 125_100 };
  const reading = pictureReading(later, bare);
  assert.equal(reading.qp, null);
  assert.equal(reading.mbps, 1);
  // No frames decoded since (a still screen): no QP rather than a division by zero.
  assert.equal(pictureReading({ ...later, qpSum: 500 }, { ...later, timestamp: 1500, qpSum: 500 }).qp, null);
  // Counters that went back (a new stream) are not read as negative growth.
  assert.equal(pictureReading({ ...later, bytesReceived: 10 }, later).mbps, null);
  assert.equal(pictureReading(null, null), null);
});

test('qpGrade explains H.264 and H.265 QPs and leaves other codecs alone', () => {
  assert.equal(qpGrade(18, 'video/H264'), 'sharp');
  assert.equal(qpGrade(22, 'H264'), 'sharp');
  assert.equal(qpGrade(25, 'H265'), 'good');
  assert.equal(qpGrade(33, 'hevc'), 'soft');
  assert.equal(qpGrade(40, 'H264'), 'blocky');
  assert.equal(qpGrade(40, 'VP9'), null);
  assert.equal(qpGrade(null, 'H264'), null);
  assert.equal(codecName('video/H265'), 'H265');
});

test('scales between stream and device pixels', () => {
  // A 2560 × 1440 stream in a 1280 × 720 CSS box on a 1.5x screen: 0.75 device px per stream px.
  assert.equal(deviceScale({ streamWidth: 2560, streamHeight: 1440, cssWidth: 1280, cssHeight: 720, density: 1.5 }), 0.75);
  assert.equal(deviceScale({ streamWidth: 0, streamHeight: 1440, cssWidth: 1280, cssHeight: 720, density: 1.5 }), null);
  assert.deepEqual(shownScale({ width: 2560, height: 1440, cssWidth: 1280, cssHeight: 800, density: 1.5 }), {
    scale: 0.75, shownWidth: 1920, shownHeight: 1080,
  });
  assert.equal(wholeScale(1.0005), 1);
  assert.equal(wholeScale(2), 2);
  assert.equal(wholeScale(1.02), 0);
  assert.equal(wholeScale(0.5), 0);
  assert.equal(scaleLabel(1), '1:1');
  assert.equal(scaleLabel(0.999999), '1:1');
  assert.equal(scaleLabel(0.75), '0.75×');
  assert.equal(scaleLabel(2.0001), '2×');
  assert.equal(scaleLabel(1.33333), '1.33×');
  assert.equal(scaleLabel(null), '');
});

test('snapZoom stops near whole-number scales within the zoom range', () => {
  // Fitted at 0.5 device px per stream px: zoom 2 is 1:1.
  assert.equal(snapZoom(1.95, 0.5, 1, 5), 2);
  assert.equal(snapZoom(2.06, 0.5, 1, 5), 2);
  assert.equal(snapZoom(2.3, 0.5, 1, 5), 2.3);
  assert.equal(snapZoom(3.9, 0.5, 1, 5), 4);
  // The stop lies outside the range: left alone.
  assert.equal(snapZoom(1.95, 0.5, 1, 1.97), 1.95);
  // A stream smaller than the screen (fitted at 1.9x): zoom to exactly 2x.
  assert.equal(snapZoom(1.03, 1.9, 1, 5), 2 / 1.9);
  assert.equal(snapZoom(1.5, 0, 1, 5), 1.5);
});

test('onDevicePixel puts an edge on a whole device pixel', () => {
  const offset = onDevicePixel(10.3, 0.2, 2.625);
  const edge = (0.2 + offset) * 2.625;
  assert.ok(Math.abs(edge - Math.round(edge)) < 1e-9);
  assert.ok(Math.abs(offset - 10.3) <= 0.5 / 2.625);
  assert.equal(onDevicePixel(4, 0, 2), 4);
});

test('the badge and diagnostics lines name QP, scale and freezes', () => {
  const reading = {
    qp: 24.4, mbps: 10, width: 2560, height: 1440, jitterMs: 20, freezes: 2, freezeSeconds: 1.4,
    keyFramesPerSecond: 0.2, nacks: 3, plis: 1,
  };
  const shown = { scale: 0.75, shownWidth: 1920, shownHeight: 1080 };
  const good = t('badge.qpGood');
  assert.equal(pictureBadgeLine(reading, 'H264', shown), `QP 24 ${good} · 2560×1440 → 0.75× · ${t('badge.freezes', { count: 2 })}`);
  assert.equal(
    pictureBadgeLine({ ...reading, freezes: 0 }, 'H264', { scale: 1, shownWidth: 2560, shownHeight: 1440 }),
    `QP 24 ${good} · 2560×1440 → 1:1`,
  );
  assert.equal(
    pictureDetailLine(reading, 'H264', shown),
    [
      'QP 24.4',
      t('stream.qpHint', { grade: good, max: 51 }),
      t('stream.shownAt', { size: '2560 × 1440', scale: '0.75×', shown: '1920 × 1080' }),
      t('stream.freezes', { count: 2, seconds: '1.4' }),
      'kf 0.2/s · NACK 3 · PLI 1',
    ].join(' · '),
  );
  if (good === 'good') {
    assert.match(pictureDetailLine(reading, 'H264', shown), /good, lower is sharper \(0–51\) · 2560 × 1440 shown at 0\.75× \(1920 × 1080 device px\)/);
  }
  // Safari or Firefox without QP and freezes, nothing laid out yet.
  const bare = { ...reading, qp: null, freezes: null, freezeSeconds: null, keyFramesPerSecond: null, nacks: null, plis: null };
  assert.equal(pictureBadgeLine(bare, 'H264', null), '2560×1440');
  assert.equal(pictureDetailLine(bare, 'H264', null), '2560 × 1440');
  assert.equal(pictureBadgeLine({ ...bare, width: null }, 'VP8', null), '');
  // Another codec's QP is shown without a grade.
  assert.equal(pictureBadgeLine({ ...bare, qp: 90 }, 'VP9', null), 'QP 90 · 2560×1440');
  assert.equal(pictureBadgeLine(null), '');
});

test('PictureMeter reads against the previous record of the same session', () => {
  const meter = new PictureMeter();
  const first = chromeRecord(1000, { framesDecoded: 0, qpSum: 0 });
  const second = chromeRecord(2000, { framesDecoded: 10, qpSum: 300 });
  assert.equal(meter.read(first, 'a').qp, null);
  assert.equal(meter.read(second, 'a').qp, 30);
  assert.equal(meter.read(second, 'b').qp, null);
  meter.forget();
  assert.equal(meter.read(second, 'b').qp, null);
  assert.equal(meter.read(null, 'b'), null);
});

test('the capture step reads as a fraction of the full size', () => {
  assert.equal(scaleFraction(1), '1');
  assert.equal(scaleFraction(0.75), '3/4');
  assert.equal(scaleFraction(2 / 3), '2/3');
  assert.equal(scaleFraction(0.5), '1/2');
  assert.equal(scaleFraction(1 / 3), '1/3');
  assert.equal(scaleFraction(0.6), '60%');
  assert.equal(scaleFraction(0), '');
});

test('the badge names the capture step only while it is lowered; diagnostics always', () => {
  // Hosts that do not report a step (Linux, Windows) show nothing.
  assert.equal(captureBadgeNote({}), '');
  assert.equal(captureDetailLine({ networkPath: 'direct' }), '');
  // The full size: nothing in the badge.
  assert.equal(captureBadgeNote({ captureStep: 0, captureScale: 1 }), '');
  assert.equal(captureDetailLine({ captureStep: 0, captureScale: 1 }), t('stream.captureFull'));
  const lowered = { captureStep: 2, captureScale: 2 / 3 };
  assert.equal(captureBadgeNote(lowered), t('badge.reduced', { scale: '2/3' }));
  assert.equal(captureDetailLine(lowered), t('stream.captureReduced', { scale: '2/3', step: 2 }));
  if (t('badge.reduced', { scale: '2/3' }).startsWith('reduced')) {
    assert.equal(captureBadgeNote(lowered), 'reduced to 2/3 for the link');
  }
});
