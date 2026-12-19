import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.document ??= { documentElement: { lang: 'en' }, getElementById: () => null };
const { deviceScale, onDevicePixel, scaleLabel, snapZoom, wholeScale } = await import('../src/display/pixel-scale.js');
const {
  PictureMeter, StallCount, captureBadgeNote, captureDetailLine, codecName, hostQp, pictureBadgeLine, pictureDetailLine,
  pictureReading, qpGrade, scaleFraction, shownScale, stalledBetween,
} = await import('../src/ui/picture-quality.js');
const { t } = await import('../src/i18n/translate.js');

const chromeRecord = (at, values) => ({
  type: 'inbound-rtp',
  kind: 'video',
  timestamp: at,
  frameWidth: 2560,
  frameHeight: 1440,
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
  });
  const reading = pictureReading(now, earlier);
  assert.equal(reading.qp, 24);
  assert.equal(reading.mbps, 10);
  assert.ok(Math.abs(reading.jitterMs - 20) < 1e-9);
  assert.equal(reading.keyFramesPerSecond, 1);
  assert.deepEqual(
    [reading.width, reading.height, reading.stalled, reading.seconds, reading.nacks, reading.plis],
    [2560, 1440, false, 1, 3, 1],
  );
});

test('pictureReading leaves out what the browser does not report', () => {
  // The first read, and a browser without QP, loss or repair counters.
  const bare = { timestamp: 1000, framesDecoded: 60, bytesReceived: 100 };
  assert.deepEqual(pictureReading(bare, null), {
    qp: null, mbps: null, width: null, height: null, jitterMs: null, stalled: null,
    seconds: 0, keyFramesPerSecond: null, nacks: null, plis: null,
  });
  const later = { timestamp: 2000, framesDecoded: 120, bytesReceived: 125_100 };
  const reading = pictureReading(later, bare);
  assert.equal(reading.qp, null);
  assert.equal(reading.mbps, 1);
  // Without loss or repair counters a stall cannot be told.
  assert.equal(reading.stalled, null);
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

test('the badge and diagnostics lines name QP, scale and stalls', () => {
  const reading = {
    qp: 24.4, mbps: 10, width: 2560, height: 1440, jitterMs: 20, stalls: 2, stallSeconds: 3,
    keyFramesPerSecond: 0.2, nacks: 3, plis: 1,
  };
  const shown = { scale: 0.75, shownWidth: 1920, shownHeight: 1080 };
  const good = t('badge.qpGood');
  assert.equal(pictureBadgeLine(reading, 'H264', shown), `QP 24 ${good} · 2560×1440 → 0.75× · ${t('picture.stalls', { count: 2 })}`);
  assert.equal(
    pictureBadgeLine({ ...reading, stalls: 0 }, 'H264', { scale: 1, shownWidth: 2560, shownHeight: 1440 }),
    `QP 24 ${good} · 2560×1440 → 1:1`,
  );
  assert.equal(
    pictureDetailLine(reading, 'H264', shown),
    [
      'QP 24.4',
      t('stream.qpHint', { grade: good, max: 51 }),
      t('stream.shownAt', { size: '2560 × 1440', scale: '0.75×', shown: '1920 × 1080' }),
      t('picture.stallsDetail', { count: 2, seconds: '3.0' }),
      'kf 0.2/s · NACK 3 · PLI 1',
    ].join(' · '),
  );
  if (good === 'good') {
    assert.match(pictureDetailLine(reading, 'H264', shown), /good, lower is sharper \(0–51\) · 2560 × 1440 shown at 0\.75× \(1920 × 1080 device px\)/);
  }
  // Safari or Firefox without QP and stalls, nothing laid out yet.
  const bare = { ...reading, qp: null, stalls: null, stallSeconds: null, keyFramesPerSecond: null, nacks: null, plis: null };
  assert.equal(pictureBadgeLine(bare, 'H264', null), '2560×1440');
  assert.equal(pictureDetailLine(bare, 'H264', null), '2560 × 1440');
  assert.equal(pictureBadgeLine({ ...bare, width: null }, 'VP8', null), '');
  // Another codec's QP is shown without a grade.
  assert.equal(pictureBadgeLine({ ...bare, qp: 90 }, 'VP9', null), 'QP 90 · 2560×1440');
  assert.equal(pictureBadgeLine(null), '');
});

test('the host QP stands in for a browser that reports none, marked as the host\'s', () => {
  const host = hostQp({ encodeQp: 27, encodeQpMean: 26.04 });
  assert.deepEqual(host, { last: 27, mean: 26.04 });
  assert.equal(hostQp({ networkPath: 'direct' }), null);
  assert.deepEqual(hostQp({ encodeQp: 30 }), { last: 30, mean: null });
  const good = t('badge.qpGood');
  const bare = { qp: null, width: 912, height: 2030, stalls: null, keyFramesPerSecond: 0, nacks: 0, plis: 0 };
  // Safari, Firefox, H.265 or the Android app's native video: the host's QP, graded.
  assert.equal(pictureBadgeLine(bare, 'H265', null, host), `QP 27 ${t('picture.qpHost')} ${good} · 912×2030`);
  if (good === 'good') assert.equal(pictureBadgeLine(bare, 'H265', null, host), 'QP 27 (host) good · 912×2030');
  assert.equal(
    pictureDetailLine(bare, 'H265', null, host),
    [
      t('picture.hostQpMean', { qp: 27, mean: '26.0' }),
      t('stream.qpHint', { grade: good, max: 51 }),
      '912 × 2030 · kf 0.0/s · NACK 0 · PLI 0',
    ].join(' · '),
  );
  // Chrome with QP of its own: the badge keeps the browser's, the diagnostics show both and
  // grade the browser's.
  const chrome = { ...bare, qp: 20.6 };
  assert.equal(pictureBadgeLine(chrome, 'H264', null, host), `QP 21 ${t('badge.qpSharp')} · 912×2030`);
  assert.match(pictureDetailLine(chrome, 'H264', null, host), new RegExp(`^QP 20\\.6 · ${t('picture.hostQpMean', { qp: 27, mean: '26.0' }).replace(/[()]/g, '\\$&')} · `));
  assert.ok(pictureDetailLine(chrome, 'H264', null, host).includes(t('stream.qpHint', { grade: t('badge.qpSharp'), max: 51 })));
  // A host without a mean.
  assert.ok(pictureDetailLine(bare, 'H264', null, { last: 40, mean: null }).startsWith(`${t('picture.hostQp', { qp: 40 })} · `));
});

/** A Chrome record of a link with `values` over its counters at `at` ms. */
const linkRecord = (at, values) => chromeRecord(at, { packetsLost: 0, nackCount: 0, pliCount: 0, ...values });

test('a still screen on a healthy link never stalls', () => {
  // A terminal that changes now and then: frames come in bursts with seconds of nothing in
  // between (the browser's freezeCount grows on every such gap), and nothing is lost.
  const meter = new PictureMeter();
  let frames = 100;
  let bytes = 1_000_000;
  const totals = [];
  for (let second = 0; second <= 30; second += 1) {
    if (second % 7 === 3) {
      frames += 2;
      bytes += 40_000;
    }
    const reading = meter.read(linkRecord(second * 1000, {
      framesDecoded: frames, bytesReceived: bytes, freezeCount: second, totalFreezesDuration: second,
    }), 's');
    totals.push(reading.stalls);
  }
  assert.equal(totals[0], null);
  assert.ok(totals.slice(1).every((stalls) => stalls === 0));
  // A frame whose packets land in one sample and whose decode lands in the next is no stall
  // while nothing was lost.
  const late = stalledBetween(
    linkRecord(2000, { framesDecoded: 10, bytesReceived: 5000 }),
    linkRecord(1000, { framesDecoded: 10, bytesReceived: 1000 }),
  );
  assert.equal(late, false);
});

test('a link that loses the picture stalls once per stretch, with its time', () => {
  const meter = new PictureMeter();
  const trace = [
    // second, decoded, bytes, lost, nacks, plis
    [0, 100, 1_000_000, 0, 0, 0],
    [1, 160, 1_200_000, 0, 0, 0],
    // Packets lost and asked for again, data still coming, no frame decoded: stalled.
    [2, 160, 1_300_000, 12, 9, 0],
    [3, 160, 1_350_000, 20, 15, 0],
    // The decoder gives up and asks for a key frame: still the same stall.
    [4, 160, 1_360_000, 25, 15, 1],
    // The key frame arrives and frames flow again.
    [5, 220, 1_700_000, 25, 15, 1],
    [6, 280, 1_900_000, 25, 15, 1],
    // A second key frame request on its own: another stall.
    [7, 330, 2_100_000, 25, 15, 2],
    [8, 390, 2_300_000, 25, 15, 2],
  ];
  let reading;
  const stalled = [];
  for (const [second, framesDecoded, bytesReceived, packetsLost, nackCount, pliCount] of trace) {
    reading = meter.read(linkRecord(second * 1000, { framesDecoded, bytesReceived, packetsLost, nackCount, pliCount }), 's');
    stalled.push(reading.stalled);
  }
  assert.deepEqual(stalled, [null, false, true, true, true, false, false, true, false]);
  assert.equal(reading.stalls, 2);
  assert.equal(reading.stallSeconds, 4);
  // Records too far apart (a hidden page) are not read for stalls.
  assert.equal(pictureReading(linkRecord(20_000, { pliCount: 5 }), linkRecord(1000, {})).stalled, null);
});

test('StallCount stays unknown until a sample can tell', () => {
  const count = new StallCount();
  count.add({ stalled: null, seconds: 1 });
  assert.deepEqual(count.totals, { stalls: null, stallSeconds: null });
  count.add({ stalled: false, seconds: 1 });
  assert.deepEqual(count.totals, { stalls: 0, stallSeconds: 0 });
  count.add({ stalled: true, seconds: 1.5 });
  count.add({ stalled: null, seconds: 1 });
  count.add({ stalled: true, seconds: 1 });
  assert.deepEqual(count.totals, { stalls: 1, stallSeconds: 2.5 });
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
