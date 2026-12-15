// Adapts the video receiver's playout delay to the measured round-trip time.

/**
 * Probes the selected candidate pair at 200 ms, 600 ms, 1.5 s and then every 5 s while
 * connected, and sets the receiver's jitter buffer target: 50 ms at RTT >= 80 ms, 30 ms at
 * >= 20 ms, 0 below 3 ms, the browser default from 3 to 15 ms; 15..20 ms keeps the current target.
 */
export function createPlayoutTuner(pc, isActive) {
  let receiver = null;
  let targetMs = null;
  let timer = null;
  const apply = (ms) => {
    if (!receiver || targetMs === ms) return;
    targetMs = ms;
    if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = ms === null ? null : ms / 1000;
    if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = ms;
  };
  const stop = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
  };
  const probe = async () => {
    if (!isActive() || !receiver || pc.connectionState !== 'connected') return;
    try {
      const report = await pc.getStats();
      if (!isActive()) return;
      let pair = null;
      for (const entry of report.values()) {
        if (entry.type === 'candidate-pair' && (entry.selected || (entry.nominated && entry.state === 'succeeded'))) {
          pair = entry;
          break;
        }
      }
      const rttMs = Number.isFinite(pair?.currentRoundTripTime) ? pair.currentRoundTripTime * 1000 : null;
      if (rttMs !== null) {
        if (rttMs >= 80) apply(50);
        else if (rttMs >= 20) apply(30);
        else if (rttMs < 3) apply(0);
        else if (rttMs < 15) apply(null);
      }
    } catch {}
  };
  const schedule = (delayMs, step = 0) => {
    stop();
    if (!isActive() || pc.connectionState !== 'connected') return;
    timer = setTimeout(async () => {
      timer = null;
      await probe();
      schedule(step === 0 ? 400 : (step === 1 ? 900 : 5000), step + 1);
    }, delayMs);
  };
  return {
    setReceiver(next) {
      receiver = next || null;
    },
    start() {
      schedule(200, 0);
    },
    stop,
  };
}
