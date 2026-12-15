import test from 'node:test';
import assert from 'node:assert/strict';

globalThis.window ??= { addEventListener() {}, removeEventListener() {} };
globalThis.document ??= {
  documentElement: { lang: 'en' },
  getElementById: () => null,
  addEventListener() {},
  removeEventListener() {},
};
globalThis.localStorage ??= { getItem: () => null, setItem() {}, removeItem() {} };
globalThis.sessionStorage ??= { getItem: () => null, setItem() {}, removeItem() {} };

const {
  describeRtcStats,
  rememberRtcStats,
  sampleRtcStats,
  looksLikeHevcDecodeStall,
  createHevcStallCounter,
  readVideoInbound,
} = await import('../src/transport/rtc-stats.js');
const { createCongestionDetector } = await import('../src/ui/weak-network.js');

test('describeRtcStats formats succeeded pair and video counters', () => {
  const report = new Map([
    ['in-v', { type: 'inbound-rtp', kind: 'video', bytesReceived: 452100, framesDecoded: 120 }],
    ['tr', { type: 'transport', selectedCandidatePairId: 'cp1' }],
    ['cp1', { type: 'candidate-pair', state: 'succeeded', nominated: true, localCandidateId: 'lc1', remoteCandidateId: 'rc1' }],
    ['lc1', { type: 'local-candidate', candidateType: 'host', protocol: 'udp', address: '100.64.0.2', port: 51234 }],
    ['rc1', { type: 'remote-candidate', candidateType: 'host', protocol: 'udp', address: '100.64.0.1', port: 49152 }],
  ]);
  const out = describeRtcStats(report);
  assert.equal(out, 'rxBytes=452100, decFrames=120, pair=succeeded(host->host,udp), local=host/udp, remote=host/udp');
  assert.doesNotMatch(out, /100\.64\.0\./);
  assert.doesNotMatch(out, /51234|49152/);
});

test('describeRtcStats surfaces failed ICE pair and deduplicates candidate types', () => {
  const report = new Map([
    ['in-v', { type: 'inbound-rtp', kind: 'video', bytesReceived: 0, framesDecoded: 0 }],
    ['cp1', { type: 'candidate-pair', state: 'failed', localCandidateId: 'lc1', remoteCandidateId: 'rc1' }],
    ['lc1', { type: 'local-candidate', candidateType: 'host', protocol: 'udp' }],
    ['lc2', { type: 'local-candidate', candidateType: 'host', protocol: 'udp' }],
    ['lc3', { type: 'local-candidate', candidateType: 'srflx', protocol: 'udp' }],
    ['rc1', { type: 'remote-candidate', candidateType: 'host', protocol: 'udp' }],
  ]);
  assert.equal(
    describeRtcStats(report),
    'rxBytes=0, decFrames=0, pair=failed(host->host,udp), local=host/udp+srflx/udp, remote=host/udp',
  );
});

test('describeRtcStats handles empty report without candidates', () => {
  assert.equal(
    describeRtcStats(new Map()),
    'rxBytes=0, decFrames=0, pair=none, local=none, remote=none',
  );
  assert.equal(describeRtcStats(null), null);
});

test('sampleRtcStats reads fresh stats and falls back to cached stats on closed or slow pc', async () => {
  const cached = new Map([
    ['cp1', { type: 'candidate-pair', state: 'failed', localCandidateId: 'lc1', remoteCandidateId: 'rc1' }],
    ['lc1', { type: 'local-candidate', candidateType: 'host', protocol: 'udp' }],
    ['rc1', { type: 'remote-candidate', candidateType: 'host', protocol: 'udp' }],
  ]);
  rememberRtcStats(cached, null);

  const closedPc = { connectionState: 'closed', getStats: async () => new Map() };
  assert.equal(
    await sampleRtcStats(closedPc, 20),
    'rxBytes=0, decFrames=0, pair=failed(host->host,udp), local=host/udp, remote=host/udp',
  );

  const slowPc = { connectionState: 'connecting', getStats: () => new Promise(() => {}) };
  assert.equal(
    await sampleRtcStats(slowPc, 20),
    'rxBytes=0, decFrames=0, pair=failed(host->host,udp), local=host/udp, remote=host/udp',
  );

  const livePc = {
    connectionState: 'connected',
    getStats: async () => new Map([
      ['in-v', { type: 'inbound-rtp', kind: 'video', bytesReceived: 9876, framesDecoded: 0 }],
      ['cp1', { type: 'candidate-pair', state: 'succeeded', nominated: true, localCandidateId: 'lc1', remoteCandidateId: 'rc1' }],
      ['lc1', { type: 'local-candidate', candidateType: 'host', protocol: 'udp' }],
      ['rc1', { type: 'remote-candidate', candidateType: 'host', protocol: 'udp' }],
    ]),
  };
  assert.equal(
    await sampleRtcStats(livePc, 50),
    'rxBytes=9876, decFrames=0, pair=succeeded(host->host,udp), local=host/udp, remote=host/udp',
  );
});

