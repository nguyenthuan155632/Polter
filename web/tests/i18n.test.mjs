import assert from 'node:assert/strict';
import test from 'node:test';

const { PHRASEBOOK, matchLanguage, t } = await import('../src/i18n/translate.js');

const slotsOf = (text) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

test('every language has the same keys and placeholders as English', () => {
  const english = PHRASEBOOK.get('en');
  assert.deepEqual([...PHRASEBOOK.keys()].sort(), ['de', 'en', 'es', 'fr', 'ja', 'ko', 'pt', 'zh-Hans', 'zh-Hant']);
  for (const [tag, phrases] of PHRASEBOOK) {
    assert.deepEqual([...phrases.keys()].sort(), [...english.keys()].sort(), `keys of ${tag}`);
    for (const [key, text] of english) {
      assert.equal(typeof phrases.get(key), 'string', `${tag} ${key}`);
      assert.ok(phrases.get(key).trim(), `${tag} ${key} is empty`);
      assert.deepEqual(slotsOf(phrases.get(key)), slotsOf(text), `placeholders of ${tag} ${key}`);
    }
  }
});

test('language tags resolve to the supported languages', () => {
  assert.equal(matchLanguage('de-AT'), 'de');
  assert.equal(matchLanguage('pt_BR'), 'pt');
  assert.equal(matchLanguage('zh-Hant'), 'zh-Hant');
  assert.equal(matchLanguage('zh-TW'), 'zh-Hant');
  assert.equal(matchLanguage('zh-HK'), 'zh-Hant');
  assert.equal(matchLanguage('zh-CN'), 'zh-Hans');
  assert.equal(matchLanguage('zh'), 'zh-Hans');
  assert.equal(matchLanguage(' ja '), 'ja');
  assert.equal(matchLanguage('nl-NL'), null);
  assert.equal(matchLanguage(''), null);
  assert.equal(matchLanguage(undefined), null);
});

test('t fills placeholders and falls back to the key', () => {
  assert.equal(t('no.such.phrase'), 'no.such.phrase');
  const text = t('files.minutesLeft', { m: 2, s: 5 });
  assert.ok(text.includes('2') && text.includes('5') && !text.includes('{'));
  assert.ok(t('files.inFolder', { name: "a$&b" }).includes('a$&b'));
  assert.ok(t('files.inFolder', {}).includes('{name}'));
});
