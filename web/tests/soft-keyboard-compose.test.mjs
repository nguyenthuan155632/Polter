// Composing keyboards: what the host receives while words are being composed, against a model
// of the host's text that applies each text message and Backspace.
import test from 'node:test';
import assert from 'node:assert/strict';
import { attachTextSink, composesLive, textDifference, userCharacters } from '../src/input/soft-keyboard.js';

const SENTINEL = '​';
const tick = () => new Promise((resolve) => setTimeout(resolve, 2));

/**
 * A text sink driven like a browser: `compose(word)` is one keystroke of a composition,
 * `commit(text, order)` ends it the Chrome way (last input before compositionend) or the
 * Safari way (compositionend, then a plain input), `plain(text)` is an edit without one.
 * `host` is the host's text; every message is also kept in `messages`.
 */
function keyboard({ sticky = [], languages } = {}) {
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  if (languages) Object.defineProperty(globalThis, 'navigator', { value: { languages }, configurable: true });
  const sink = new EventTarget();
  sink.value = '';
  sink.setSelectionRange = () => {};
  sink.focus = () => {};
  const page = { host: '', messages: [], sink, committed: '' };
  const keys = {
    sticky: new Set(sticky),
    flagsWith: () => 0,
    tap(code) {
      page.messages.push(`<${code}>`);
      if (code === 'Backspace') page.host = userCharacters(page.host).slice(0, -1).join('');
      else if (code === 'Enter') page.host += '\n';
      else page.host += `<${code}>`;
    },
    releaseSticky() {
      keys.sticky.clear();
    },
  };
  const typing = attachTextSink({
    stage: { focus() {} },
    textSink: sink,
    keys,
    queue: {
      post(message) {
        page.messages.push(message.text);
        page.host += message.text;
      },
    },
  });
  if (saved) Object.defineProperty(globalThis, 'navigator', saved);
  typing.open();
  const fire = (type, fields = {}) => {
    const event = new Event(type, { cancelable: true });
    Object.assign(event, fields);
    sink.dispatchEvent(event);
    return event;
  };
  // The field: what was committed since the last reset (the field may have been emptied), then the word.
  const show = (word) => {
    const base = sink.value.startsWith(SENTINEL) ? page.committed : '';
    sink.value = SENTINEL + base + word;
  };
  Object.assign(page, {
    keys,
    typing,
    fire,
    start() {
      page.committed = sink.value.startsWith(SENTINEL) ? sink.value.slice(1) : sink.value;
      fire('compositionstart');
    },
    compose(word) {
      fire('beforeinput', { isComposing: true, inputType: 'insertCompositionText' });
      show(word);
      fire('input', { isComposing: true, inputType: 'insertCompositionText' });
    },
    async commit(word, order = 'chrome') {
      if (order === 'chrome') {
        show(word);
        fire('input', { isComposing: true, inputType: 'insertCompositionText' });
        fire('compositionend');
      } else {
        fire('compositionend');
        fire('beforeinput', { isComposing: false, inputType: 'insertFromComposition' });
        show(word);
        fire('input', { isComposing: false, inputType: 'insertFromComposition' });
      }
      await tick();
    },
    /** A plain insertion after the committed text (a space, a digit). */
    plain(text, inputType = 'insertText') {
      const before = fire('beforeinput', { isComposing: false, inputType });
      if (before.defaultPrevented) return;
      sink.value += text;
      fire('input', { isComposing: false, inputType });
    },
    /** Replaces the whole field text, as a suggestion or autocorrect does. */
    replace(text, inputType = 'insertReplacementText') {
      fire('beforeinput', { isComposing: false, inputType });
      sink.value = SENTINEL + text;
      fire('input', { isComposing: false, inputType });
    },
    /** Types `steps` (the word as shown after each key) as one composition and commits it. */
    async word(steps, { order = 'chrome', then = ' ' } = {}) {
      page.start();
      for (const step of steps) {
        page.compose(step);
        await tick();
      }
      await page.commit(steps.at(-1), order);
      if (then) page.plain(then);
    },
    letters: () => page.messages.filter((m) => !m.startsWith('<')).join(''),
    backspaces: () => page.messages.filter((m) => m === '<Backspace>').length,
  });
  return page;
}

const TELEX = {
  tieng: ['t', 'ti', 'tie', 'tiê', 'tiế', 'tiến', 'tiếng'],
  viet: ['V', 'Vi', 'Vie', 'Viê', 'Viêt', 'Việt'],
  duong: ['d', 'đ', 'đu', 'đuo', 'đươ', 'đươn', 'đương', 'đường'],
  nguoi: ['n', 'ng', 'ngu', 'nguo', 'ngươ', 'ngươi', 'người'],
};
const VNI = {
  tieng: ['t', 'ti', 'tie', 'tiê', 'tiên', 'tiêng', 'tiếng'],
  duong: ['d', 'đ', 'đu', 'đuo', 'đươ', 'đươn', 'đương', 'đường'],
};

