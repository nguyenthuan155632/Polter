// Colour formats: the stored choice, which ones the menu lists, what this browser decodes,
// the receiver codec order that gets the host to grant one, the offer, the fallback after a
// decode failure and the diagnostics line.
import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.document ??= { documentElement: { lang: 'en' }, getElementById: () => null };
const { PREF_DEFAULTS, colourChoice, resolvePrefs } = await import('../src/app/preferences.js');
const { colourNeedsHevc, colourOptions, decodableColours, effectiveColour, hevcProfileOf, hostColours } =
  await import('../src/transport/colour-format.js');
const { offerBody, orderReceiverCodecs, settleCodec } = await import('../src/transport/local-offer.js');
const { StartupLedger } = await import('../src/transport/startup-watch.js');
const { createStallRecovery } = await import('../src/transport/decode-watch.js');
const { looksLikeHevcDecodeStall } = await import('../src/transport/rtc-stats.js');
const { colourDetailLine } = await import('../src/ui/picture-quality.js');

const H264_HIGH = { mimeType: 'video/H264', sdpFmtpLine: 'level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640034' };
const H264_BASE = { mimeType: 'video/H264', sdpFmtpLine: 'level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f' };
const HEVC_MAIN = { mimeType: 'video/H265', sdpFmtpLine: 'level-id=150;profile-id=1;tier-flag=0;tx-mode=SRST' };
const HEVC_PLAIN = { mimeType: 'video/H265' };
const HEVC_MAIN10 = { mimeType: 'video/H265', sdpFmtpLine: 'level-id=150;profile-id=2;tier-flag=0;tx-mode=SRST' };
const HEVC_RANGE = { mimeType: 'video/H265', sdpFmtpLine: 'level-id=150;profile-id=4;tier-flag=0;tx-mode=SRST' };
const VP8 = { mimeType: 'video/VP8' };
const RTX = { mimeType: 'video/rtx' };
const RECEIVER = [VP8, RTX, H264_BASE, HEVC_MAIN, HEVC_MAIN10, HEVC_RANGE, H264_HIGH, HEVC_PLAIN];

const ALL = new Set(['full', '10bit', '444']);
const HOST = { codecs: ['H264', 'H265'], colours: ['full', '10bit', '444'] };

test('standard is the default and an unknown stored colour falls back to it', () => {
  assert.equal(PREF_DEFAULTS.colour, 'standard');
  assert.equal(resolvePrefs({}).colour, 'standard');
  for (const name of ['full', '10bit', '444']) assert.equal(resolvePrefs({ colour: name }).colour, name);
  assert.equal(resolvePrefs({ colour: '12bit' }).colour, 'standard');
  assert.equal(resolvePrefs({ colour: 10 }).colour, 'standard');
  assert.equal(colourChoice(null), 'standard');
  assert.equal(colourNeedsHevc('10bit'), true);
  assert.equal(colourNeedsHevc('444'), true);
  assert.equal(colourNeedsHevc('full'), false);
  assert.equal(colourNeedsHevc('toString'), false);
});

test('the host list is read in a fixed order and older hosts list nothing', () => {
  assert.deepEqual(hostColours({ colours: ['444', 'full', 'hdr', 'standard'] }), ['full', '444']);
  assert.deepEqual(hostColours({ colours: [] }), []);
  assert.deepEqual(hostColours({}), []);
  assert.deepEqual(hostColours(null), []);
  assert.deepEqual(hostColours({ colours: 'full' }), []);
});

test('the menu lists what the host encodes, the browser decodes and the codec carries', () => {
  const options = (over = {}) => colourOptions({ host: HOST, decodable: ALL, codecChoice: 'auto', nativeVideo: false, ...over });
  assert.deepEqual(options(), ['standard', 'full', '10bit', '444']);
  assert.deepEqual(options({ codecChoice: 'H265' }), ['standard', 'full', '10bit', '444']);
  assert.deepEqual(options({ codecChoice: 'H264' }), ['standard', 'full'], '10-bit and 4:4:4 need HEVC');
  assert.deepEqual(options({ host: { codecs: ['H264'], colours: ['full', '10bit', '444'] } }), ['standard', 'full']);
  assert.deepEqual(options({ host: { codecs: ['H264', 'H265'], colours: ['10bit'] } }), ['standard', '10bit']);
  assert.deepEqual(options({ host: { codecs: ['H264', 'H265'] } }), ['standard'], 'older host');
  assert.deepEqual(options({ decodable: new Set(['full', '10bit']) }), ['standard', 'full', '10bit']);
  assert.deepEqual(options({ decodable: undefined }), ['standard', 'full'], 'before the decoders answered');
  assert.deepEqual(options({ nativeVideo: true }), ['standard'], 'the Android app decodes');
  assert.deepEqual(options({ codecChoice: 'AV1' }), ['standard']);
});

