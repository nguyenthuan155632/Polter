import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createClipboardHarness,
  createFakeClock,
  deferred,
  flushMicrotasks,
} from './clipboard-harness.mjs';

test('cross-device text, rich HTML, and image/file clipboard sync paths', async () => {
  const clock = createFakeClock();
  try {
    const h = createClipboardHarness();

    // Text sync
    h.setLocalText('hello remote');
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 1);
    assert.equal(h.fetchCalls[0].method, 'POST');
    assert.deepEqual(h.fetchCalls[0].body, { text: 'hello remote' });

    // Duplicate local text is deduplicated by lastLocalSig
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 1);

    // Rich HTML with media syncs html + text
    h.setLocalItems([
      {
        types: ['text/html', 'text/plain'],
        async getType(type) {
          if (type === 'text/html') return { text: async () => '<img src="data:image/png;base64,AA=="><b>Hi</b>' };
          return { text: async () => 'Hi' };
        },
      },
    ]);
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 2);
    assert.deepEqual(h.fetchCalls[1].body, {
      html: '<img src="data:image/png;base64,AA=="><b>Hi</b>',
      text: 'Hi',
    });

    // Image clipboard item uploads via XHR then commits files array to /api/clipboard
    const pngBlob = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4])], { type: 'image/png' });
    h.setLocalItems([
      {
        types: ['image/png'],
        async getType() { return pngBlob; },
      },
    ]);
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.xhrCalls.length, 1);
    assert.equal(h.xhrCalls[0].url, '/api/files/upload');
    assert.equal(h.xhrCalls[0].headers['X-Destination'], 'clipboard');
    assert.equal(h.fetchCalls.length, 3);
    assert.equal(h.fetchCalls[2].method, 'POST');
    assert.equal(Array.isArray(h.fetchCalls[2].body.files), true);
    assert.equal(h.fetchCalls[2].body.files.length, 1);

    // Remote-to-local file notification shows download toast
    await h.transfer.handleRemoteMessage({
      type: 'clipboard-file',
      token: 'tok-123',
      name: 'report.pdf',
      size: 2048,
    });
    assert.equal(h.els.get('toast').hidden, false);
    assert.equal(h.els.get('toast-action').hidden, false);
  } finally {
    clock.restore();
  }
});

test('remote-internal preservation prevents stale local overwrite within 25ms and after blur', async () => {
  const clock = createFakeClock();
  try {
    const h = createClipboardHarness();
    h.setLocalText('stale local');

    // Remote sends text -> within 25ms window, paste flushes pending write instead of POSTing stale local
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'fresh remote' });
    assert.equal(h.writeCalls.length, 0);
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.deepEqual(h.writeCalls, ['fresh remote']);
    assert.equal(h.fetchCalls.length, 0);

    // Remote rich copy snapshots local clipboard; blur + visibilitychange without local change must NOT overwrite remote
    h.setLocalText('stale local');
    await h.transfer.handleRemoteMessage({ type: 'clipboard-rich' });
    await flushMicrotasks();
    h.blur();
    h.hide();
    h.show();
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 0);

    // Copying brand-new local text while blurred DOES sync to remote on paste
    h.blur();
    h.setLocalText('newly copied local');
    h.show();
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 1);
    assert.deepEqual(h.fetchCalls[0].body, { text: 'newly copied local' });

    // noteRemoteCopy also protects remote-internal copy->paste
    h.setLocalText('other local');
    h.transfer.noteRemoteCopy();
    await flushMicrotasks();
    assert.equal(await h.transfer.syncBeforePaste(), true);
    assert.equal(h.fetchCalls.length, 1);
  } finally {
    clock.restore();
  }
});

test('echo suppression handles normal echo, intervening remote change, and in-flight echo', async () => {
  const clock = createFakeClock();
  try {
    const h = createClipboardHarness();

    // Normal echo after POST is suppressed
    h.setLocalText('alpha');
    assert.equal(await h.transfer.syncBeforePaste(), true);
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'alpha' });
    await clock.advance(50);
    assert.equal(h.writeCalls.length, 0);

    // Intervening remote change clears obsolete echoes so re-copying older text on remote is NOT suppressed
    h.setLocalText('beta');
    assert.equal(await h.transfer.syncBeforePaste(), true);
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'remote-gamma' });
    await clock.advance(50);
    assert.deepEqual(h.writeCalls, ['remote-gamma']);
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'beta' });
    await clock.advance(50);
    assert.deepEqual(h.writeCalls, ['remote-gamma', 'beta']);

    // Echo arriving during an in-flight POST is consumed once and not suppressed a second time
    const postGate = deferred();
    h.setFetchHandler(async () => {
      await postGate.promise;
      return { ok: true, status: 200, async text() { return '{}'; } };
    });
    h.setLocalText('delta');
    const postPromise = h.transfer.syncBeforePaste();
    await flushMicrotasks();
    // Echo arrives while POST is still in-flight
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'delta' });
    postGate.resolve();
    assert.equal(await postPromise, true);
    await clock.advance(50);
    assert.deepEqual(h.writeCalls, ['remote-gamma', 'beta']);

    // A second remote clipboard-text with 'delta' after POST finished must NOT be suppressed
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'delta' });
    await clock.advance(50);
    assert.deepEqual(h.writeCalls, ['remote-gamma', 'beta', 'delta']);
  } finally {
    clock.restore();
  }
});

