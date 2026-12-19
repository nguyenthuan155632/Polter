import test from 'node:test';
import assert from 'node:assert/strict';

globalThis.window ??= { addEventListener() {}, removeEventListener() {} };
globalThis.document ??= {
  documentElement: { lang: 'en' },
  getElementById: () => null,
  addEventListener() {},
  removeEventListener() {},
};

const wire = await import('../src/input/wire-format.js');
const keycodes = await import('../src/input/keycodes.js');
const policy = await import('../src/transport/reconnect-policy.js');
const keys = await import('../src/core/storage-keys.js');
const mime = await import('../src/core/mime.js');
const dropTarget = await import('../src/transfer/drop-target.js');
const { newTransferId } = await import('../src/transfer/upload.js');
const { formatByteSize, formatRate } = await import('../src/transfer/format.js');
const troubleshoot = await import('../src/ui/troubleshoot.js');
const { describeNetworkPath } = await import('../src/ui/network-path.js');
const prefs = await import('../src/app/preferences.js');
const refresh = await import('../src/display/refresh-rate.js');
const { readPastePayload } = await import('../src/input/clipboard-capture.js');

test('move, button and wheel messages keep the little-endian byte layout', () => {
  const move = new DataView(new ArrayBuffer(wire.MOVE_SIZE));
  wire.writeMove(move, 0x09, 0x1234, 0xabcd, 0x01020304);
  assert.deepEqual([...new Uint8Array(move.buffer)], [0x01, 0x09, 0x34, 0x12, 0xcd, 0xab, 0x04, 0x03, 0x02, 0x01]);

  const button = new DataView(new ArrayBuffer(wire.BUTTON_SIZE));
  wire.writeButton(button, true, 2, 258, 1, 2, 7);
  assert.deepEqual([...new Uint8Array(button.buffer)], [0x02, 2, 2, 1, 0, 2, 0, 7, 0, 0, 0]);
  wire.writeButton(button, false, 0, 0, 0, 0, 0);
  assert.equal(new Uint8Array(button.buffer)[0], 0x03);

  const wheel = new DataView(new ArrayBuffer(wire.WHEEL_SIZE));
  wire.writeWheel(wheel, 4, wire.WHEEL_PIXEL_FLAG | wire.WHEEL_POSITION_FLAG, 10, 20, 1.5, -2);
  assert.equal(wheel.getUint8(0), 0x04);
  assert.equal(wheel.getUint8(1), 4);
  assert.equal(wheel.getUint8(2), 3);
  assert.equal(wheel.getUint16(3, true), 10);
  assert.equal(wheel.getUint16(5, true), 20);
  assert.equal(wheel.getFloat32(7, true), 1.5);
  assert.equal(wheel.getFloat32(11, true), -2);
});

test('key messages carry the UTF-8 code after a four-byte header', () => {
  const bytes = new Uint8Array(wire.KEY_BUFFER_SIZE);
  const length = wire.writeKey(bytes, new TextEncoder(), true, 8, true, 'KeyA');
  assert.equal(length, 8);
  assert.deepEqual([...bytes.subarray(0, length)], [0x05, 8, 1, 4, 0x4b, 0x65, 0x79, 0x41]);
  assert.equal(wire.writeKey(bytes, new TextEncoder(), false, 0, false, ''), 0);
  assert.equal(wire.writeKey(bytes, new TextEncoder(), false, 0, false, 'Tab'), 7);
  assert.equal(bytes[0], 0x06);
});

test('coordinates clamp to 0..65535 and modifier flags follow the protocol bits', () => {
  assert.equal(wire.toWireCoordinate(-1), 0);
  assert.equal(wire.toWireCoordinate(0.5), 32768);
  assert.equal(wire.toWireCoordinate(2), 65535);
  const flags = keycodes.eventModifierFlags({
    shiftKey: true, ctrlKey: false, altKey: true, metaKey: true, getModifierState: (key) => key === 'CapsLock',
  });
  assert.equal(flags, 1 | 4 | 8 | 16);
  assert.equal(keycodes.eventModifierFlags(undefined), 0);
  assert.deepEqual(keycodes.BUTTON_MASKS, [1, 4, 2, 8, 16]);
});