test('textDifference erases the fewest whole characters, in NFC', () => {
  assert.deepEqual(textDifference('tie', 'tiê'), { erase: 1, type: 'ê' });
  assert.deepEqual(textDifference('Viêt', 'Việt'), { erase: 2, type: 'ệt' });
  assert.deepEqual(textDifference('tiê', 'tiê'), { erase: 0, type: '' }, 'decomposed equals composed');
  assert.deepEqual(textDifference('a👨‍👩', 'a👨‍👩‍👧'), { erase: 1, type: '👨‍👩‍👧' }, 'an emoji sequence is one character');
  assert.deepEqual(textDifference('x', 'x́'), { erase: 1, type: 'x́' }, 'a mark never travels alone');
  assert.deepEqual(textDifference('', '😀'), { erase: 0, type: '😀' });
});

test('the script of the composing word decides whether it goes out as typed', () => {
  assert.equal(composesLive('tiê', false), true);
  assert.equal(composesLive('tie', false), false);
  assert.equal(composesLive('tie', true), true);
  assert.equal(composesLive('か', true), false);
  assert.equal(composesLive('한', true), false);
  assert.equal(composesLive('你好nihao', true), false);
  assert.equal(composesLive('lü', false), false, 'pinyin ü does not switch it on');
});

test('Gboard Telex: letters reach the host as they are typed, each word exactly once', async () => {
  const page = keyboard({ languages: ['vi-VN'] });
  page.start();
  for (const [index, step] of TELEX.tieng.entries()) {
    page.compose(step);
    await tick();
    assert.equal(page.host, TELEX.tieng[index], `after ${step}`);
  }
  await page.commit('tiếng');
  page.plain(' ');
  await page.word(TELEX.viet, { then: '' });
  assert.equal(page.host, 'tiếng Việt');
  // Only in-place changes cost a Backspace: ê, ế (tiếng); ê, ệ+t (Việt).
  assert.equal(page.backspaces(), 2 + 1 + 2);
});

for (const order of ['chrome', 'safari']) {
  test(`Telex and VNI words, ${order} event order: đường, người, tiếng`, async () => {
    const page = keyboard({ languages: ['vi'] });
    await page.word(TELEX.duong, { order });
    await page.word(TELEX.nguoi, { order });
    await page.word(VNI.tieng, { order });
    await page.word(VNI.duong, { order, then: '' });
    assert.equal(page.host, 'đường người tiếng đường');
    assert.equal(page.host, page.sink.value.replace(SENTINEL, '').normalize('NFC'));
  });
}

test('a tone placed late in the word and Backspace inside the word', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  for (const step of ['V', 'Vi', 'Vie', 'Viê', 'Viêt', 'Việt', 'Việ', 'Vi', 'Vin', 'Vinh']) {
    page.compose(step);
    await tick();
    assert.equal(page.host, step);
  }
  await page.commit('Vinh');
  assert.equal(page.host, 'Vinh');
});

test('picking a suggestion replaces the word; autocorrect at the space too', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  for (const step of ['n', 'ng', 'ngu', 'nguo']) page.compose(step);
  await tick();
  assert.equal(page.host, 'nguo');
  await page.commit('người');
  page.plain(' ');
  assert.equal(page.host, 'người ');
  page.plain('teh');
  page.replace('người the ');
  assert.equal(page.host, 'người the ');
});

test('fast typing across spaces: the next word starts before the last commit is read', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  for (const step of TELEX.tieng) page.compose(step);
  page.fire('compositionend');
  page.plain(' ');
  page.start();
  page.compose('V');
  page.compose('Vi');
  await tick();
  page.compose('Việ');
  await page.commit('Việt');
  assert.equal(page.host, 'tiếng Việt');
});

test('several composed changes in one task send only the last difference', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  page.compose('t');
  page.compose('ti');
  page.compose('tie');
  page.compose('tiê');
  await tick();
  assert.deepEqual(page.messages, ['tiê']);
});

test('a composition abandoned by blur is not sent again when the keyboard commits it', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  for (const step of ['t', 'ti', 'tiê']) page.compose(step);
  await tick();
  page.fire('blur');
  page.sink.value = SENTINEL + 'tiê';
  page.fire('compositionend');
  page.fire('input', { isComposing: false, inputType: 'insertFromComposition' });
  await tick();
  assert.equal(page.host, 'tiê', 'what was shown stays, once');
  page.fire('focus');
  page.typing.open();
  await page.word(['n', 'nó'], { then: '' });
  assert.equal(page.host, 'tiênó');
});

test('the field is never emptied in mid-composition, even when long', async () => {
  const page = keyboard({ languages: ['vi'] });
  const long = 'x'.repeat(60) + ' ';
  page.plain(long);
  assert.equal(page.sink.value, SENTINEL, 'a long field ending a word is emptied');
  page.start();
  page.compose('a'.repeat(100));
  await tick();
  assert.ok(page.sink.value.length > 100, 'kept while composing');
  await page.commit('a'.repeat(100) + 'b');
  assert.equal(page.sink.value, SENTINEL, 'emptied once the word is committed');
  assert.equal(page.host, long + 'a'.repeat(100) + 'b');
});

