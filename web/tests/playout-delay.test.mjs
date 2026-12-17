import assert from 'node:assert/strict';
import test from 'node:test';
import { MAX_TARGET_MS, PlayoutDelay, targetFor } from '../src/transport/playout-delay.js';

test('no path asks the jitter buffer for more than 20 ms', () => {
  assert.equal(MAX_TARGET_MS, 20);
  assert.equal(targetFor(1), 0, 'same machine or segment');
  assert.equal(targetFor(8), null, 'fast LAN: the browser adapts by itself');
  assert.equal(targetFor(17), undefined, 'between two targets: kept');
  for (const rtt of [20, 45, 79, 80, 150, 400]) assert.equal(targetFor(rtt), 20, `${rtt} ms`);
  for (let rtt = 0; rtt < 2000; rtt += 0.5) {
    const target = targetFor(rtt);
    assert.ok(target === null || target === undefined || target <= MAX_TARGET_MS, `${rtt} ms`);
  }
});

test('a relayed session sets 20 ms on the receiver', async () => {
  const receiver = { jitterBufferTarget: null, playoutDelayHint: null };
  const report = new Map([['p', { type: 'candidate-pair', selected: true, currentRoundTripTime: 0.12 }]]);
  const pc = { connectionState: 'connected', getStats: async () => report };
  const delay = new PlayoutDelay(pc, () => true);
  delay.attach(receiver);
  delay.start();
  await new Promise((resolve) => setTimeout(resolve, 260));
  delay.stop();
  assert.equal(receiver.jitterBufferTarget, 20);
  assert.equal(receiver.playoutDelayHint, 0.02);
});
