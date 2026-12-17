import test from 'node:test';
import assert from 'node:assert/strict';
import { CommandKeys, commandAsControl, usesCtrlShortcuts } from '../src/input/command-keys.js';
import { CONTROL, META, SHIFT } from '../src/input/keycodes.js';

const on = () => new CommandKeys(() => true);

test('Command shortcuts become Ctrl shortcuts', () => {
  const keys = on();
  assert.deepEqual(keys.translate('down', 'MetaLeft', META), []);
  assert.deepEqual(keys.translate('down', 'KeyC', META), [
    ['down', 'ControlLeft', CONTROL],
    ['down', 'KeyC', CONTROL],
  ]);
  assert.equal(keys.asControl, true);
  assert.deepEqual(keys.translate('up', 'KeyC', META), [['up', 'KeyC', CONTROL]]);
  // A second shortcut while Command stays down keeps using Ctrl.
  assert.deepEqual(keys.translate('down', 'KeyV', META), [['down', 'KeyV', CONTROL]]);
  assert.deepEqual(keys.translate('up', 'KeyV', META), [['up', 'KeyV', CONTROL]]);
  assert.deepEqual(keys.translate('up', 'MetaLeft', 0), [['up', 'ControlLeft', 0]]);
  assert.equal(keys.asControl, false);
});

test('Shift stays with the shortcut, so Cmd+Shift+V is Ctrl+Shift+V in a terminal', () => {
  const keys = on();
  keys.translate('down', 'MetaLeft', META);
  assert.deepEqual(keys.translate('down', 'ShiftLeft', META | SHIFT), [
    ['down', 'MetaLeft', META | SHIFT],
    ['down', 'ShiftLeft', META | SHIFT],
  ]);
  // Shift came first, so this chord is a Super chord; Command released ends it.
  assert.deepEqual(keys.translate('up', 'MetaLeft', SHIFT), [['up', 'MetaLeft', SHIFT]]);

  const ordered = on();
  ordered.translate('down', 'MetaLeft', META);
  assert.deepEqual(ordered.translate('down', 'KeyZ', META | SHIFT), [
    ['down', 'ControlLeft', CONTROL | SHIFT],
    ['down', 'KeyZ', CONTROL | SHIFT],
  ]);
});

test('Super chords and a lone Command tap stay Super', () => {
  const keys = on();
  keys.translate('down', 'MetaLeft', META);
  assert.deepEqual(keys.translate('down', 'Digit1', META), [
    ['down', 'MetaLeft', META],
    ['down', 'Digit1', META],
  ]);
  assert.deepEqual(keys.translate('up', 'Digit1', META), [['up', 'Digit1', META]]);
  assert.deepEqual(keys.translate('up', 'MetaLeft', 0), [['up', 'MetaLeft', 0]]);

  keys.translate('down', 'MetaRight', META);
  assert.deepEqual(keys.translate('down', 'MetaRight', META), []);
  assert.deepEqual(keys.translate('up', 'MetaRight', 0), [
    ['down', 'MetaRight', META],
    ['up', 'MetaRight', 0],
  ]);
});

test('nothing changes when the host does not want it', () => {
  const keys = new CommandKeys(() => false);
  assert.deepEqual(keys.translate('down', 'MetaLeft', META), [['down', 'MetaLeft', META]]);
  assert.deepEqual(keys.translate('down', 'KeyC', META), [['down', 'KeyC', META]]);
  assert.deepEqual(keys.translate('up', 'KeyC', META), [['up', 'KeyC', META]]);
  assert.deepEqual(keys.translate('up', 'MetaLeft', 0), [['up', 'MetaLeft', 0]]);
  assert.equal(commandAsControl(SHIFT), SHIFT);
});

test('Linux and Windows hosts take Ctrl shortcuts, a Mac host Command ones', () => {
  assert.equal(usesCtrlShortcuts('linux'), true);
  assert.equal(usesCtrlShortcuts('windows'), true);
  assert.equal(usesCtrlShortcuts('macos'), false);
  assert.equal(usesCtrlShortcuts(undefined), false);
});
