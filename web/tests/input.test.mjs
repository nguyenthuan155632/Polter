import test from 'node:test';
import assert from 'node:assert/strict';
import { createInputSender } from '../src/input/channel-sender.js';
import { createInputController } from '../src/input/controller.js';
import { trackpadAcceleration } from '../src/input/touch-pointer.js';
import { installTouchControls } from '../src/ui/touch-controls/index.js';

function createStageHarness(extraOpts = {}) {
  const listeners = new Map();
  const windowListeners = new Map();
  const add = (map, type, fn) => {
    if (!map.has(type)) map.set(type, new Set());
    map.get(type).add(fn);
  };
  const emit = (map, type, event) => {
    for (const fn of map.get(type) ?? []) fn(event);
  };

  globalThis.window = {
    innerWidth: 1280,
    innerHeight: 720,
    addEventListener: (type, fn) => add(windowListeners, type, fn),
    removeEventListener() {},
  };
  globalThis.document = {
    hidden: false,
    activeElement: null,
    getElementById: () => null,
    addEventListener() {},
    removeEventListener() {},
  };
  globalThis.requestAnimationFrame = (cb) => setTimeout(cb, 0);
  globalThis.cancelAnimationFrame = (id) => clearTimeout(id);

  const stage = {
    style: {},
    classList: { toggle() {}, add() {}, remove() {} },
    addEventListener: (type, fn) => add(listeners, type, fn),
    removeEventListener() {},
    setPointerCapture() {},
    releasePointerCapture() {},
    hasPointerCapture: () => false,
    focus() {},
    contains: () => false,
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }),
  };

  const sent = [];
  const input = createInputController({
    stage,
    viewport: {
      frame: { left: 0, top: 0, width: 1280, height: 720 },
      viewport: { left: 0, top: 0, right: 1280, bottom: 720, width: 1280, height: 720 },
      scale: 1,
      isZoomed: false,
      view: { scale: 1, frame: { left: 0, top: 0, width: 1280, height: 720 } },
      clientToRemote: () => ({ x: 0.5, y: 0.5 }),
      clientToFrame: () => ({ x: 0.5, y: 0.5 }),
    },
    touchUi: false,
    pointerEl: null,
    textSink: { addEventListener() {}, focus() {}, blur() {}, value: '' },
    deliver: (msg) => sent.push(msg),
    touchMode: () => 'direct',
    ...extraOpts,
  });

  function dispatchKey(type, props) {
    let prevented = false;
    const event = {
      type,
      code: '',
      key: '',
      keyCode: 0,
      isComposing: false,
      repeat: false,
      shiftKey: false,
      ctrlKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() { prevented = true; },
      ...props,
    };
    emit(listeners, type, event);
    return { prevented };
  }

  function dispatchPaste() {
    globalThis.document.activeElement = stage;
    emit(windowListeners, 'paste', {
      preventDefault() {},
      clipboardData: { files: [], items: [], getData: () => '' },
    });
  }

  function dispatchStage(type, props = {}) {
    let prevented = false;
    const event = {
      type,
      target: stage,
      clientX: 640,
      clientY: 360,
      button: 0,
      detail: 1,
      shiftKey: false,
      ctrlKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() { prevented = true; },
      ...props,
    };
    emit(listeners, type, event);
    return { prevented };
  }

  function dispatchWindow(type, props = {}) {
    let prevented = false;
    const event = {
      type,
      target: stage,
      clientX: 640,
      clientY: 360,
      button: 0,
      detail: 1,
      shiftKey: false,
      ctrlKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() { prevented = true; },
      ...props,
    };
    emit(windowListeners, type, event);
    return { prevented };
  }

  return { sent, input, stage, dispatchKey, dispatchPaste, dispatchStage, dispatchWindow };
}

test('hardwareKey forwards Chromium dead keys (keyCode 229, key === "Dead")', () => {
  const { sent, dispatchKey } = createStageHarness();

  const down = dispatchKey('keydown', { code: 'Quote', key: 'Dead', keyCode: 229, isComposing: false });
  const up = dispatchKey('keyup', { code: 'Quote', key: 'Dead', keyCode: 229, isComposing: false });

  assert.equal(down.prevented, true);
  assert.equal(up.prevented, true);
  assert.deepEqual(sent.map((e) => [e.type, e.action, e.code]), [
    ['key', 'down', 'Quote'],
    ['key', 'up', 'Quote'],
  ]);
});

