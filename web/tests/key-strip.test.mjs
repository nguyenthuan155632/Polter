import test from 'node:test';
import assert from 'node:assert/strict';
import { MODIFIERS, clipboardChords } from '../src/ui/touch-controls/key-strip.js';

test('the key strip names the modifiers of the host keyboard', () => {
  const labels = (platform) => MODIFIERS[platform].map(([, label]) => label);
  assert.deepEqual(labels('windows'), ['Ctrl', 'Win', 'Alt', 'Shift']);
  assert.deepEqual(labels('linux'), ['Ctrl', 'Super', 'Alt', 'Shift']);
  assert.deepEqual(labels('macos'), ['Ctrl', '⌥', '⌘', '⇧']);
});

test('copy and paste use Ctrl on Linux and Windows hosts and Command on a Mac', () => {
  for (const platform of ['windows', 'linux']) {
    assert.deepEqual(clipboardChords(platform), [
      ['ControlLeft', 'KeyC', '^C'],
      ['ControlLeft', 'KeyV', '^V'],
    ]);
  }
  assert.deepEqual(clipboardChords('macos'), [
    ['MetaLeft', 'KeyC', '⌘C'],
    ['MetaLeft', 'KeyV', '⌘V'],
  ]);
});