test('serialized clipboard.writeText prevents out-of-order overwrites for auto writes and Copy toast', async () => {
  const clock = createFakeClock();
  try {
    const h = createClipboardHarness();
    const firstWrite = deferred();
    const completedOrder = [];
    let failNext = false;

    h.setWriteHandler(async (text) => {
      if (text === 'first') {
        await firstWrite.promise;
      } else if (failNext) {
        failNext = false;
        throw new Error('NotAllowedError');
      }
      completedOrder.push(text);
    });

    // Trigger 'first', let 25ms timer start writeText('first')
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'first' });
    await clock.advance(30);
    assert.deepEqual(h.writeCalls, ['first']);

    // While 'first' is in flight, 'second' arrives and its 25ms timer fires
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'second' });
    await clock.advance(30);
    // 'second' must wait for 'first' to finish (serialized)
    assert.deepEqual(h.writeCalls, ['first']);

    firstWrite.resolve();
    await flushMicrotasks();
    assert.deepEqual(h.writeCalls, ['first', 'second']);
    assert.deepEqual(completedOrder, ['first', 'second']);

    // Copy toast fallback also routes through serialized write queue
    failNext = true;
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'toast-copy' });
    await clock.advance(30);
    const actionBtn = h.els.get('toast-action');
    assert.equal(actionBtn.hidden, false);
    assert.equal(typeof actionBtn.onclick, 'function');

    actionBtn.onclick();
    await flushMicrotasks();
    assert.deepEqual(h.writeCalls, ['first', 'second', 'toast-copy', 'toast-copy']);
    assert.deepEqual(completedOrder, ['first', 'second', 'toast-copy']);
  } finally {
    clock.restore();
  }
});

test('session-switch isolation prevents stale GET, POST, or Copy toast from clobbering session B', async () => {
  const clock = createFakeClock();
  try {
    const h = createClipboardHarness({ session: { id: 'sess-A' } });

    // 1. Stale GET from session A resolving after switching to session B
    const getGate = deferred();
    h.setFetchHandler(async (url, init) => {
      if ((init?.method || 'GET') === 'GET') {
        await getGate.promise;
        return { ok: true, status: 200, async text() { return JSON.stringify({ text: 'from-A' }); } };
      }
      return { ok: true, status: 200, async text() { return '{}'; } };
    });
    const getPromise = h.transfer.handleRemoteMessage({ type: 'clipboard-text', fetch: true });
    await flushMicrotasks();
    h.setSession({ id: 'sess-B' });
    // Trigger session-B activity so activeSessionKey advances and aborts A's GET
    h.transfer.noteRemoteCopy();
    getGate.resolve();
    await getPromise;
    await clock.advance(50);
    assert.equal(h.writeCalls.length, 0);

    // 2. Stale Copy toast from session B clicked after switching to session C
    h.setWriteHandler(async () => { throw new Error('NotAllowedError'); });
    await h.transfer.handleRemoteMessage({ type: 'clipboard-text', text: 'secret-B' });
    await clock.advance(30);
    const staleToastAction = h.els.get('toast-action').onclick;
    assert.equal(typeof staleToastAction, 'function');

    h.writeCalls.length = 0;
    h.setWriteHandler(async () => {});
    h.setSession({ id: 'sess-C' });
    staleToastAction();
    await flushMicrotasks();
    assert.equal(h.writeCalls.length, 0);

    // 3. Stale POST from session C resolving after switching to session D returns false
    const postGate = deferred();
    h.setFetchHandler(async () => {
      await postGate.promise;
      return { ok: true, status: 200, async text() { return '{}'; } };
    });
    h.setLocalText('post-from-C');
    const postPromise = h.transfer.syncBeforePaste();
    await flushMicrotasks();
    h.setSession({ id: 'sess-D' });
    postGate.resolve();
    assert.equal(await postPromise, false);
  } finally {
    clock.restore();
  }
});