test('hardwareKey forwards IME Process/229 and isComposing physical keys on #stage', async () => {
  const clipboardActions = [];
  let pasteSynced = 0;
  const { sent, dispatchKey, dispatchWindow } = createStageHarness({
    beforePaste: async () => { pasteSynced++; return true; },
    onRemoteCopy: () => { clipboardActions.push('copy-or-cut'); },
  });

  // Process/229 down, repeat, and up emit matching frames and preventDefault
  const pDown = dispatchKey('keydown', { code: 'KeyA', key: 'Process', keyCode: 229, isComposing: false });
  const pRepeat = dispatchKey('keydown', { code: 'KeyA', key: 'Process', keyCode: 229, isComposing: false, repeat: true });
  const pUp = dispatchKey('keyup', { code: 'KeyA', key: 'Process', keyCode: 229, isComposing: false });
  assert.equal(pDown.prevented, true);
  assert.equal(pRepeat.prevented, true);
  assert.equal(pUp.prevented, true);

  // isComposing down/up and cross-IME-switch transitions
  const cDown = dispatchKey('keydown', { code: 'KeyB', key: 'b', keyCode: 66, isComposing: true });
  const cUp = dispatchKey('keyup', { code: 'KeyB', key: 'b', keyCode: 66, isComposing: false });
  const nDown = dispatchKey('keydown', { code: 'KeyC', key: 'c', keyCode: 67, isComposing: false });
  const nUp = dispatchKey('keyup', { code: 'KeyC', key: 'Process', keyCode: 229, isComposing: true });
  assert.equal(cDown.prevented, true);
  assert.equal(cUp.prevented, true);
  assert.equal(nDown.prevented, true);
  assert.equal(nUp.prevented, true);

  assert.deepEqual(sent.map((e) => [e.action, e.code, e.repeat]), [
    ['down', 'KeyA', false],
    ['down', 'KeyA', true],
    ['up', 'KeyA', false],
    ['down', 'KeyB', false],
    ['up', 'KeyB', false],
    ['down', 'KeyC', false],
    ['up', 'KeyC', false],
  ]);

  // Empty / Unidentified code is ignored and not prevented; stray IME keyup emits no up
  sent.length = 0;
  assert.equal(dispatchKey('keydown', { code: '', key: 'Process', keyCode: 229, isComposing: true }).prevented, false);
  assert.equal(dispatchKey('keydown', { code: 'Unidentified', key: 'Process', keyCode: 229, isComposing: false }).prevented, false);
  dispatchKey('keyup', { code: 'KeyZ', key: 'Process', keyCode: 229, isComposing: true });
  assert.equal(sent.length, 0);

  // blur / releaseAll releases IME-held keys; late keyup emits no duplicate up
  dispatchKey('keydown', { code: 'KeyD', key: 'Process', keyCode: 229, isComposing: false });
  dispatchWindow('blur');
  dispatchKey('keyup', { code: 'KeyD', key: 'Process', keyCode: 229, isComposing: false });
  assert.deepEqual(sent.map((e) => [e.action, e.code]), [
    ['down', 'KeyD'],
    ['up', 'KeyD'],
  ]);

  // Shortcuts marked Process/229 still invoke clipboard hooks
  sent.length = 0;
  dispatchKey('keydown', { code: 'KeyC', key: 'Process', keyCode: 229, ctrlKey: true });
  dispatchKey('keyup', { code: 'KeyC', key: 'Process', keyCode: 229, ctrlKey: true });
  dispatchKey('keydown', { code: 'KeyV', key: 'Process', keyCode: 229, ctrlKey: true });
  dispatchKey('keyup', { code: 'KeyV', key: 'Process', keyCode: 229, ctrlKey: true });
  await new Promise((r) => setTimeout(r, 110));
  assert.equal(clipboardActions.length, 1);
  assert.equal(pasteSynced, 1);
  assert.deepEqual(sent.map((e) => [e.action, e.code]), [
    ['down', 'KeyC'],
    ['up', 'KeyC'],
    ['down', 'KeyV'],
    ['up', 'KeyV'],
  ]);
});

test('softKeyboard composition defers text until compositionend and cancels cleanly on blur', async () => {
  const skListeners = new Map();
  const softKeyboard = {
    value: '\u200b',
    selectionStart: 1,
    selectionEnd: 1,
    addEventListener(type, fn) {
      if (!skListeners.has(type)) skListeners.set(type, new Set());
      skListeners.get(type).add(fn);
    },
    setSelectionRange(start, end) {
      this.selectionStart = start;
      this.selectionEnd = end;
    },
    focus() {},
    blur() {},
  };
  const emitSK = (type, event = {}) => {
    for (const fn of skListeners.get(type) ?? []) fn(event);
  };
  const { sent } = createStageHarness({ textSink: softKeyboard });

  emitSK('compositionstart');
  let beforePrevented = false;
  emitSK('beforeinput', {
    isComposing: true,
    inputType: 'deleteContentBackward',
    cancelable: true,
    preventDefault() { beforePrevented = true; },
  });
  softKeyboard.value = '\u200bㄅ';
  emitSK('input', { isComposing: true, inputType: 'insertCompositionText' });
  assert.equal(beforePrevented, false);
  assert.equal(sent.length, 0);

  softKeyboard.value = '\u200b測試';
  emitSK('compositionend');
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(sent, [{ type: 'text', text: '測試' }]);
  // The committed text stays in the field so that a later rewrite of it is sent as a difference.
  assert.equal(softKeyboard.value, '\u200b測試');

  // Blur during composition cancels pending commit
  sent.length = 0;
  emitSK('compositionstart');
  softKeyboard.value = '\u200bㄅ';
  emitSK('blur');
  emitSK('compositionend');
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(sent.length, 0);
  assert.equal(softKeyboard.value, '\u200b');
});

