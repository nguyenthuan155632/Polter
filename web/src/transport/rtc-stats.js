// Reading and summarising RTCPeerConnection statistics.
import { live } from './session-store.js';

// Higher rank wins when no transport names a selected candidate pair.
function candidatePairRank(pair) {
  if (pair.selected) return 6;
  if (pair.nominated && pair.state === 'succeeded') return 5;
  if (pair.state === 'succeeded') return 4;
  if (pair.nominated) return 3;
  if (pair.state === 'in-progress') return 2;
  if (pair.state === 'failed') return 1;
  return 0;
}

const isInboundVideo = (report) =>
  report.type === 'inbound-rtp' && (report.kind === 'video' || report.mediaType === 'video');

/**
 * One-line, address-free summary of a stats report: received video bytes and decoded
 * frames, the active candidate pair and the local and remote candidate kinds.
 */
export function describeRtcStats(stats) {
  if (!stats) return null;
  let receivedBytes = 0;
  let decodedFrames = 0;
  let selectedPairId = null;
  let bestPair = null;
  let bestRank = -1;
  const localKinds = new Set();
  const remoteKinds = new Set();
  for (const report of stats.values()) {
    if (isInboundVideo(report)) {
      receivedBytes = Number(report.bytesReceived || 0);
      decodedFrames = Number(report.framesDecoded || 0);
    } else if (report.type === 'transport' && report.selectedCandidatePairId) {
      selectedPairId = report.selectedCandidatePairId;
    } else if (report.type === 'candidate-pair') {
      const rank = candidatePairRank(report);
      if (rank > bestRank) {
        bestRank = rank;
        bestPair = report;
      }
    } else if (report.type === 'local-candidate') {
      localKinds.add(`${report.candidateType || '?'}/${report.protocol || '?'}`);
    } else if (report.type === 'remote-candidate') {
      remoteKinds.add(`${report.candidateType || '?'}/${report.protocol || '?'}`);
    }
  }
  const pair = (selectedPairId && stats.get?.(selectedPairId)) || bestPair;
  let pairText = 'none';
  if (pair) {
    const local = pair.localCandidateId ? stats.get?.(pair.localCandidateId) : null;
    const remote = pair.remoteCandidateId ? stats.get?.(pair.remoteCandidateId) : null;
    const protocol = local?.protocol || remote?.protocol || '?';
    pairText = `${pair.state || 'unknown'}(${local?.candidateType || '?'}->${remote?.candidateType || '?'},${protocol})`;
  }
  return [
    `rxBytes=${receivedBytes}`,
    `decFrames=${decodedFrames}`,
    `pair=${pairText}`,
    `local=${localKinds.size ? [...localKinds].join('+') : 'none'}`,
    `remote=${remoteKinds.size ? [...remoteKinds].join('+') : 'none'}`,
  ].join(', ');
}

/** Summarises a report and keeps it as the latest summary when it belongs to the current session (or there is none). */
export function rememberRtcStats(stats, pc = live.session?.pc) {
  const summary = describeRtcStats(stats);
  if (summary && (!live.session || live.session.pc === pc)) live.rtcSummary = summary;
  return summary;
}

/** Fetches fresh stats (waiting at most timeoutMs) and resolves to the newest summary available. */
export async function sampleRtcStats(pc = live.session?.pc, timeoutMs = 250) {
  if (!pc || pc.connectionState === 'closed') return live.rtcSummary;
  let timer;
  try {
    const stats = await Promise.race([
      pc.getStats(),
      new Promise((resolve) => {
        timer = setTimeout(() => resolve(null), timeoutMs);
      }),
    ]);
    return (stats ? rememberRtcStats(stats, pc) : null) || live.rtcSummary;
  } catch {
    return live.rtcSummary;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * True when an automatic-codec HEVC stream receives frames and packets without loss
 * but decodes none, after a keyframe was requested: the browser accepted HEVC it cannot play.
 */
export function looksLikeHevcDecodeStall({
  diagBefore,
  diagAfter,
  keyframeRequested,
  codecPref,
  hostSupportsH264,
  alreadyFellBack,
  streamReady,
} = {}) {
  if (!diagBefore || !diagAfter) return false;
  return (
    codecPref === 'auto' &&
    !alreadyFellBack &&
    hostSupportsH264 === true &&
    keyframeRequested === true &&
    /h265|hevc/i.test(diagAfter.codec || '') &&
    !streamReady &&
    diagAfter.framesDecoded === 0 &&
    Math.max(diagBefore.packetsLost || 0, diagAfter.packetsLost || 0) === 0 &&
    (diagAfter.framesReceived || 0) >= 2 &&
    (diagAfter.packetsReceived || 0) >= 30 &&
    (diagAfter.framesReceived || 0) - (diagBefore.framesReceived || 0) >= 2 &&
    (diagAfter.packetsReceived || 0) - (diagBefore.packetsReceived || 0) >= 15
  );
}

/** Counts consecutive HEVC decode stalls; record() answers true from the second one on. */
export function createHevcStallCounter() {
  let consecutive = 0;
  return {
    reset() {
      consecutive = 0;
    },
    get count() {
      return consecutive;
    },
    record(sample) {
      consecutive = looksLikeHevcDecodeStall(sample) ? consecutive + 1 : 0;
      return consecutive >= 2;
    },
  };
}

/** Counters of the inbound video stream (frames, packets, loss and codec MIME type), or null. */
/**
 * Number of video frames the peer connection has decoded so far, or null when it cannot be read
 * (no connection, stats unavailable, no inbound video yet).
 */
export async function readDecodedFrames(pc) {
  if (!pc || typeof pc.getStats !== 'function') return null;
  try {
    const stats = await pc.getStats();
    for (const report of stats.values()) {
      if (isInboundVideo(report)) return Number(report.framesDecoded || 0);
    }
  } catch {
    return null;
  }
  return null;
}

export async function readVideoInbound(pc) {
  try {
    const stats = await pc.getStats();
    rememberRtcStats(stats, pc);
    for (const report of stats.values()) {
      if (isInboundVideo(report)) {
        const codec = report.codecId ? stats.get?.(report.codecId)?.mimeType || '' : '';
        return {
          framesDecoded: Number(report.framesDecoded || 0),
          framesReceived: Number(report.framesReceived || 0),
          packetsReceived: Number(report.packetsReceived || 0),
          packetsLost: Number(report.packetsLost || 0),
          codec,
        };
      }
    }
  } catch {}
  return null;
}