test('createCongestionDetector ignores idle static desktop and warmup grace', () => {
  const det = createCongestionDetector();

  // First 5 ticks are warmup grace even under heavy congestion
  for (let i = 0; i < 5; i++) {
    const res = det.sample({ rttMs: 400, lossPct: 20, pktsDelta: 100, framesDroppedDelta: 15, isRelay: true });
    assert.equal(res.trigger, false);
    assert.equal(res.streak, 0);
  }

  // Idle static desktop blips (including idle high-RTT relay with 0 traffic) must never trigger
  for (let i = 0; i < 10; i++) {
    assert.equal(det.sample({ rttMs: 25, lossPct: 100, pktsDelta: 1, framesDroppedDelta: 0 }).trigger, false);
    assert.equal(det.sample({ rttMs: 50, lossPct: 10, pktsDelta: 19, framesDroppedDelta: 0 }).trigger, false);
    assert.equal(det.sample({ rttMs: 250, lossPct: 0, pktsDelta: 0, framesDroppedDelta: 0 }).trigger, false);
    assert.equal(det.sample({ rttMs: 300, lossPct: 0, pktsDelta: 5, framesDroppedDelta: 0 }).trigger, false);
    assert.equal(det.sample({ rttMs: 20, lossPct: 0, pktsDelta: 5, framesDroppedDelta: 10 }).trigger, false);
  }
});

test('createCongestionDetector resets on transient 3s spike, triggers once on 4s streak, and re-arms on reset', () => {
  const det = createCongestionDetector();
  for (let i = 0; i < 5; i++) {
    det.sample({ rttMs: 20, lossPct: 0, pktsDelta: 60, framesDroppedDelta: 0, isRelay: false });
  }

  // 3 congested ticks then 1 healthy tick -> resets cleanly
  for (let i = 0; i < 3; i++) {
    const res = det.sample({ rttMs: 40, lossPct: 8, pktsDelta: 50, framesDroppedDelta: 0, isRelay: false });
    assert.equal(res.trigger, false);
    assert.equal(res.streak, i + 1);
  }
  const healthy = det.sample({ rttMs: 25, lossPct: 0, pktsDelta: 50, framesDroppedDelta: 0, isRelay: false });
  assert.equal(healthy.trigger, false);
  assert.equal(healthy.streak, 0);

  // 4 consecutive congested ticks (mixed loss, high RTT with traffic, frame drops) -> defers while canTrigger=false, fires once canTrigger=true
  assert.equal(det.sample({ rttMs: 30, lossPct: 5, pktsDelta: 20, framesDroppedDelta: 0 }).trigger, false);
  assert.equal(det.sample({ rttMs: 220, lossPct: 0, pktsDelta: 10, framesDroppedDelta: 0 }).trigger, false);
  assert.equal(det.sample({ rttMs: 250, lossPct: 0, pktsDelta: 12, framesDroppedDelta: 0 }).trigger, false);
  const deferred = det.sample({ rttMs: 30, lossPct: 0, pktsDelta: 10, framesDroppedDelta: 5, canTrigger: false });
  assert.equal(deferred.trigger, false);
  const fired = det.sample({ rttMs: 30, lossPct: 0, pktsDelta: 10, framesDroppedDelta: 5, canTrigger: true });
  assert.equal(fired.trigger, true);

  // Subsequent congested ticks do not spam
  for (let i = 0; i < 5; i++) {
    assert.equal(det.sample({ rttMs: 500, lossPct: 25, pktsDelta: 80, framesDroppedDelta: 20, isRelay: true }).trigger, false);
  }

  // reset() re-arms with fresh 5-tick warmup
  det.reset();
  for (let i = 0; i < 5; i++) {
    assert.equal(det.sample({ rttMs: 400, lossPct: 15, pktsDelta: 80, framesDroppedDelta: 10, isRelay: true }).trigger, false);
  }
  for (let i = 0; i < 3; i++) {
    assert.equal(det.sample({ rttMs: 400, lossPct: 15, pktsDelta: 80, framesDroppedDelta: 10, isRelay: true }).trigger, false);
  }
  assert.equal(det.sample({ rttMs: 400, lossPct: 15, pktsDelta: 80, framesDroppedDelta: 10, isRelay: true }).trigger, true);
});