test('a sign typed with Command latched is sent as a shortcut, whatever was typed before', async () => {
  const skListeners = new Map();
  const softKeyboard = {
    value: '\u200b',
    addEventListener(type, fn) {
      if (!skListeners.has(type)) skListeners.set(type, new Set());
      skListeners.get(type).add(fn);
    },
    setSelectionRange() {},
    focus() {},
    blur() {},
  };
  const type = (value) => {
    softKeyboard.value = value;
    for (const fn of skListeners.get('input') ?? []) fn({ isComposing: false, inputType: 'insertText' });
  };
  const { sent, input } = createStageHarness({ textSink: softKeyboard });
  const settle = () => new Promise((r) => setTimeout(r, 10));

  // A word typed earlier stays in the field.
  type('\u200bls');
  await settle();
  assert.deepEqual(sent, [{ type: 'text', text: 'ls' }]);

  for (const [sign, code] of [['+', 'Equal'], ['=', 'Equal'], ['-', 'Minus']]) {
    sent.length = 0;
    input.toggleModifier('MetaLeft');
    type(`${softKeyboard.value}${sign}`);
    await settle();
    const keys = sent.filter((e) => e.type === 'key').map((e) => [e.action, e.code]);
    assert.deepEqual(keys.filter(([, key]) => key === code), [['down', code], ['up', code]], sign);
    assert.ok(keys.some(([action, key]) => action === 'down' && key === 'MetaLeft'), sign);
    assert.equal(sent.some((e) => e.type === 'text'), false, sign);
    assert.equal(input.hasStickyModifier('MetaLeft'), false);
  }
});

test('trackpadAcceleration scales smoothly by frame width while preserving micro-move precision', () => {
  // Portrait phone (<= 450px): micro-move stays 1.0, fast swipe reaches 4
  assert.equal(trackpadAcceleration(390, 0), 1);
  assert.equal(trackpadAcceleration(390, 2), 1);
  assert.equal(trackpadAcceleration(390, 7.5), 2.5);
  assert.equal(trackpadAcceleration(390, 15), 4);
  assert.equal(trackpadAcceleration(450, 20), 4);

  // Large screen / zoomed (1100px): micro-move stays 1.0, fast swipe reaches 4.9
  assert.equal(trackpadAcceleration(1100, 2), 1);
  assert.equal(trackpadAcceleration(1100, 3), 1);
  assert.equal(trackpadAcceleration(1100, 15), 4.9);
  assert.equal(trackpadAcceleration(1600, 20), 4.9);

  // Mid-size screen (775px): fast swipe hits midpoint 4.45
  assert.equal(trackpadAcceleration(775, 15), 4.45);

  // Zero delta and non-finite inputs: 1.0 and never NaN
  assert.equal(trackpadAcceleration(1100, 0), 1);
  assert.equal(trackpadAcceleration(NaN, 0), 1);
  assert.equal(trackpadAcceleration(390, NaN), 1);
});

test('padDrag moves cursor and emits pointer move with held button state', () => {
  const { sent, input } = createStageHarness();

  input.padButtonDown(0);
  input.padDrag(10, 5);
  input.padButtonUp(0);

  assert.deepEqual(
    sent.map((e) => [e.type, e.action, e.buttons]),
    [
      ['pointer', 'down', 1],
      ['pointer', 'move', 1],
      ['pointer', 'up', 0],
    ],
  );
  assert.ok(sent[1].x > sent[0].x);
  assert.ok(sent[1].y > sent[0].y);
});

