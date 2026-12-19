// Reading and summarising RTCPeerConnection statistics.
import { live } from './session-store.js';

const carriesVideo = (entry) =>
  entry.type === 'inbound-rtp' && (entry.kind === 'video' || entry.mediaType === 'video');

function firstInboundVideo(stats) {
  for (const entry of stats.values()) {
    if (carriesVideo(entry)) return entry;
  }
  return null;
}

// Preference among candidate pairs when no transport names the selected one; higher wins.
function pairScore({ selected, nominated, state }) {
  if (selected) return 6;
  if (state === 'succeeded') return nominated ? 5 : 4;
  if (nominated) return 3;
  if (state === 'in-progress') return 2;
  return state === 'failed' ? 1 : 0;
}

const candidateKind = (candidate) => `${candidate?.candidateType || '?'}/${candidate?.protocol || '?'}`;

function describePair(stats, pair) {
  if (!pair) return 'none';
  const local = pair.localCandidateId ? stats.get?.(pair.localCandidateId) : null;
  const remote = pair.remoteCandidateId ? stats.get?.(pair.remoteCandidateId) : null;
  const route = `${local?.candidateType || '?'}->${remote?.candidateType || '?'}`;
  return `${pair.state || 'unknown'}(${route},${local?.protocol || remote?.protocol || '?'})`;
}

/**
 * One-line, address-free summary of a stats report: received video bytes and decoded
 * frames, the active candidate pair and the local and remote candidate kinds.
 */
export function describeRtcStats(stats) {
  if (!stats) return null;
  const kinds = { 'local-candidate': new Set(), 'remote-candidate': new Set() };
  let video = null;
  let namedPairId = null;
  let topPair = null;
  let topScore = -1;
  for (const entry of stats.values()) {
    switch (entry.type) {
      case 'inbound-rtp':
        if (carriesVideo(entry)) video = entry;
        break;
      case 'transport':
        namedPairId = entry.selectedCandidatePairId || namedPairId;
        break;
      case 'candidate-pair': {
        const score = pairScore(entry);
        if (score > topScore) [topPair, topScore] = [entry, score];
        break;
      }
      case 'local-candidate':
      case 'remote-candidate':
        kinds[entry.type].add(candidateKind(entry));
        break;
    }
  }
  const pair = (namedPairId && stats.get?.(namedPairId)) || topPair;
  const listed = (set) => [...set].join('+') || 'none';
  return [
    `rxBytes=${Number(video?.bytesReceived || 0)}`,
    `decFrames=${Number(video?.framesDecoded || 0)}`,
    `pair=${describePair(stats, pair)}`,
    `local=${listed(kinds['local-candidate'])}`,
    `remote=${listed(kinds['remote-candidate'])}`,
  ].join(', ');
}

/** Summarises a report and keeps it as the latest summary when it belongs to the current session (or there is none). */
export function rememberRtcStats(stats, pc = live.session?.pc) {
  const summary = describeRtcStats(stats);
  const current = !live.session || live.session.pc === pc;
  if (summary && current) live.rtcSummary = summary;
  return summary;
}

/** Fetches fresh stats (waiting at most timeoutMs) and resolves to the newest summary available. */
export async function sampleRtcStats(pc = live.session?.pc, timeoutMs = 250) {
  if (pc && pc.connectionState !== 'closed') {
    let deadline;
    try {
      const stats = await Promise.race([
        pc.getStats(),
        new Promise((resolve) => {
          deadline = setTimeout(resolve, timeoutMs, null);
        }),
      ]);
      if (stats) return rememberRtcStats(stats, pc) || live.rtcSummary;
    } catch {
      // Unreadable stats fall back to the last summary.
    } finally {
      clearTimeout(deadline);
    }
  }
  return live.rtcSummary;
}

/**
 * True when an automatic-codec HEVC stream receives frames and packets without loss
 * but decodes none, after a keyframe was requested: the browser accepted HEVC it cannot play.
 * `mayDropColour` counts any HEVC stream, whatever the codec choice: one in a 10-bit or
 * 4:4:4 colour format can go back to the standard format first.
 *
 * `before` and `after` are two readVideoInbound() samples around the keyframe request;
 * `showing` tells whether the video element already has a picture.
 */
export function looksLikeHevcDecodeStall({
  before,
  after,
  askedKeyframe,
  codecChoice,
  h264Offered,
  fellBack,
  showing,
  mayDropColour = false,
} = {}) {
  if (!before || !after) return false;
  const mayFallBack = mayDropColour === true || (codecChoice === 'auto' && !fellBack && h264Offered === true);
  if (!mayFallBack || askedKeyframe !== true || showing) return false;
  if (after.framesDecoded !== 0 || !/h265|hevc/i.test(after.codec || '')) return false;
  const lossless = Math.max(before.packetsLost || 0, after.packetsLost || 0) === 0;
  const frames = after.framesReceived || 0;
  const packets = after.packetsReceived || 0;
  return (
    lossless &&
    frames >= 2 &&
    packets >= 30 &&
    frames - (before.framesReceived || 0) >= 2 &&
    packets - (before.packetsReceived || 0) >= 15
  );
}

/** Counts consecutive HEVC decode stalls; record() answers true from the second one on. */
export function createHevcStallCounter() {
  const counter = {
    count: 0,
    reset() {
      counter.count = 0;
    },
    record(sample) {
      counter.count = looksLikeHevcDecodeStall(sample) ? counter.count + 1 : 0;
      return counter.count >= 2;
    },
  };
  return counter;
}

/**
 * Number of video frames the peer connection has decoded so far, or null when it cannot be read
 * (no connection, stats unavailable, no inbound video yet).
 */
export async function countDecodedFrames(pc) {
  if (typeof pc?.getStats !== 'function') return null;
  try {
    const video = firstInboundVideo(await pc.getStats());
    return video ? Number(video.framesDecoded || 0) : null;
  } catch {
    return null;
  }
}

const VIDEO_COUNTERS = ['framesDecoded', 'framesReceived', 'framesDropped', 'totalDecodeTime', 'packetsReceived', 'packetsLost'];

/** Counters of the inbound video stream (frames, decode time, packets, loss and codec MIME type), or null. */
export async function readVideoInbound(pc) {
  try {
    const stats = await pc.getStats();
    rememberRtcStats(stats, pc);
    const video = firstInboundVideo(stats);
    if (!video) return null;
    const sample = { codec: (video.codecId && stats.get?.(video.codecId)?.mimeType) || '' };
    for (const counter of VIDEO_COUNTERS) sample[counter] = Number(video[counter] || 0);
    return sample;
  } catch {
    return null;
  }
}