test('reconnect delays back off and stop after the two-minute budget', () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 6, 9].map(policy.reconnectDelay), [250, 500, 1000, 2000, 3500, 5000, 5000, 5000]);
  assert.equal(policy.reconnectBudgetSpent(0, 0, 200000, 250), false);
  assert.equal(policy.reconnectBudgetSpent(3, 0, 115000, 5000), false);
  assert.equal(policy.reconnectBudgetSpent(3, 0, 115001, 5000), true);
});

test('storage keys use the polter names', () => {
  assert.equal(keys.displayPrefsKey('abc'), 'polter.display.abc');
  assert.equal(keys.LAST_DISPLAY_KEY, 'polter.lastDisplay');
  assert.equal(keys.DECODE_CACHE_KEY, 'polter.mc.v1');
  assert.equal(keys.UPDATED_VERSION_KEY, 'polter-updated-version');
  assert.equal(keys.SESSION_CHANNEL_NAME, 'polter.sessions');
});

test('MIME helpers pick extensions and detect media in HTML', () => {
  assert.equal(mime.extensionForMime('image/jpeg'), 'jpg');
  assert.equal(mime.extensionForMime('image/svg+xml'), 'svg');
  assert.equal(mime.extensionForMime('image/webp; q=1'), 'webp');
  assert.equal(mime.extensionForMime(''), 'png');
  assert.equal(mime.htmlHasMedia('<p>hi <img src=x></p>'), true);
  assert.equal(mime.htmlHasMedia('<b>bold</b>'), false);
  assert.equal(mime.htmlHasMedia('url(data:image/png;base64,AA)'), true);
});

test('paste payloads prefer files, then HTML with media, then text', () => {
  const transfer = (data, files = []) => ({ files, items: [], getData: (type) => data[type] || '' });
  assert.deepEqual(readPastePayload(null), { kind: 'empty' });
  assert.deepEqual(readPastePayload(transfer({ 'text/plain': 'hi' })), { kind: 'text', text: 'hi' });
  assert.equal(readPastePayload(transfer({ 'text/html': '<img src=x>', 'text/plain': 'x' })).kind, 'html');
  assert.equal(readPastePayload(transfer({ 'text/html': '<b>x</b>', 'text/plain': 'x' })).kind, 'text');
  const named = { name: 'a.txt', type: 'text/plain' };
  assert.deepEqual(readPastePayload(transfer({}, [named])), { kind: 'files', files: [named] });
});

test('drop target queries and answers keep their wire shape', () => {
  assert.equal(dropTarget.dropTargetUrl({ x: 0.123456, y: 1 }, 'd 1'), '/api/drop-target?x=0.1235&y=1.0000&display=d+1');
  assert.equal(dropTarget.dropTargetUrl({ x: 0, y: 0 }, ''), '/api/drop-target?x=0.0000&y=0.0000');
  assert.equal(dropTarget.parseDropTarget({}), null);
  assert.deepEqual(dropTarget.parseDropTarget({ kind: 'app', label: 'Notes', relX: 5, winW: 'x', trackWindow: 1 }), {
    kind: 'app',
    label: 'Notes',
    path: '',
    pasteShortcut: '',
    trackWindow: true,
    windowId: '',
    relX: 5,
    relY: null,
    winW: 0,
    winH: 0,
  });
});

test('transfer ids and byte sizes keep their formats', () => {
  const id = newTransferId();
  assert.match(id, /^xfer-[0-9a-z]+-[0-9a-z]{0,6}$/);
  assert.ok(id.length <= 48);
  assert.equal(formatByteSize(512), '512 B');
  assert.equal(formatByteSize(1536), '1.5 KB');
  assert.equal(formatByteSize(5 * 1024 * 1024), '5.0 MB');
  assert.equal(formatByteSize(3 * 1024 ** 3), '3.00 GB');
  assert.equal(formatRate(0), '');
  assert.equal(formatRate(2048), '2.0 KB/s');
});