test('mouse dock button hold-and-slide enforces 3px deadzone and drags smoothly', () => {
  function makeButton(mouseBtn) {
    const listeners = new Map();
    const classes = new Set();
    const captured = new Set();
    return {
      dataset: { padButton: String(mouseBtn) },
      classList: {
        add: (c) => classes.add(c),
        remove: (c) => classes.delete(c),
        contains: (c) => classes.has(c),
      },
      setPointerCapture: (id) => captured.add(id),
      releasePointerCapture: (id) => captured.delete(id),
      hasPointerCapture: (id) => captured.has(id),
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      dispatch(type, props) {
        const event = { preventDefault() {}, stopPropagation() {}, ...props };
        for (const fn of listeners.get(type) ?? []) fn(event);
      },
    };
  }

  const leftBtn = makeButton(0);
  const rightBtn = makeButton(2);
  const dockClasses = new Set();
  const dockProps = new Map();
  const dockStyle = {
    transform: '',
    transition: '',
    setProperty: (k, v) => dockProps.set(k, v),
  };
  const noopEl = {
    hidden: true,
    style: { setProperty() {} },
    setAttribute() {},
    addEventListener() {},
    querySelectorAll: () => [],
  };
  const byId = {
    'mouse-pad': {
      ...noopEl,
      style: dockStyle,
      classList: {
        add: (c) => dockClasses.add(c),
        remove: (c) => dockClasses.delete(c),
        contains: (c) => dockClasses.has(c),
      },
      querySelectorAll: () => [leftBtn, rightBtn],
    },
    'pad-keyboard-button': { ...noopEl },
    'mouse-button': { ...noopEl },
    'key-strip': { ...noopEl },
    'text-sink': { ...noopEl },
    'keyboard-button': { ...noopEl },
  };
  globalThis.window = { innerWidth: 390, innerHeight: 844, addEventListener() {}, removeEventListener() {} };
  globalThis.document = { getElementById: (id) => byId[id] ?? null };

  const calls = [];
  installTouchControls({
    touchUi: true,
    viewport: {},
    input: {
      padButtonDown: (code) => calls.push(['down', code]),
      padButtonUp: (code) => calls.push(['up', code]),
      padDrag: (dx, dy) => calls.push(['drag', dx, dy]),
      showPointer() {},
      syncPointer() {},
      isTextInputOpen: () => false,
      openTextInput() {},
      closeTextInput() {},
    },
    getHost: () => null,
    getPrefs: () => ({ touch: 'trackpad' }),
    save() {},
    closePanel() {},
  });

  // Normal click with <3px jitter never calls padDrag or drifts mouseDock
  leftBtn.dispatch('pointerdown', { pointerId: 1, clientX: 100, clientY: 200 });
  leftBtn.dispatch('pointermove', { pointerId: 1, clientX: 102, clientY: 201 }); // hypot ~2.24 < 3
  leftBtn.dispatch('pointerup', { pointerId: 1, clientX: 102, clientY: 201 });
  assert.deepEqual(calls, [
    ['down', 0],
    ['up', 0],
  ]);
  assert.equal(dockClasses.has('dragging'), false);
  assert.equal(dockStyle.transform, '');

  // Hold-and-slide >=3px drags incrementally, applies bounded rubber-band drift, and springs back on release
  calls.length = 0;
  rightBtn.dispatch('pointerdown', { pointerId: 7, clientX: 50, clientY: 50 });
  rightBtn.dispatch('pointermove', { pointerId: 99, clientX: 90, clientY: 90 });
  rightBtn.dispatch('pointermove', { pointerId: 7, clientX: 53, clientY: 54 }); // hypot 5 >= 3
  assert.equal(dockClasses.has('dragging'), true);
  assert.equal(dockStyle.transition, 'none');
  rightBtn.dispatch('pointermove', { pointerId: 7, clientX: 60, clientY: 52 });
  const txUp = parseFloat(dockProps.get('--dock-tx'));
  const tyDown = parseFloat(dockProps.get('--dock-ty'));
  assert.ok(txUp > 0 && txUp <= 14);
  assert.ok(tyDown > 0 && tyDown <= 2);
  rightBtn.dispatch('pointermove', { pointerId: 7, clientX: -500, clientY: -500 }); // extreme drag bounded
  assert.ok(Math.abs(parseFloat(dockProps.get('--dock-tx'))) <= 14);
  assert.ok(parseFloat(dockProps.get('--dock-ty')) >= -6 && parseFloat(dockProps.get('--dock-ty')) < 0);
  rightBtn.dispatch('pointercancel', { pointerId: 7 });
  assert.equal(dockClasses.has('dragging'), false);
  assert.equal(dockProps.get('--dock-tx'), '0px');
  assert.equal(dockProps.get('--dock-ty'), '0px');
  assert.equal(dockStyle.transition, 'transform 0.28s cubic-bezier(0.22, 1, 0.36, 1)');
  assert.equal(dockStyle.transform, '');
  rightBtn.dispatch('pointermove', { pointerId: 7, clientX: 70, clientY: 60 }); // after release: ignored
  assert.deepEqual(calls, [
    ['down', 2],
    ['drag', 3, 4],
    ['drag', 7, -2],
    ['drag', -560, -552],
    ['up', 2],
  ]);
});

