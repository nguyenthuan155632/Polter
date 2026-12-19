import assert from 'node:assert/strict';
import test from 'node:test';

const { shortcutCode } = await import('../src/input/soft-keyboard.js');

test('a letter, digit or sign typed with a latched modifier names its key', () => {
  assert.equal(shortcutCode('c'), 'KeyC');
  assert.equal(shortcutCode('V'), 'KeyV');
  assert.equal(shortcutCode('7'), 'Digit7');
  // Command with + or = makes text larger, with - smaller.
  assert.equal(shortcutCode('+'), 'Equal');
  assert.equal(shortcutCode('='), 'Equal');
  assert.equal(shortcutCode('-'), 'Minus');
  assert.equal(shortcutCode('['), 'BracketLeft');
  assert.equal(shortcutCode('\\'), 'Backslash');
  assert.equal(shortcutCode(' '), 'Space');
});

test('anything else is typed as text', () => {
  for (const typed of ['', 'ab', 'é', '測', '!', '+=', null, undefined]) assert.equal(shortcutCode(typed), null);
});
