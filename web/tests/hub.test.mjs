import assert from 'node:assert/strict';
import test from 'node:test';

const { approvalOf, displayLine, loginSwitch, portFrom, problemsOf, qrSource, shareLinks, sortedPeers } = await import('../src/hub/hub-model.js');
const { HUB_PATH, sameDeviceStep } = await import('../src/app/same-device.js');
const { modeOf } = await import('../src/app/view.js');
const { soundProblemOf } = await import('../src/app/audio-toggle.js');

test('the share links are the Tailscale link and one per direct address', () => {
  const status = {
    url: 'https://desk.tail.ts.net:7443',
    direct: {
      enabled: true,
      port: 9443,
      addresses: [
        { interface: 'eth0', label: 'Ethernet', url: 'http://10.0.0.2:9443', shareUrl: 'http://10.0.0.2:9443/?token=abc' },
        { interface: 'wg0', address: '10.9.0.1', url: 'http://10.9.0.1:9443' },
      ],
    },
  };
  assert.deepEqual(shareLinks(status), {
    tailscale: 'https://desk.tail.ts.net:7443',
    tailscaleProblem: null,
    directOn: true,
    direct: [
      { label: 'Ethernet', url: 'http://10.0.0.2:9443/?token=abc' },
      { label: 'wg0', url: 'http://10.9.0.1:9443' },
    ],
    directError: null,
    port: 9443,
    noInterface: false,
  });
  const off = shareLinks({ networkError: 'Tailscale is not running.', direct: { enabled: false, port: 9443, addresses: [{ url: 'x' }] } });
  assert.equal(off.tailscale, null);
  assert.equal(off.tailscaleProblem, 'Tailscale is not running.');
  assert.deepEqual(off.direct, []);
  assert.equal(shareLinks({ direct: { enabled: true, addresses: [] } }).noInterface, true);
  assert.equal(shareLinks(undefined).directOn, false);
});

test('the host problems are listed in a fixed order, empty ones left out', () => {
  assert.deepEqual(problemsOf({ clipboardProblem: 'no xclip', videoProblem: 'no encoder', soundProblem: '' }), [
    ['videoProblem', 'no encoder'],
    ['clipboardProblem', 'no xclip'],
  ]);
  assert.deepEqual(problemsOf(null), []);
});

test('a direct port is 1024 to 65535 and not one the host uses itself', () => {
  assert.equal(portFrom(' 9443 '), 9443);
  assert.equal(portFrom('65535'), 65535);
  for (const bad of ['1023', '65536', '7443', '17581', '80', 'abc', '9443.5', '', undefined]) assert.equal(portFrom(bad), null, bad);
});

test('QR codes, peers and display lines', () => {
  assert.equal(qrSource('http://a/?token=x&y'), '/api/qr?text=http%3A%2F%2Fa%2F%3Ftoken%3Dx%26y');
  const peers = sortedPeers([
    { name: 'b', online: false, url: 'https://b.ts.net:7443' },
    { name: 'c', online: true, url: 'https://c.ts.net:7443' },
    { name: 'a', online: false, url: 'https://a.ts.net:7443' },
    { name: 'bad', online: true, url: 'javascript:alert(1)' },
  ]);
  assert.deepEqual(peers.map((peer) => peer.name), ['c', 'a', 'b']);
  assert.deepEqual(sortedPeers(null), []);
  assert.equal(displayLine({ name: 'HDMI-1', width: 1920, height: 1080 }), 'HDMI-1 · 1920 × 1080');
  assert.equal(displayLine({ name: 'eDP', width: 1440, height: 900, pixelWidth: 2880, pixelHeight: 1800 }), 'eDP · 2880 × 1800');
});

test('a viewer opened on a Linux host itself goes to the hub; elsewhere it says why it stops', () => {
  assert.deepEqual(sameDeviceStep({ platform: 'linux', localSettings: true }), { go: HUB_PATH });
  assert.deepEqual(sameDeviceStep({ platform: 'linux', localSettings: false }), { say: 'start.sameDeviceHere' });
  assert.deepEqual(sameDeviceStep({ platform: 'macos', localSettings: true }), { say: 'start.sameDevice' });
  assert.deepEqual(sameDeviceStep({ platform: 'windows', localSettings: true }), { say: 'start.sameDevice' });
});

test('a Linux display mode is in device pixels', () => {
  const display = { width: 1920, height: 1080, pixelWidth: 1920, pixelHeight: 1080 };
  assert.deepEqual(modeOf(display, 'linux'), { width: 1920, height: 1080, hiDPI: false });
  assert.deepEqual(modeOf({ width: 1440, height: 900, pixelWidth: 2880, pixelHeight: 1800 }, 'macos'), { width: 1440, height: 900, hiDPI: true });
});

test('the sound problem the host reports', () => {
  assert.equal(soundProblemOf({ soundProblem: 'PulseAudio is not running.' }), 'PulseAudio is not running.');
  assert.equal(soundProblemOf({ soundProblem: '' }), null);
  assert.equal(soundProblemOf(undefined), null);
});

test('start at login can be changed only where the host offers it', () => {
  assert.deepEqual(loginSwitch({ launchAtLogin: true }, null), { checked: true, changeable: false, reason: null });
  assert.deepEqual(loginSwitch({ launchAtLogin: true }, { enabled: false, available: true }), { checked: false, changeable: true, reason: null });
  assert.deepEqual(loginSwitch({}, { enabled: true, available: false, reason: 'no service' }), { checked: true, changeable: false, reason: 'no service' });
});

test('a Linux host waiting for screen sharing approval says someone at the computer must accept', () => {
  assert.equal(approvalOf({ platform: 'linux', screenRecording: false, screenSharing: { state: 'waiting' } }), 'hub.approveNow');
  assert.equal(approvalOf({ platform: 'linux', screenRecording: false, screenSharing: { state: 'idle' } }), 'hub.approveFirst');
  assert.equal(approvalOf({ platform: 'linux', screenRecording: true }), null);
  assert.equal(approvalOf({ platform: 'macos', screenRecording: false }), null);
  assert.equal(approvalOf(null), null);
});