test('hardwareKey triggers clipboard sync for Ctrl+Shift+C/V and ignores Meta+Shift+C/V', async () => {
  let pasteCount = 0;
  let copyCount = 0;
  const { dispatchKey } = createStageHarness({
    beforePaste: async () => { pasteCount++; },
    onRemoteCopy: async () => { copyCount++; },
  });

  dispatchKey('keydown', { code: 'KeyV', ctrlKey: true, shiftKey: true });
  dispatchKey('keydown', { code: 'KeyC', ctrlKey: true, shiftKey: true });
  dispatchKey('keydown', { code: 'KeyX', ctrlKey: true, shiftKey: true });
  dispatchKey('keydown', { code: 'KeyV', metaKey: true, shiftKey: true });
  dispatchKey('keydown', { code: 'KeyC', metaKey: true, shiftKey: true });
  dispatchKey('keydown', { code: 'KeyV', ctrlKey: true, altKey: true });
  dispatchKey('keydown', { code: 'KeyC', ctrlKey: true, altKey: true });
  dispatchKey('keydown', { code: 'KeyV', metaKey: true });
  dispatchKey('keydown', { code: 'KeyC', metaKey: true });

  await new Promise((resolve) => setTimeout(resolve, 120));
  assert.equal(pasteCount, 2);
  assert.equal(copyCount, 3);
});

test('releaseAll cancels pending paced moves, wheels, and settle timers on createInputSender', async () => {
  const relFrames = [];
  const unrelFrames = [];
  const channel = {
    readyState: 'open',
    bufferedAmount: 0,
    send(data) {
      relFrames.push(new Uint8Array(data.slice ? data.slice(0) : data));
    },
  };
  const mouseChannel = {
    readyState: 'open',
    bufferedAmount: 0,
    send(data) {
      unrelFrames.push(new Uint8Array(data.slice ? data.slice(0) : data));
    },
  };
  const sender = createInputSender(channel, mouseChannel);
  const { input } = createStageHarness({ deliver: sender });

  sender({ type: 'pointer', action: 'move', button: 0, buttons: 0, x: 0.2, y: 0.2, modifiers: 0 });
  sender({ type: 'pointer', action: 'move', button: 0, buttons: 0, x: 0.205, y: 0.205, modifiers: 0 });
  channel.bufferedAmount = 64;
  sender({ type: 'wheel', x: 0.2, y: 0.2, dx: 0, dy: 20, modifiers: 0 });
  assert.equal(unrelFrames.length, 1);
  assert.equal(relFrames.length, 1);
  assert.equal(relFrames[0][0], 0x01);

  input.releaseAll({ cancelPaste: true });
  channel.bufferedAmount = 0;
  channel.onbufferedamountlow?.();
  mouseChannel.onbufferedamountlow?.();
  await new Promise((resolve) => setTimeout(resolve, 40));

  assert.equal(unrelFrames.length, 1);
  assert.equal(relFrames.length, 1);
});

test('releaseAll cancels pending sender timers through production wrapper callback', async () => {
  const relFrames = [];
  const unrelFrames = [];
  const channel = {
    readyState: 'open',
    bufferedAmount: 0,
    send(data) {
      relFrames.push(new Uint8Array(data.slice ? data.slice(0) : data));
    },
  };
  const mouseChannel = {
    readyState: 'open',
    bufferedAmount: 0,
    send(data) {
      unrelFrames.push(new Uint8Array(data.slice ? data.slice(0) : data));
    },
  };
  const current = { sendInput: createInputSender(channel, mouseChannel) };
  const { input } = createStageHarness({
    deliver: (data) => current?.sendInput(data) ?? false,
    dropPending: () => current?.sendInput.cancelPending?.(),
  });

  current.sendInput({ type: 'pointer', action: 'move', button: 0, buttons: 0, x: 0.2, y: 0.2, modifiers: 0 });
  current.sendInput({ type: 'pointer', action: 'move', button: 0, buttons: 0, x: 0.205, y: 0.205, modifiers: 0 });
  channel.bufferedAmount = 64;
  current.sendInput({ type: 'wheel', x: 0.2, y: 0.2, dx: 0, dy: 20, modifiers: 0 });
  assert.equal(unrelFrames.length, 1);
  assert.equal(relFrames.length, 1);
  assert.equal(relFrames[0][0], 0x01);

  input.releaseAll({ cancelPaste: true });
  channel.bufferedAmount = 0;
  channel.onbufferedamountlow?.();
  mouseChannel.onbufferedamountlow?.();
  await new Promise((resolve) => setTimeout(resolve, 40));

  assert.equal(unrelFrames.length, 1);
  assert.equal(relFrames.length, 1);
});

test('only the active reliable channel releases latched modifiers on close', () => {
  const previous = new EventTarget();
  const current = new EventTarget();
  current.readyState = 'open';
  current.send = () => {};
  createInputSender(previous);
  const { input } = createStageHarness({ deliver: createInputSender(current) });

  input.toggleModifier('ShiftLeft');
  previous.dispatchEvent(new Event('close'));
  assert.equal(input.hasStickyModifier('ShiftLeft'), true);

  current.readyState = 'closed';
  current.dispatchEvent(new Event('close'));
  assert.equal(input.hasStickyModifier('ShiftLeft'), false);
});

