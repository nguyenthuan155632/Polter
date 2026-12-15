// Decides when the stream is congested long enough to suggest Data Saver.

/**
 * sample() is fed once per second. The first `warmupTicks` samples are ignored. A sample is
 * congested when, with enough packets to judge, loss is >= 5 %, RTT is >= 220 ms or >= 5
 * frames were dropped. After `requiredStreak` congested samples in a row the detector
 * triggers once (when canTrigger allows it) and stays quiet until reset().
 */
export function createCongestionDetector({ warmupTicks = 5, requiredStreak = 4 } = {}) {
  let ticks = 0;
  let streak = 0;
  let triggered = false;
  return {
    reset() {
      ticks = 0;
      streak = 0;
      triggered = false;
    },
    sample({ rttMs = null, lossPct = 0, pktsDelta = 0, framesDroppedDelta = 0, canTrigger = true } = {}) {
      if (triggered) return { trigger: false, congested: false, streak };
      ticks++;
      if (ticks <= warmupTicks) {
        streak = 0;
        return { trigger: false, congested: false, streak: 0 };
      }
      const packets = Number.isFinite(pktsDelta) ? pktsDelta : 0;
      const loss = Number.isFinite(lossPct) ? lossPct : 0;
      const rtt = Number.isFinite(rttMs) ? rttMs : null;
      const dropped = Number.isFinite(framesDroppedDelta) ? framesDroppedDelta : 0;
      const congested =
        (packets >= 20 && loss >= 5) ||
        (rtt !== null && rtt >= 220 && packets >= 10) ||
        (dropped >= 5 && packets >= 10);
      if (congested) {
        streak++;
        if (streak >= requiredStreak) {
          if (!canTrigger) return { trigger: false, congested: true, streak };
          triggered = true;
          return { trigger: true, congested: true, streak };
        }
        return { trigger: false, congested: true, streak };
      }
      streak = 0;
      return { trigger: false, congested: false, streak: 0 };
    },
  };
}
