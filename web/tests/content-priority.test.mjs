// Sharp text or smooth motion: the stored choice, the offer, the live change and the
// diagnostics line.
import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.document ??= { documentElement: { lang: 'en' }, getElementById: () => null };
const { PREF_DEFAULTS, choosePriority, contentPriority, resolvePrefs } = await import('../src/app/preferences.js');
const { offerBody } = await import('../src/transport/local-offer.js');
const { priorityDetailLine } = await import('../src/ui/picture-quality.js');
const { t } = await import('../src/i18n/translate.js');

test('sharp text is the default and an unknown stored value falls back to it', () => {
  assert.equal(PREF_DEFAULTS.priority, 'text');
  assert.equal(resolvePrefs({}).priority, 'text');
  assert.equal(resolvePrefs({ priority: 'motion' }).priority, 'motion');
  assert.equal(resolvePrefs({ priority: 'speed' }).priority, 'text');
  assert.equal(resolvePrefs({ priority: 7 }).priority, 'text');
  assert.equal(contentPriority(null), 'text');
  assert.equal(contentPriority({}), 'text');
});

test('the offer asks for the stored priority', () => {
  const body = (prefs) => offerBody({ sdp: 'v=0', display: { id: '1' }, prefs: { fps: 60, codec: 'auto', ...prefs }, codec: {} });
  assert.equal(body({}).priority, 'text');
  assert.equal(body({ priority: 'text' }).priority, 'text');
  assert.equal(body({ priority: 'motion' }).priority, 'motion');
  assert.equal(body({ priority: 'other' }).priority, 'text');
});

test('a new choice is stored and sent to the running session without other settings', () => {
  const prefs = resolvePrefs({});
  assert.deepEqual(choosePriority(prefs, 'motion'), { priority: 'motion' });
  assert.equal(prefs.priority, 'motion');
  assert.equal(choosePriority(prefs, 'motion'), null, 'already in force: nothing to send');
  assert.deepEqual(choosePriority(prefs, 'text'), { priority: 'text' });
  assert.equal(prefs.priority, 'text');
  assert.equal(choosePriority(prefs, 'speed'), null);
  assert.equal(prefs.priority, 'text');
  assert.equal(choosePriority(null, 'motion'), null);
});

test('the diagnostics show the priority the host reports', () => {
  assert.equal(priorityDetailLine({ contentPriority: 'text' }), t('stream.sharpText'));
  assert.equal(priorityDetailLine({ contentPriority: 'motion' }), t('stream.smoothMotion'));
  assert.equal(priorityDetailLine({ captureStep: 0 }), '', 'older hosts: the row stays hidden');
  assert.equal(priorityDetailLine({ contentPriority: 'other' }), '');
  assert.equal(priorityDetailLine(null), '');
});