test('looksLikeHevcDecodeStall guards against false positives on healthy, partial, or lossy streams', () => {
  const baseBefore = { framesDecoded: 0, framesReceived: 2, packetsReceived: 20, packetsLost: 0, codec: 'video/H265' };
  const baseAfter = { framesDecoded: 0, framesReceived: 6, packetsReceived: 55, packetsLost: 0, codec: 'video/H265' };
  const base = {
    diagBefore: baseBefore,
    diagAfter: baseAfter,
    keyframeRequested: true,
    codecPref: 'auto',
    hostSupportsH264: true,
    alreadyFellBack: false,
    streamReady: false,
  };

  assert.equal(looksLikeHevcDecodeStall(base), true);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, codec: 'video/HEVC' } }), true);

  // Never fall back twice or when healthy
  assert.equal(looksLikeHevcDecodeStall({ ...base, alreadyFellBack: true }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, framesDecoded: 1 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, streamReady: true }), false);

  // Closed/delayed input channel, partial/stalled delivery, or any packet loss never qualify
  assert.equal(looksLikeHevcDecodeStall({ ...base, keyframeRequested: false }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, framesReceived: 1 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, framesReceived: 3 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, packetsReceived: 29 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, packetsReceived: 34 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagBefore: { ...baseBefore, packetsLost: 1 }, diagAfter: { ...baseAfter, packetsLost: 1 } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, packetsLost: 1 } }), false);

  // Explicit user codec preference, non-HEVC codec, or missing host H264 never qualify
  assert.equal(looksLikeHevcDecodeStall({ ...base, codecPref: 'H265' }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, codecPref: 'H264' }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, codec: 'video/H264' } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, diagAfter: { ...baseAfter, codec: '' } }), false);
  assert.equal(looksLikeHevcDecodeStall({ ...base, hostSupportsH264: false }), false);
});

test('createHevcStallCounter enforces failure->success->failure reset and delayed channel guard', () => {
  const before = { framesDecoded: 0, framesReceived: 2, packetsReceived: 20, packetsLost: 0, codec: 'video/H265' };
  const after = { framesDecoded: 0, framesReceived: 6, packetsReceived: 55, packetsLost: 0, codec: 'video/H265' };
  const base = {
    diagBefore: before,
    diagAfter: after,
    keyframeRequested: true,
    codecPref: 'auto',
    hostSupportsH264: true,
    alreadyFellBack: false,
    streamReady: false,
  };
  const tracker = createHevcStallCounter();

  // Delayed input channel (keyframeRequested=false) must not count
  assert.equal(tracker.record({ ...base, keyframeRequested: false }), false);
  assert.equal(tracker.count, 0);

  // failure -> success (reset on first frame) -> failure must NOT trigger fallback
  assert.equal(tracker.record(base), false);
  assert.equal(tracker.count, 1);
  tracker.reset();
  assert.equal(tracker.count, 0);
  assert.equal(tracker.record(base), false);
  assert.equal(tracker.count, 1);

  // Second consecutive lossless failure with sent keyframe request triggers fallback
  assert.equal(tracker.record(base), true);
  assert.equal(tracker.count, 2);
});

test('readVideoInbound reads framesDecoded, framesReceived, packetsReceived, packetsLost, and codec mimeType', async () => {
  const pc = {
    getStats: async () => new Map([
      ['c1', { type: 'codec', mimeType: 'video/H265' }],
      ['in-v', { type: 'inbound-rtp', kind: 'video', codecId: 'c1', framesDecoded: 0, framesReceived: 4, packetsReceived: 64, packetsLost: 2 }],
    ]),
  };
  assert.deepEqual(await readVideoInbound(pc), {
    framesDecoded: 0,
    framesReceived: 4,
    packetsReceived: 64,
    packetsLost: 2,
    codec: 'video/H265',
  });
});