test('mouse side buttons (3/4) cancel browser navigation and emit paired down/up events', () => {
  const { sent, dispatchStage, dispatchWindow } = createStageHarness();

  for (const [button, bit] of [[3, 8], [4, 16]]) {
    sent.length = 0;
    const down = dispatchStage('mousedown', { button, clientX: 640, clientY: 360 });
    const up = dispatchWindow('mouseup', { button, clientX: 640, clientY: 360 });
    const aux = dispatchStage('auxclick', { button });

    assert.equal(down.prevented, true);
    assert.equal(up.prevented, true);
    assert.equal(aux.prevented, true);
    assert.deepEqual(sent.map((e) => [e.type, e.action, e.button, e.buttons]), [
      ['pointer', 'down', button, bit],
      ['pointer', 'up', button, 0],
    ]);
  }
});

test('mouse side buttons handle outside-viewport release, letterbox, blur/close, and out-of-range', () => {
  const { sent, input, dispatchStage, dispatchWindow } = createStageHarness({
    viewport: {
      frame: { left: 100, top: 0, width: 1080, height: 720 },
      viewport: { left: 0, top: 0, right: 1280, bottom: 720, width: 1280, height: 720 },
      scale: 1,
      isZoomed: false,
      view: { scale: 1, frame: { left: 100, top: 0, width: 1080, height: 720 } },
      clientToRemote: () => ({ x: 0.5, y: 0.5 }),
      clientToFrame: () => ({ x: 0.5, y: 0.5 }),
    },
  });

  // Letterbox press inside stage cancels navigation without emitting remote event
  const letterbox = dispatchStage('mousedown', { button: 3, clientX: 10, clientY: 360 });
  assert.equal(letterbox.prevented, true);
  assert.equal(sent.length, 0);

  // Outside-viewport release still cancels navigation and releases held side button
  const down = dispatchStage('mousedown', { button: 3, clientX: 640, clientY: 360 });
  const outsideUp = dispatchWindow('mouseup', { button: 3, clientX: 2000, clientY: 360, target: {} });
  assert.equal(down.prevented, true);
  assert.equal(outsideUp.prevented, true);
  assert.deepEqual(sent.map((e) => [e.action, e.button, e.buttons]), [
    ['down', 3, 8],
    ['up', 3, 0],
  ]);

  // Blur releases held button 4; stray mouseup on stage cancels navigation without duplicate up
  sent.length = 0;
  dispatchStage('mousedown', { button: 4, clientX: 640, clientY: 360 });
  dispatchWindow('blur');
  const strayUp = dispatchWindow('mouseup', { button: 4, clientX: 640, clientY: 360 });
  assert.equal(strayUp.prevented, true);
  assert.deepEqual(sent.map((e) => [e.action, e.button, e.buttons]), [
    ['down', 4, 16],
    ['up', 4, 0],
  ]);

  // Out-of-range buttons are ignored
  sent.length = 0;
  assert.equal(dispatchStage('mousedown', { button: -1 }).prevented, false);
  assert.equal(dispatchStage('mousedown', { button: 5 }).prevented, false);
  input.padButtonDown(-1);
  input.padButtonDown(5);
  assert.equal(sent.length, 0);

  // Channel close clears held side-button state; stray mouseup cancels navigation cleanly
  const channel = new EventTarget();
  channel.readyState = 'open';
  const closeSent = [];
  channel.send = (d) => closeSent.push(d);
  const closedHarness = createStageHarness({ deliver: createInputSender(channel) });
  closedHarness.dispatchStage('mousedown', { button: 3, clientX: 640, clientY: 360 });
  const countBeforeClose = closeSent.length;
  channel.readyState = 'closed';
  channel.dispatchEvent(new Event('close'));
  const postCloseUp = closedHarness.dispatchWindow('mouseup', { button: 3, clientX: 640, clientY: 360 });
  assert.equal(postCloseUp.prevented, true);
  assert.equal(closeSent.length, countBeforeClose);
});

test('Windows SAS hotkey Ctrl+Alt+End / Ctrl+Alt+Delete releases modifiers and sends sas', () => {
  const { sent, dispatchKey } = createStageHarness({
    getHost: () => ({ platform: 'windows' }),
  });

  dispatchKey('keydown', { code: 'ControlLeft', ctrlKey: true });
  dispatchKey('keydown', { code: 'AltLeft', ctrlKey: true, altKey: true });
  sent.length = 0;

  const endRes = dispatchKey('keydown', { code: 'End', ctrlKey: true, altKey: true });
  assert.equal(endRes.prevented, true);
  assert.deepEqual(sent.map((e) => (e.type === 'key' ? [e.type, e.action, e.code] : [e.type])), [
    ['key', 'up', 'ControlLeft'],
    ['key', 'up', 'AltLeft'],
    ['sas'],
  ]);

  // Repeat does not re-send SAS
  sent.length = 0;
  const repeatRes = dispatchKey('keydown', { code: 'End', ctrlKey: true, altKey: true, repeat: true });
  assert.equal(repeatRes.prevented, true);
  assert.equal(sent.length, 0);

  // Ctrl+Alt+Delete also triggers SAS
  const delRes = dispatchKey('keydown', { code: 'Delete', ctrlKey: true, altKey: true });
  assert.equal(delRes.prevented, true);
  assert.deepEqual(sent, [{ type: 'sas' }]);

  // Meta+Ctrl+Alt+End does not trigger SAS
  sent.length = 0;
  dispatchKey('keydown', { code: 'End', ctrlKey: true, altKey: true, metaKey: true });
  assert.equal(sent.some((e) => e.type === 'sas'), false);
});

