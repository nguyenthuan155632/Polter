import test from 'node:test';
import assert from 'node:assert/strict';
import { attachTextSink, textChunks } from '../src/input/soft-keyboard.js';

function makeSink() {
  const sink = new EventTarget();
  sink.value = '';
  sink.setSelectionRange = () => {};
  sink.focus = () => {};
  return sink;
}

function setup() {
  const sent = [];
  const textSink = makeSink();
  const keyboard = attachTextSink({
    stage: { focus() {} },
    textSink,
    keys: {
      sticky: new Set(),
      flagsWith: () => 0,
      tap: (code) => sent.push(`<${code}>`),
      releaseSticky() {},
    },
    queue: { post: (message) => sent.push(message.text) },
  });
  keyboard.open();
  const type = (value, composing = false) => {
    textSink.value = '​' + value;
    const event = new Event('input');
    event.isComposing = composing;
    textSink.dispatchEvent(event);
  };
  return { sent, textSink, type };
}

test('an input method rewriting the word sends only the difference', () => {
  const { sent, type } = setup();
  type('c');
  type('co');
  type('có');
  type('có ');
  type('có v');
  type('có ve');
  type('có vẻ');
  assert.deepEqual(sent, ['c', 'o', '<Backspace>', 'ó', ' ', 'v', 'e', '<Backspace>', 'ẻ']);
});

test('a word recommitted whole is not sent twice', () => {
  const { sent, type } = setup();
  type('do');
  type('do ');
  assert.deepEqual(sent, ['do', ' ']);
});

test('deleting in the field sends Backspace, and the emptied field gets its sentinel back', () => {
  const { sent, textSink, type } = setup();
  type('ab');
  type('a');
  type('');
  assert.deepEqual(sent, ['ab', '<Backspace>', '<Backspace>']);
  assert.equal(textSink.value, '​');
});

test('a long field is emptied at a word boundary and typing continues', () => {
  const { sent, textSink, type } = setup();
  const long = 'x'.repeat(50) + ' ';
  type(long);
  assert.equal(textSink.value, '​');
  type('y');
  assert.deepEqual(sent, [long, 'y']);
});

test('a plain composed word goes out as it is typed, and once', () => {
  const { sent, textSink, type } = setup();
  type('la', true);
  type('lan', true);
  return new Promise((resolve) => setTimeout(() => {
    assert.deepEqual(sent, ['lan'], 'sent before the word ends');
    textSink.dispatchEvent(new Event('compositionend'));
    setTimeout(() => {
      assert.deepEqual(sent, ['lan'], 'the commit sends nothing again');
      resolve();
    }, 5);
  }, 5));
});

test('long text is split into messages of at most 1024 code units, never inside a surrogate pair', () => {
  assert.deepEqual([...textChunks('')], []);
  assert.deepEqual([...textChunks('abc')], ['abc']);
  assert.deepEqual([...textChunks('a'.repeat(1024))], ['a'.repeat(1024)]);
  assert.deepEqual([...textChunks('a'.repeat(1025))], ['a'.repeat(1024), 'a']);
  // The pair would straddle the limit, so it moves whole into the next message.
  const straddling = 'a'.repeat(1023) + '😀' + 'b';
  assert.deepEqual([...textChunks(straddling)], ['a'.repeat(1023), '😀b']);
  const emoji = '😀'.repeat(1500);
  const pieces = [...textChunks(emoji)];
  assert.deepEqual(pieces.map((piece) => piece.length), [1024, 1024, 952]);
  assert.equal(pieces.join(''), emoji);

  const { sent, type } = setup();
  type(straddling);
  assert.deepEqual(sent, ['a'.repeat(1023), '😀b']);
});

test('Enter puts the keyboard away, unless a modifier is latched', async () => {
  const { attachTextSink } = await import('../src/input/soft-keyboard.js');
  const savedDocument = globalThis.document;
  const press = (sticky) => {
    const sink = new EventTarget();
    sink.value = '';
    sink.setSelectionRange = () => {};
    sink.focus = () => {};
    globalThis.document = { activeElement: sink };
    let stageFocused = 0;
    const taps = [];
    const keys = {
      sticky: new Set(sticky),
      flagsWith: () => 0,
      tap: (code) => taps.push(code),
      releaseSticky() {},
    };
    attachTextSink({ stage: { focus: () => (stageFocused += 1) }, textSink: sink, keys, queue: { post() {} } });
    const event = new Event('beforeinput', { cancelable: true });
    Object.assign(event, { isComposing: false, inputType: 'insertLineBreak' });
    sink.dispatchEvent(event);
    return { taps, stageFocused };
  };
  try {
    assert.deepEqual(press([]), { taps: ['Enter'], stageFocused: 1 });
    assert.deepEqual(press(['ShiftLeft']), { taps: ['Enter'], stageFocused: 0 });
  } finally {
    globalThis.document = savedDocument;
  }
});