test('troubleshooting text redacts tokens and names no external site', () => {
  assert.equal(troubleshoot.redactTokens('https://h/?token=abc&x=1 token=zz)'), 'https://h/?token=<redacted>&x=1 token=<redacted>)');
  const base = {
    diag: { context: 'Ctx token=1', error: 'Boom' },
    rtcSummary: 'rxBytes=1',
    userAgent: 'UA',
    href: 'https://host/display/1?token=secret',
    host: { platform: 'macos', version: '1.2' },
    prefs: { codec: 'auto', fps: 60, dataSaver: true },
    session: null,
    connStates: { ice: 'new', conn: 'none' },
  };
  const english = troubleshoot.composeTroubleshootPrompt({ ...base, language: 'en' });
  assert.equal(
    english,
    'Troubleshoot this issue:\nPlatform: Web Viewer (UA)\nVersion: 1.2\nContext: Ctx token=<redacted>\nError: Boom\n' +
      'Status: url=https://host/display/1?token=<redacted>, hostPlatform=macos, ice=new, conn=none, codec=auto, fps=60, mode=dataSaver, rxBytes=1',
  );
  assert.doesNotMatch(english, /https?:\/\/(?!host\/)/);
  assert.match(troubleshoot.composeTroubleshootPrompt({ ...base, language: 'zh-Hant' }), /^排查以下问题：\n平台: /);
});

test('network paths read as Direct or DERP', () => {
  assert.equal(describeNetworkPath('direct'), 'Direct');
  assert.equal(describeNetworkPath('relay:fra'), 'DERP (fra)');
  assert.equal(describeNetworkPath('relay: '), 'DERP');
  assert.equal(describeNetworkPath('other'), '');
  assert.equal(describeNetworkPath(''), '');
});

test('preferences fill defaults and migrate records from before Data Saver', () => {
  assert.deepEqual(prefs.resolvePrefs({}), { ...prefs.PREF_DEFAULTS });
  assert.equal(prefs.resolvePrefs({ maxBitrate: 6 }).dataSaver, true);
  assert.equal(prefs.resolvePrefs({ maxBitrate: '1' }).dataSaver, true);
  assert.equal(prefs.resolvePrefs({ fps: 30 }).dataSaver, true);
  assert.equal(prefs.resolvePrefs({ fps: 60, maxBitrate: 20 }).dataSaver, false);
  assert.equal(prefs.resolvePrefs({ dataSaver: 0, fps: 30 }).dataSaver, false);
  assert.equal(prefs.resolvePrefs({ codec: 'H265', hud: true }).codec, 'H265');
  // "Mouse off" stored before the pad had its own switch keeps the pointer and hides the pad.
  assert.deepEqual(
    [prefs.resolvePrefs({ touch: 'direct' }).touch, prefs.resolvePrefs({ touch: 'direct' }).pad],
    ['trackpad', false],
  );
  assert.equal(prefs.resolvePrefs({ touch: 'direct', pad: true }).touch, 'direct');
  const store = new Map();
  globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
  prefs.storePrefs('d1', { codec: 'H264' });
  assert.equal(store.get('polter.display.d1'), '{"codec":"H264"}');
  assert.deepEqual(prefs.readStoredPrefs('d1'), { codec: 'H264' });
  store.set('polter.display.d2', 'not json');
  assert.deepEqual(prefs.readStoredPrefs('d2'), {});
});

test('refresh rates snap to 60/90/120 and cap the frame rate choices', () => {
  assert.deepEqual([59, 81.9, 82, 109, 110, 144].map(refresh.snapRefreshRate), [60, 60, 90, 90, 120, 120]);
  assert.deepEqual(refresh.frameRateChoices(120, 60), [30, 60]);
  assert.deepEqual(refresh.frameRateChoices(undefined, 120), [30, 60]);
  assert.deepEqual(refresh.frameRateChoices(144, 120), [30, 60, 90, 120]);
  assert.deepEqual(refresh.streamProfile({ dataSaver: true }, [30, 60]), { fps: 30, maxBitrateMbps: 3 });
  assert.deepEqual(refresh.streamProfile({ dataSaver: false }, [30, 60, 90]), { fps: 90, maxBitrateMbps: null });
  assert.deepEqual(refresh.streamProfile(null, []), { fps: 60, maxBitrateMbps: null });
});