test('Non-Windows host passes Ctrl+Alt+End and Ctrl+Alt+Delete through as normal keys', () => {
  for (const platform of ['macos', 'linux']) {
    const { sent, dispatchKey } = createStageHarness({
      getHost: () => ({ platform }),
    });
    dispatchKey('keydown', { code: 'End', ctrlKey: true, altKey: true });
    dispatchKey('keydown', { code: 'Delete', ctrlKey: true, altKey: true });
    assert.equal(sent.some((e) => e.type === 'sas'), false);
    assert.deepEqual(sent.map((e) => [e.type, e.action, e.code]), [
      ['key', 'down', 'End'],
      ['key', 'down', 'Delete'],
    ]);
  }
});

test('Command shortcuts from a Mac keyboard reach Linux and Windows hosts as Ctrl shortcuts', () => {
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: { platform: 'MacIntel', userAgent: 'Macintosh' },
  });
  try {
    for (const [platform, modifier] of [
      ['windows', 'ControlLeft'],
      ['linux', 'ControlLeft'],
      ['macos', 'MetaLeft'],
    ]) {
      const { sent, dispatchKey } = createStageHarness({ getHost: () => ({ platform }) });
      dispatchKey('keydown', { code: 'MetaLeft', key: 'Meta', metaKey: true });
      dispatchKey('keydown', { code: 'KeyC', key: 'c', metaKey: true });
      const downs = sent.filter((e) => e.type === 'key' && e.action === 'down').map((e) => e.code);
      assert.deepEqual(downs, [modifier, 'KeyC'], platform);
    }
  } finally {
    if (saved) Object.defineProperty(globalThis, 'navigator', saved);
    else delete globalThis.navigator;
  }
});

test('switchTab sends Ctrl+Tab and Ctrl+Shift+Tab, without latched modifiers', () => {
  const { sent, input } = createStageHarness();
  const keys = () => sent.filter((m) => m.type === 'key').map((m) => `${m.action} ${m.code} ${m.modifiers}`);
  input.switchTab(1);
  assert.deepEqual(keys(), ['down ControlLeft 2', 'down Tab 2', 'up Tab 2', 'up ControlLeft 0']);

  sent.length = 0;
  input.switchTab(-1);
  assert.deepEqual(keys(), ['down ControlLeft 2', 'down ShiftLeft 3', 'down Tab 3', 'up Tab 3', 'up ShiftLeft 2', 'up ControlLeft 0']);

  // A latched Shift would turn "next" into "previous": it is let go first.
  sent.length = 0;
  input.toggleModifier('ShiftLeft');
  input.switchTab(1);
  assert.deepEqual(keys(), ['down ShiftLeft 1', 'up ShiftLeft 0', 'down ControlLeft 2', 'down Tab 2', 'up Tab 2', 'up ControlLeft 0']);
  assert.equal(input.hasStickyModifier('ShiftLeft'), false);
});

test('typeText sends the word still being committed first, as text messages', async () => {
  const listeners = new Map();
  const sink = {
    value: '​',
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    setSelectionRange() {},
    focus() {},
    blur() {},
  };
  const emitSink = (type, event = {}) => {
    for (const fn of listeners.get(type) ?? []) fn(event);
  };
  const { sent, input } = createStageHarness({ textSink: sink });
  emitSink('compositionstart');
  sink.value = '​ảnh';
  emitSink('compositionend');
  // The commit is read one task later; the path must not overtake it.
  input.typeText("'/Users/me/Downloads/ảnh 1.jpg' ");
  assert.deepEqual(sent, [
    { type: 'text', text: 'ảnh' },
    { type: 'text', text: "'/Users/me/Downloads/ảnh 1.jpg' " },
  ]);
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(sent.length, 2, 'the word is not sent twice');
});