test('the effective colour follows the codec in use without touching the stored choice', () => {
  const prefs = { colour: '10bit', codec: 'H264' };
  const effective = (over = {}) =>
    effectiveColour({ choice: colourChoice(prefs), host: HOST, decodable: ALL, codecChoice: prefs.codec, nativeVideo: false, ...over });
  assert.equal(effective(), 'standard');
  assert.equal(prefs.colour, '10bit');
  assert.equal(effective({ codecChoice: 'auto' }), '10bit');
  assert.equal(effective({ codecChoice: 'H265' }), '10bit');
  assert.equal(effective({ codecChoice: 'auto', nativeVideo: true }), 'standard');
  assert.equal(effective({ codecChoice: 'auto', host: { codecs: ['H264', 'H265'], colours: ['full'] } }), 'standard');
  assert.equal(effective({ choice: 'full' }), 'full', 'full range also goes with H.264');
  assert.equal(effective({ choice: 'standard', codecChoice: 'auto' }), 'standard');
});

test('decodable colours come from the receiver profiles and the WebCodecs answer', async () => {
  const receiver = (...codecs) => ({ getCapabilities: (kind) => (kind === 'video' ? { codecs } : null) });
  const asked = [];
  const decoder = (supported) => ({
    isConfigSupported: async ({ codec }) => {
      asked.push(codec);
      return { supported: supported.includes(codec) };
    },
  });
  const sorted = (set) => [...set].sort();

  assert.deepEqual(sorted(await decodableColours({ RTCRtpReceiver: receiver(H264_HIGH, HEVC_MAIN, HEVC_MAIN10, HEVC_RANGE) })), ['10bit', '444', 'full'],
    'without WebCodecs the capability alone counts');
  assert.deepEqual(sorted(await decodableColours({ RTCRtpReceiver: receiver(H264_HIGH, HEVC_MAIN) })), ['full']);
  assert.deepEqual(sorted(await decodableColours({})), ['full']);
  assert.deepEqual(
    sorted(await decodableColours({
      RTCRtpReceiver: receiver(HEVC_MAIN10, HEVC_RANGE),
      VideoDecoder: decoder(['hvc1.2.4.L153.B0']),
    })),
    ['10bit', 'full'],
  );
  assert.deepEqual(asked.sort(), ['hvc1.2.4.L153.B0', 'hvc1.4.10.L153.9C.08']);
  const failing = { isConfigSupported: async () => { throw new TypeError('bad config'); } };
  assert.deepEqual(sorted(await decodableColours({ RTCRtpReceiver: receiver(HEVC_MAIN10), VideoDecoder: failing })), ['full']);
  const throwing = { getCapabilities: () => { throw new Error('no'); } };
  assert.deepEqual(sorted(await decodableColours({ RTCRtpReceiver: throwing })), ['full']);
});

test('HEVC profile ids are read from the fmtp line, profile 1 when unstated', () => {
  assert.equal(hevcProfileOf(HEVC_MAIN), '1');
  assert.equal(hevcProfileOf(HEVC_PLAIN), '1');
  assert.equal(hevcProfileOf(HEVC_MAIN10), '2');
  assert.equal(hevcProfileOf({ mimeType: 'video/HEVC', sdpFmtpLine: 'profile-id=4' }), '4');
  assert.equal(hevcProfileOf(H264_HIGH), null);
});

test('a 10-bit or 4:4:4 session offers only HEVC of its profile, then H.264, then the rest', () => {
  const tenBit = orderReceiverCodecs(RECEIVER, { preferred: 'H265', hevcAuto: true, colour: '10bit' });
  assert.deepEqual(tenBit, [HEVC_MAIN10, H264_BASE, H264_HIGH, VP8, RTX]);
  const range = orderReceiverCodecs(RECEIVER, { preferred: 'H265', hevcAuto: false, colour: '444' });
  assert.deepEqual(range, [HEVC_RANGE, H264_BASE, H264_HIGH, VP8, RTX]);
});

test('standard and full range keep the usual order, as does a browser without the profile', () => {
  const plain = (colour) => orderReceiverCodecs(RECEIVER, { preferred: 'H265', hevcAuto: true, colour });
  const usual = orderReceiverCodecs(RECEIVER, { preferred: 'H265', hevcAuto: true });
  assert.deepEqual(plain('standard'), usual);
  assert.deepEqual(plain('full'), usual);
  assert.equal(usual[0], HEVC_MAIN);
  const noMain10 = [VP8, H264_HIGH, HEVC_MAIN];
  assert.deepEqual(
    orderReceiverCodecs(noMain10, { preferred: 'H265', hevcAuto: true, colour: '10bit' }),
    orderReceiverCodecs(noMain10, { preferred: 'H265', hevcAuto: true }),
  );
});

test('an HEVC colour format turns an automatic codec choice into HEVC', async () => {
  const settle = (over) => settleCodec({ choice: 'auto', avoidHevc: false, hostCodecs: ['H264', 'H265'], receiverCodecs: RECEIVER, picture: {}, fps: 60, ...over });
  assert.deepEqual(await settle({ colour: '10bit' }), { asked: 'H265', hevcAuto: true, preferred: 'H265', colour: '10bit' });
  assert.deepEqual(await settle({ choice: 'H265', colour: '444' }), { asked: 'H265', hevcAuto: false, preferred: 'H265', colour: '444' });
  assert.deepEqual(await settle({ choice: 'H264', colour: 'full' }), { asked: 'H264', hevcAuto: false, preferred: 'H264', colour: 'full' });
});

