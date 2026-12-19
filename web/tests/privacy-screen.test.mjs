import assert from 'node:assert/strict';
import test from 'node:test';

const { createPrivacyScreen } = await import('../src/app/privacy-screen.js');
const { PREF_DEFAULTS, resolvePrefs } = await import('../src/app/preferences.js');
const { t } = await import('../src/i18n/translate.js');

/** A privacy screen on a fake host that logs requests and refuses them while `refusing`. */
function rig({ offered = true, privacy = false, session = 'S1' } = {}) {
  const world = {
    host: { privacyScreen: offered },
    prefs: { ...PREF_DEFAULTS, privacy },
    session: session ? { id: session } : null,
    sent: [],
    saves: 0,
    toasts: [],
    refusing: false,
  };
  const screen = createPrivacyScreen({
    getHost: () => world.host,
    getPrefs: () => world.prefs,
    getSession: () => world.session,
    save: () => (world.saves += 1),
    showToast: (text) => world.toasts.push(text),
    request: async (path, method, body) => {
      world.sent.push([path, method, body]);
      if (world.refusing) throw Object.assign(new Error('refused'), { status: 404 });
      return { on: body.on };
    },
  });
  return { world, screen };
}

test('the privacy screen is off by default and kept per display', () => {
  assert.equal(PREF_DEFAULTS.privacy, false);
  assert.equal(resolvePrefs({}).privacy, false);
  assert.equal(resolvePrefs({ privacy: true }).privacy, true);
});

test('it is offered only where the host says it can hide its screen', () => {
  assert.equal(rig().screen.offered(), true);
  assert.equal(rig({ offered: false }).screen.offered(), false);
  const { world, screen } = rig();
  world.host = { platform: 'linux' };
  assert.equal(screen.offered(), false);
});

test('every new session is asked to hide the screen while the preference is on', async () => {
  const { world, screen } = rig({ privacy: true });
  await screen.sessionStarted('S1');
  await screen.sessionStarted('S/2');
  assert.deepEqual(world.sent, [
    ['/api/sessions/S1/privacy', 'POST', { on: true }],
    ['/api/sessions/S%2F2/privacy', 'POST', { on: true }],
  ]);
});

test('a new session is left alone when the preference is off or the host cannot hide', async () => {
  const off = rig();
  await off.screen.sessionStarted('S1');
  assert.deepEqual(off.world.sent, []);
  const unable = rig({ offered: false, privacy: true });
  await unable.screen.sessionStarted('S1');
  assert.deepEqual(unable.world.sent, []);
});

test('a refused start is told only while that session is still the live one', async () => {
  const { world, screen } = rig({ privacy: true });
  world.refusing = true;
  await screen.sessionStarted('S1');
  assert.deepEqual(world.toasts, [t('stream.privacyFailed')]);
  world.session = { id: 'S2' };
  await screen.sessionStarted('S1');
  assert.equal(world.toasts.length, 1);
});

test('a choice reaches the live session before it is kept', async () => {
  const { world, screen } = rig();
  assert.equal(await screen.choose(true), true);
  assert.deepEqual(world.sent, [['/api/sessions/S1/privacy', 'POST', { on: true }]]);
  assert.equal(world.prefs.privacy, true);
  assert.equal(world.saves, 1);
  assert.equal(await screen.choose(false), true);
  assert.deepEqual(world.sent.at(-1)[2], { on: false });
  assert.equal(world.prefs.privacy, false);
});

test('a refused choice is told and leaves the preference as it was', async () => {
  const { world, screen } = rig();
  world.refusing = true;
  assert.equal(await screen.choose(true), false);
  assert.equal(world.prefs.privacy, false);
  assert.equal(world.saves, 0);
  assert.deepEqual(world.toasts, [t('stream.privacyFailed')]);
});

test('without a live session a choice is only kept, for the next session', async () => {
  const { world, screen } = rig({ session: null });
  assert.equal(await screen.choose(true), true);
  assert.deepEqual(world.sent, []);
  assert.equal(world.prefs.privacy, true);
});