test('Enter right after a composed word keeps the word and its order', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  for (const step of TELEX.tieng) page.compose(step);
  page.fire('compositionend');
  const enter = page.fire('beforeinput', { isComposing: false, inputType: 'insertLineBreak' });
  assert.ok(enter.defaultPrevented);
  await tick();
  assert.equal(page.host, 'tiếng\n');
  await page.word(['a'], { then: '' });
  assert.equal(page.host, 'tiếng\na');
});

test('a letter composed with sticky modifiers latched is still a shortcut', async () => {
  const page = keyboard({ languages: ['vi'], sticky: ['MetaLeft'] });
  page.start();
  page.compose('c');
  await tick();
  assert.deepEqual(page.messages, [], 'held while modifiers are latched');
  await page.commit('c');
  assert.deepEqual(page.messages, ['<KeyC>']);
  assert.equal(page.sink.value, SENTINEL);
});

test('a strip key or modifier first sends what is being composed', async () => {
  const page = keyboard({ languages: ['vi'] });
  page.start();
  page.compose('tiê');
  page.typing.flush();
  page.keys.tap('Tab');
  await tick();
  assert.deepEqual(page.messages, ['tiê', '<Tab>']);
});

test('recomposing an earlier word sends the change from the first difference', async () => {
  const page = keyboard({ languages: ['vi'] });
  await page.word(TELEX.tieng);
  await page.word(TELEX.viet);
  // The caret goes back into "Việt"; the keyboard recomposes it as "Viết".
  page.fire('compositionstart');
  page.sink.value = SENTINEL + 'tiếng Viết ';
  page.fire('input', { isComposing: true, inputType: 'insertCompositionText' });
  await tick();
  page.fire('compositionend');
  await tick();
  assert.equal(page.host, 'tiếng Viết ');
});

test('plain words of an English viewer go out from their first letter', async () => {
  const page = keyboard({ languages: ['en-GB', 'en-US'] });
  page.start();
  page.compose('f');
  page.compose('fd');
  await tick();
  assert.equal(page.host, 'fd', 'a word that never ends is not held back');
  await page.commit('fd');
  page.plain(' ');
  page.start();
  page.compose('c');
  await tick();
  assert.equal(page.host, 'fd c');
});

test('a Japanese viewer\'s plain letters wait until an accented letter shows a live script', async () => {
  const page = keyboard({ languages: ['ja-JP', 'en-US'] });
  page.start();
  page.compose('t');
  page.compose('ti');
  await tick();
  assert.deepEqual(page.messages, [], 'nothing shows it is a live script yet');
  page.compose('tiê');
  await tick();
  assert.equal(page.host, 'tiê', 'an accented letter sends what was held');
  await page.commit('tiếng');
  page.plain(' ');
  page.start();
  page.compose('c');
  await tick();
  assert.equal(page.host, 'tiếng c', 'later words go out from their first letter');
});

test('Japanese and Chinese keyboards keep today\'s behaviour: only the committed text', async () => {
  const japanese = keyboard({ languages: ['ja-JP'] });
  await japanese.word(['k', 'か', 'かn', 'かん', 'かんj', 'かんじ', '漢字'], { then: '' });
  assert.deepEqual(japanese.messages, ['漢字']);
  const chinese = keyboard({ languages: ['zh-CN'] });
  await chinese.word(['n', 'ni', 'nih', 'niha', 'nihao', '你好'], { then: '' });
  assert.deepEqual(chinese.messages, ['你好']);
  const korean = keyboard({ languages: ['ko'] });
  await korean.word(['ㅎ', '하', '한'], { then: '' });
  assert.deepEqual(korean.messages, ['한']);
});

test('switching from Vietnamese to Japanese ends with the right text', async () => {
  const page = keyboard({ languages: ['vi'] });
  await page.word(TELEX.tieng);
  await page.word(['k', 'か', 'かん', '漢'], { then: '' });
  assert.equal(page.host, 'tiếng 漢');
  await page.word(['k', 'き'], { then: '' });
  assert.ok(!page.messages.slice(-1)[0].includes('k'), 'romaji is not shown once the script is known');
  assert.equal(page.host, 'tiếng 漢き');
});

test('a commit read while the next word is composing never empties the field under it', async () => {
  const page = keyboard({ languages: ['vi'] });
  const long = 'a'.repeat(100);
  page.start();
  page.compose(long);
  page.fire('compositionend');
  // The next composition starts before the commit is read; the commit then sees a long field.
  page.start();
  page.compose('b');
  await tick();
  assert.ok(page.sink.value.includes(long), 'the field keeps the text the keyboard works on');
  await page.commit('bc');
  assert.equal(page.host, long + 'bc');
  assert.equal(page.messages.filter((m) => m.includes(long)).length, 1, 'the long word went out once');
});