test('the offer names the colour only when it is not standard', () => {
  const body = (codec) => offerBody({ sdp: 'v=0', display: { id: '1' }, prefs: { fps: 60, codec: 'auto' }, codec });
  assert.equal('colour' in body({}), false);
  assert.equal('colour' in body({ colour: 'standard' }), false);
  assert.equal(body({ colour: 'full' }).colour, 'full');
  const tenBit = body({ asked: 'H265', hevcAuto: true, preferred: 'H265', colour: '10bit' });
  assert.equal(tenBit.colour, '10bit');
  assert.equal(tenBit.preferredCodec, 'H265');
  assert.equal('codec' in tenBit, false);
});

test('a 10-bit or 4:4:4 session that does not decode drops the colour before HEVC', () => {
  const ledger = new StartupLedger();
  assert.equal(ledger.dropsColourFirst('10bit'), true);
  assert.equal(ledger.dropsColourFirst('full'), false);
  assert.equal(ledger.dropsColourFirst('standard'), false);
  ledger.dropColour();
  assert.equal(ledger.colourDropped, true);
  assert.equal(ledger.avoidHevc, false, 'HEVC stays');
  assert.equal(ledger.colourFor('444'), 'standard');
  assert.equal(ledger.colourFor('full'), 'full');
  assert.equal(ledger.dropsColourFirst('10bit'), false, 'the next failure leaves HEVC');
  ledger.allowColour();
  assert.equal(ledger.colourFor('444'), '444');
  ledger.dropColour();
  ledger.allowHevc();
  assert.equal(ledger.colourDropped, false, 'a new codec choice tries the colour again');
});

test('a running 10-bit session that gets stuck drops the colour without spending the recovery', () => {
  const ledger = new StartupLedger();
  const done = [];
  const recover = createStallRecovery({
    ledger,
    isCurrent: () => true,
    notify: () => done.push('hevc notice'),
    notifyColour: () => done.push('colour notice'),
    reconnect: () => done.push('reconnect'),
  });
  const hevc = { codec: 'video/H265' };
  assert.equal(recover({ colour: '10bit' }, hevc), true);
  assert.deepEqual(done, ['colour notice', 'reconnect']);
  assert.equal(ledger.colourDropped, true);
  assert.equal(ledger.decoderLacksHevc, false);
  assert.equal(recover({ colour: 'standard' }, hevc), true);
  assert.deepEqual(done.slice(2), ['hevc notice', 'reconnect']);
  assert.equal(ledger.decoderLacksHevc, true);
  assert.equal(recover({ colour: 'standard' }, hevc), false, 'once per page');
});

test('an HEVC colour session counts as a decode stall even with HEVC chosen by hand', () => {
  const sample = {
    before: { framesReceived: 0, packetsReceived: 10, packetsLost: 0 },
    after: { framesDecoded: 0, framesReceived: 4, packetsReceived: 60, packetsLost: 0, codec: 'video/H265' },
    askedKeyframe: true,
    codecChoice: 'H265',
    h264Offered: true,
    fellBack: false,
    showing: false,
  };
  assert.equal(looksLikeHevcDecodeStall(sample), false);
  assert.equal(looksLikeHevcDecodeStall({ ...sample, mayDropColour: true }), true);
});

test('the diagnostics show the colour format the host reports', () => {
  assert.equal(colourDetailLine({ colourFormat: '10-bit 4:2:0, video range', colour: '10bit' }), '10-bit 4:2:0, video range');
  assert.equal(colourDetailLine({ colourFormat: '8-bit 4:2:0, full range' }), '8-bit 4:2:0, full range');
  assert.equal(colourDetailLine({ colour: 'standard' }), '', 'older hosts: the row stays hidden');
  assert.equal(colourDetailLine({ colourFormat: 7 }), '');
  assert.equal(colourDetailLine(null), '');
});

test('the colour menu is left out when only Standard would be listed', async () => {
  const { colourMenuChoices } = await import('../src/ui/panels/stream-panel.js');
  const { t } = await import('../src/i18n/translate.js');
  const env = { decodable: ALL, nativeVideo: false };
  assert.deepEqual(colourMenuChoices(HOST, 'auto', env), [
    ['standard', t('stream.colourStandard')],
    ['full', t('stream.colourFull')],
    ['10bit', t('stream.colour10bit')],
    ['444', t('stream.colour444')],
  ]);
  assert.deepEqual(colourMenuChoices(HOST, 'H264', env).map(([name]) => name), ['standard', 'full']);
  assert.equal(colourMenuChoices({ codecs: ['H264', 'H265'] }, 'auto', env), null);
  assert.equal(colourMenuChoices(HOST, 'auto', { ...env, nativeVideo: true }), null);
  assert.equal(colourMenuChoices({ codecs: ['H264'], colours: ['10bit'] }, 'auto', env), null);
});
