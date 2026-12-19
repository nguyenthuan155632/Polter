// The tab strip of a shared terminal window: what it shows and how a tap is marked.
import assert from 'node:assert/strict';
import test from 'node:test';

const { KEYBOARD_ROOM, TITLE_CHARS, TabModel, chipText, readTabs, shortTitle, stripShown } = await import('../src/ui/tab-strip.js');

const tabs = (...titles) => titles.map((title, at) => ({ id: String(at), title, selected: at === 0 }));

test('tabs are read from the host and checked', () => {
  assert.equal(readTabs(undefined), null);
  assert.equal(readTabs({}), null);
  assert.deepEqual(readTabs([]), []);
  assert.deepEqual(
    readTabs([
      { id: '0', title: '✳ claude', selected: true },
      { id: '1', title: 7, selected: true },
      { title: 'no id' },
      { id: '', title: 'empty id' },
      null,
      { id: '2', title: 'logs', selected: 'yes' },
    ]),
    [
      { id: '0', title: '✳ claude', selected: true },
      { id: '1', title: '', selected: false },
      { id: '2', title: 'logs', selected: false },
    ],
  );
  const many = Array.from({ length: 100 }, (_, at) => ({ id: String(at), title: 't' }));
  assert.equal(readTabs(many).length, 64);
});

test('titles keep their start and lose their end', () => {
  assert.equal(shortTitle('zsh', 0), 'zsh');
  assert.equal(shortTitle('  ⠂  claude\tpolter ', 0), '⠂ claude polter');
  const long = '✳ Fix the tab strip in the viewer and test it';
  const short = shortTitle(long, 0);
  assert.ok(Array.from(short).length <= TITLE_CHARS);
  assert.ok(short.startsWith('✳ Fix the tab strip'));
  assert.ok(short.endsWith('…'));
  // Characters outside the basic plane are never cut in half.
  assert.equal(shortTitle('🚀🚀🚀🚀', 0, 3), '🚀🚀…');
  assert.equal(shortTitle('日本語のタイトル', 0, 5), '日本語の…');
  // Without a title the tab is named by its place.
  assert.equal(shortTitle('   ', 2), 'Tab 3');
});

test('the strip shows for a shared window with several tabs only', () => {
  const base = { tabs: tabs('a', 'b'), windowShared: true, locked: false, keyboardOpen: false, viewportHeight: 800 };
  assert.equal(stripShown(base), true);
  assert.equal(stripShown({ ...base, tabs: tabs('a') }), false);
  assert.equal(stripShown({ ...base, tabs: [] }), false);
  assert.equal(stripShown({ ...base, tabs: null }), false);
  // The whole display, or the lock screen in the window's place.
  assert.equal(stripShown({ ...base, windowShared: false }), false);
  assert.equal(stripShown({ ...base, locked: true }), false);
  // The keyboard hides it only where little room is left.
  assert.equal(stripShown({ ...base, keyboardOpen: true }), true);
  assert.equal(stripShown({ ...base, keyboardOpen: true, viewportHeight: KEYBOARD_ROOM - 1 }), false);
  assert.equal(stripShown({ ...base, viewportHeight: 300 }), true);
});

test('the list belongs to its window', () => {
  const model = new TabModel();
  assert.deepEqual(model.shown('7'), []);
  model.fromHost('7', tabs('a', 'b'));
  assert.equal(model.shown('7').length, 2);
  // Another window (a native tab switched to before the host's word on it) shows nothing.
  assert.deepEqual(model.shown('8'), []);
  assert.deepEqual(model.shown(null), []);
  model.fromHost(undefined, tabs('x'));
  assert.equal(model.shown('7').length, 2);
  model.clear();
  assert.deepEqual(model.shown('7'), []);
});

test('a tapped tab is marked at once and settled by the host', () => {
  const model = new TabModel();
  model.fromHost('7', tabs('a', 'b', 'c'));
  model.choose('2');
  const marked = model.shown('7');
  assert.deepEqual(marked.map((tab) => tab.selected), [false, false, true]);
  // A message sent before the switch landed keeps the mark.
  model.fromHost('7', tabs('a', 'b', 'c'));
  assert.deepEqual(model.shown('7').map((tab) => tab.selected), [false, false, true]);
  // The answer settles it, in a native tab's case for the new window.
  model.settle({ window: '9', tabs: [{ id: '0', title: 'a' }, { id: '1', title: 'b' }, { id: '2', title: 'c', selected: true }] });
  assert.equal(model.pending, null);
  assert.deepEqual(model.shown('9').map((tab) => tab.selected), [false, false, true]);
});

test('a failed switch puts the host list back', () => {
  const model = new TabModel();
  model.fromHost('7', tabs('a', 'b'));
  model.choose('1');
  model.settle(null);
  assert.deepEqual(model.shown('7').map((tab) => tab.selected), [true, false]);
  // A mark for a tab that is gone from the list is not shown.
  model.choose('5');
  assert.deepEqual(model.shown('7').map((tab) => tab.selected), [true, false]);
});

test('a turning glyph at the start of a title shows as a steady dot', () => {
  assert.equal(chipText('◐ Video quality', 0), '● Video quality');
  assert.equal(chipText('◑ Video quality', 0), '● Video quality');
  assert.equal(chipText('⠋ building', 0), '● building');
  assert.equal(chipText('✳ Nyx app icon', 1), '✳ Nyx app icon');
  assert.equal(chipText('zsh', 0), 'zsh');
  assert.equal(chipText('', 1), 'Tab 2');
});
