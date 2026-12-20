import assert from 'node:assert/strict';
import test from 'node:test';

// A stand-in for the page: elements that keep their children and text, and a fetch that
// answers the hub's two reads.
class Element {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.attributes = {};
    this.className = '';
    this.textContent = '';
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this.attributes[name] = value; }
  contains() { return false; }
  matches() { return false; }
  querySelectorAll() { return []; }
  /** Every element under this one, this one first. */
  all() { return [this, ...this.children.flatMap((child) => child.all())]; }
}

const root = new Element('main');
const autostart = { enabled: true, available: true };
const requests = [];
const status = {
  name: 'desk',
  platform: 'linux',
  connections: 2,
  url: null,
  networkError: 'Set up Tailscale to continue.',
  soundProblem: 'PulseAudio is not running.',
  launchAtLogin: true,
  screenRecording: false,
  screenSharing: { state: 'waiting', seconds: 2 },
  displays: [{ name: 'screen', width: 1280, height: 720, pixelWidth: 1280, pixelHeight: 720 }],
  direct: {
    enabled: true,
    port: 7444,
    addresses: [{ label: 'LAN · 10.0.0.5', url: 'http://10.0.0.5:7444', shareUrl: 'http://10.0.0.5:7444/?token=t' }],
  },
  wakeablePeers: [{ name: 'nas', mac: 'aa:bb:cc:dd:ee:ff' }],
};

test('the hub page shows the share links, the problems, the devices and the displays', async () => {
  globalThis.document = {
    documentElement: {},
    activeElement: null,
    getElementById: (id) => (id === 'hub' ? root : null),
    createElement: (tag) => new Element(tag),
    querySelectorAll: () => [],
  };
  globalThis.window = { addEventListener() {} };
  globalThis.location = { href: 'http://127.0.0.1:17581/hub' };
  globalThis.fetch = async (path, init) => {
    requests.push({ path, method: init?.method ?? 'GET', body: init?.body });
    if (path === '/api/autostart' && init?.method === 'POST') autostart.enabled = JSON.parse(init.body).enabled;
    const answers = {
      '/api/status': status,
      '/api/peers': { peers: [{ name: 'laptop', online: true, url: 'https://laptop.ts.net:7443' }] },
      '/api/autostart': autostart,
    };
    return { ok: true, status: 200, text: async () => JSON.stringify(answers[path]) };
  };
  // The page refreshes on a timer, which would keep the test running.
  const { setInterval } = globalThis;
  globalThis.setInterval = () => 0;
  try {
    await import('../src/hub/main.js');
  } finally {
    globalThis.setInterval = setInterval;
  }
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.deepEqual(requests.map((request) => request.path), ['/api/status', '/api/peers', '/api/autostart']);
  const nodes = root.all();
  const texts = nodes.map((node) => node.textContent).filter(Boolean);
  assert.ok(texts.includes('desk'));
  assert.ok(texts.includes('2 connected'));
  assert.ok(texts.includes('PulseAudio is not running.'));
  assert.ok(texts.includes('Set up Tailscale to continue.'));
  assert.ok(texts.includes('http://10.0.0.5:7444/?token=t'));
  assert.ok(texts.includes('screen · 1280 × 720'));
  assert.ok(texts.includes('laptop'));
  assert.ok(texts.includes('nas'));
  const qr = nodes.find((node) => node.tag === 'img');
  assert.equal(qr.src, '/api/qr?text=http%3A%2F%2F10.0.0.5%3A7444%2F%3Ftoken%3Dt');
  const open = nodes.find((node) => node.tag === 'a');
  assert.equal(open.href, 'https://laptop.ts.net:7443');
  const port = nodes.find((node) => node.tag === 'input' && node.value !== undefined && !node.type);
  assert.equal(port.value, 7444);
  assert.ok(texts.includes('Screen sharing is waiting: someone at this computer must accept the request shown on its screen'));
  const boxes = () => root.all().filter((node) => node.tag === 'input' && node.type === 'checkbox');
  assert.deepEqual(boxes().map((box) => [box.checked, Boolean(box.disabled)]), [[true, false], [true, false]]);
});

test('the start at login switch turns it off, and is disabled with the reason without the user service', async () => {
  const boxes = () => root.all().filter((node) => node.tag === 'input' && node.type === 'checkbox');
  requests.length = 0;
  const login = boxes()[1];
  login.checked = false;
  await login.onchange();
  const post = requests.find((request) => request.method === 'POST');
  assert.equal(post.path, '/api/autostart');
  assert.deepEqual(JSON.parse(post.body), { enabled: false });
  assert.deepEqual(boxes().map((box) => [box.checked, Boolean(box.disabled)])[1], [false, false]);

  autostart.available = false;
  autostart.reason = 'the polter.service user service is not installed';
  await boxes()[0].onchange();
  const after = boxes()[1];
  assert.equal(after.disabled, true);
  const texts = root.all().map((node) => node.textContent);
  assert.ok(texts.includes('Start at login needs the polter user service, which comes with the Polter package'));
  assert.ok(root.all().some((node) => node.title === 'the polter.service user service is not installed'));
});