test('the mouse switch hides only the mouse pad and keeps the pointer', async () => {
  const { installTouchControls } = await import('../src/ui/touch-controls/index.js');
  const element = () => {
    const attributes = new Map();
    const classes = new Set();
    return {
      hidden: true,
      dataset: {},
      classList: { add: (name) => classes.add(name), remove: (name) => classes.delete(name), contains: (name) => classes.has(name) },
      style: { setProperty() {} },
      setAttribute: (name, value) => attributes.set(name, value),
      getAttribute: (name) => attributes.get(name),
      addEventListener() {},
      querySelectorAll: () => [],
    };
  };
  const ids = ['mouse-pad', 'pad-keyboard-button', 'pad-touch-button', 'pad-refresh-button', 'pad-more-button', 'mouse-button', 'key-strip', 'text-sink', 'keyboard-button'];
  const byId = Object.fromEntries(ids.map((id) => [id, element()]));
  globalThis.window = { innerWidth: 390, innerHeight: 844, addEventListener() {}, removeEventListener() {} };
  globalThis.document = { getElementById: (id) => byId[id] ?? null };

  const prefs = { touch: 'trackpad' };
  const pointer = [];
  const refreshes = [];
  const { refreshTouchMode } = installTouchControls({
    refreshView: () => new Promise((done) => refreshes.push(done)),
    touchUi: true,
    viewport: {},
    input: {
      showPointer: () => pointer.push('shown'),
      syncPointer: () => pointer.push('synced'),
      isTextInputOpen: () => false,
      openTextInput() {},
      closeTextInput() {},
    },
    getHost: () => null,
    getPrefs: () => prefs,
    save() {},
    closePanel() {},
  });
  const shown = () => [!byId['mouse-pad'].hidden, !byId['pad-keyboard-button'].hidden];
  const pressed = () => byId['mouse-button'].getAttribute('aria-pressed');

  refreshTouchMode();
  assert.deepEqual(shown(), [true, true]);
  assert.equal(pressed(), 'true');

  // Mouse off: the pad goes, the keyboard button and the drawn pointer stay.
  pointer.length = 0;
  byId['mouse-button'].onclick();
  assert.deepEqual([prefs.touch, prefs.pad], ['trackpad', false]);
  assert.deepEqual(shown(), [false, true]);
  assert.equal(pressed(), 'false');
  assert.deepEqual(pointer, ['shown']);

  byId['mouse-button'].onclick();
  assert.deepEqual(shown(), [true, true]);

  // Direct touch has no pad; the mouse switch brings pointer and pad back.
  prefs.touch = 'direct';
  refreshTouchMode();
  assert.deepEqual(shown(), [false, true]);
  assert.equal(pressed(), 'false');
  byId['mouse-button'].onclick();
  assert.deepEqual([prefs.touch, prefs.pad], ['trackpad', true]);
  assert.deepEqual(shown(), [true, true]);

  // The touch switch in the corner flips between trackpad and direct and shows which is on.
  const touchSwitch = byId['pad-touch-button'];
  assert.equal(touchSwitch.hidden, false);
  assert.equal(touchSwitch.dataset.touch, 'trackpad');
  touchSwitch.onclick({ stopPropagation() {} });
  assert.equal(prefs.touch, 'direct');
  assert.equal(touchSwitch.dataset.touch, 'direct');
  assert.deepEqual(shown(), [false, true]);
  touchSwitch.onclick({ stopPropagation() {} });
  assert.equal(prefs.touch, 'trackpad');
  assert.deepEqual(shown(), [true, true]);

  // The refresh button asks once, turns until the answer, and is ready again after it.
  const refresh = byId['pad-refresh-button'];
  assert.equal(refresh.hidden, false);
  refresh.onclick({ stopPropagation() {} });
  refresh.onclick({ stopPropagation() {} });
  assert.equal(refreshes.length, 1);
  assert.equal(refresh.classList.contains('busy'), true);
  refreshes[0]();
  await new Promise((done) => setTimeout(done));
  assert.equal(refresh.classList.contains('busy'), false);
  refresh.onclick({ stopPropagation() {} });
  assert.equal(refreshes.length, 2);
  refreshes[1]();

  // The fold button puts the other corner buttons away and brings them back; it stays.
  const fold = byId['pad-more-button'];
  assert.equal(fold.hidden, false);
  assert.equal(fold.getAttribute('aria-expanded'), 'true');
  fold.onclick({ stopPropagation() {} });
  assert.equal(prefs.corner, false);
  assert.deepEqual([shown()[1], !touchSwitch.hidden, !refresh.hidden, !fold.hidden], [false, false, false, true]);
  assert.equal(fold.getAttribute('aria-expanded'), 'false');
  assert.equal(shown()[0], true);
  fold.onclick({ stopPropagation() {} });
  assert.deepEqual([shown()[1], !touchSwitch.hidden], [true, true]);

  // An open keyboard puts all of them away, whatever the switches say.
  byId['key-strip'].hidden = false;
  refreshTouchMode();
  assert.deepEqual(shown(), [false, false]);
  assert.equal(touchSwitch.hidden, true);
  assert.equal(fold.hidden, true);
});
