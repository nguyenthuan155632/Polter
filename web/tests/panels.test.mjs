import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.document ??= { createElement: () => ({}) };
const { bufferLine, pipelineLine } = await import('../src/ui/panels/media-readings.js');
const { sinceText } = await import('../src/ui/panels/wake-list.js');
const { displayReshaped, listFingerprint, sizeLine } = await import('../src/ui/panels/display-rows.js');
const { t } = await import('../src/i18n/translate.js');

test('pipelineLine sums up one end of the video pipeline', () => {
  const earlier = { framesDecoded: 100, totalDecodeTime: 0.5 };
  const now = {
    decoderImplementation: 'VideoToolbox',
    powerEfficientDecoder: true,
    frameWidth: 1920,
    frameHeight: 1080,
    framesPerSecond: 59.6,
    framesDecoded: 160,
    totalDecodeTime: 0.8,
  };
  assert.equal(pipelineLine(now, 'decoder', earlier), 'VideoToolbox · HW · 1920 × 1080 · 60 fps · 5.0 ms/f');
  assert.equal(pipelineLine({ encoderImplementation: 'x264', framesEncoded: 0, totalEncodeTime: 0 }, 'encoder'), 'x264');
  assert.equal(pipelineLine({}, 'encoder'), '');
});

test('sinceText words how long ago a peer was seen', () => {
  const ago = (seconds) => new Date(Date.now() - seconds * 1000).toISOString();
  assert.equal(sinceText(ago(5)), t('ago.now'));
  assert.equal(sinceText(ago(125)), t('ago.minutes', { n: 2 }));
  assert.equal(sinceText(ago(7300)), t('ago.hours', { n: 2 }));
  assert.equal(sinceText(ago(3 * 86400 + 10)), t('ago.days', { n: 3 }));
  assert.equal(sinceText('1999-12-31T00:00:00Z'), '');
  assert.equal(sinceText('not a date'), '');
  assert.equal(sinceText(null), '');
});

test('display rows notice changes of size, scale and kind', () => {
  const display = { id: 'd1', name: 'Main', width: 1440, height: 900, pixelWidth: 2880, pixelHeight: 1800 };
  assert.equal(sizeLine(display), '1440 × 900 · 2×');
  assert.equal(displayReshaped(display, { ...display, canRestore: false }), false);
  assert.equal(displayReshaped(display, { ...display, pixelWidth: 1440 }), true);
  assert.equal(displayReshaped(display, { ...display, isVirtual: true }), true);
  const host = { displays: [display] };
  assert.equal(listFingerprint(host), listFingerprint({ ...host, virtualDisplays: true }));
  assert.notEqual(listFingerprint(host), listFingerprint({ ...host, virtualDisplays: false }));
  assert.notEqual(listFingerprint(host), listFingerprint({ displays: [{ ...display, name: 'Other' }] }));
});

test('bufferLine shows the jitter buffer wait over its target and the key frames', () => {
  const earlier = { jitterBufferEmittedCount: 100, jitterBufferDelay: 1, jitterBufferTargetDelay: 2, keyFramesDecoded: 3 };
  const now = { jitterBufferEmittedCount: 160, jitterBufferDelay: 1.18, jitterBufferTargetDelay: 3.2, keyFramesDecoded: 4 };
  assert.equal(bufferLine(now, earlier), 'jb 3/20 ms · kf 4');
  assert.equal(bufferLine({ ...now, jitterBufferTargetDelay: undefined }, earlier), 'jb 3 ms · kf 4');
  assert.equal(bufferLine({ ...now, jitterBufferEmittedCount: 100 }, earlier), 'kf 4', 'no frames since: no wait');
  assert.equal(bufferLine({ jitterBufferEmittedCount: 50, jitterBufferDelay: 0.5, jitterBufferTargetDelay: 1 }, null), 'jb 10/20 ms');
  assert.equal(bufferLine({}, null), '');
});
