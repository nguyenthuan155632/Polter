import assert from 'node:assert/strict';
import test from 'node:test';

const { TargetProbe } = await import('../src/transfer/drop-probe.js');

test('the drop probe asks the host only while it can tell what lies at a point', async () => {
  const asked = [];
  globalThis.fetch = async (url) => {
    asked.push(url);
    return { ok: true, json: async () => ({ kind: 'downloads' }) };
  };
  let dropAtPoint = false;
  const drag = { depth: 1, overZones: false, at: { x: 5, y: 5 } };
  const probe = new TargetProbe({
    drag,
    locate: () => ({ x: 0.5, y: 0.5 }),
    displayId: () => 'd1',
    report() {},
    enabled: () => dropAtPoint,
  });
  probe.consider(5, 5);
  await new Promise((resolve) => setTimeout(resolve, 200));
  assert.equal(asked.length, 0, 'a host with dropAtPoint false is not asked');
  dropAtPoint = true;
  probe.consider(5, 5);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(asked.length, 1);
  probe.reset();
});
