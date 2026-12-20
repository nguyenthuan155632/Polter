// Turns the browser's WebRTC statistics into per-second readings of the incoming video.

const wholeOrNull = (value, scale = 1) => (Number.isFinite(value) ? Math.round(value * scale) : null);
const grown = (now, before) => Math.max(0, now - before);

// The incoming video stream, its codec and the candidate pair in use.
function pickVideo(report) {
  let video;
  let route;
  for (const entry of report.values()) {
    if (entry.type === 'inbound-rtp' && entry.kind === 'video') video = entry;
    else if (entry.type === 'candidate-pair' && entry.nominated && entry.state === 'succeeded') route = entry;
  }
  return { video, route, codec: video?.codecId ? report.get(video.codecId) : undefined };
}

/**
 * Link quality from round-trip time and packet loss: 'err' at or above the `bad` limits,
 * 'warn' at or above the `fair` limits, else 'ok'. Limits are { rttMs, lossPct }.
 */
export function gradeLink({ rttMs, lossPct }, { fair, bad }) {
  const reaches = (limit) => (rttMs !== null && rttMs >= limit.rttMs) || lossPct >= limit.lossPct;
  if (reaches(bad)) return 'err';
  return reaches(fair) ? 'warn' : 'ok';
}

export class StreamMeter {
  /** Counters of the previous reading and the session they belong to. */
  #last = null;

  forget() {
    this.#last = null;
  }

  /**
   * Reads one statistics report of `session`. Answers null without incoming video, else
   * { codec, fps, rttMs, mbps, lossPct, packets, framesDropped, frames, bytes, keyAsks,
   * bufferMs, decodeMs, compared }. `keyAsks` counts the key frames this browser asked the
   * host for (picture loss reports), whose answers are large frames that are not new content. `bufferMs` is the mean wait of a frame in the jitter buffer and
   * `decodeMs` the mean time its decoding took.
   * Those from mbps on describe the time since the previous reading of the same session
   * (`frames` and `bytes` per second); `compared` is false (and mbps null, the others 0) when
   * there is none.
   */
  read(report, session) {
    const { video, route, codec } = pickVideo(report);
    if (!video) return null;
    const counters = {
      session,
      at: video.timestamp,
      bytes: video.bytesReceived ?? 0,
      received: video.packetsReceived ?? 0,
      lost: video.packetsLost ?? 0,
      dropped: video.framesDropped ?? 0,
      frames: video.framesReceived ?? video.framesDecoded ?? 0,
      buffered: video.jitterBufferDelay ?? 0,
      emitted: video.jitterBufferEmittedCount ?? 0,
      decoding: video.totalDecodeTime ?? 0,
      decoded: video.framesDecoded ?? 0,
      asks: (video.pliCount ?? 0) + (video.firCount ?? 0),
    };
    const before = this.#last;
    this.#last = counters;
    const reading = {
      codec: codec?.mimeType ? codec.mimeType.split('/')[1]?.toUpperCase() : null,
      fps: wholeOrNull(video.framesPerSecond),
      rttMs: wholeOrNull(route?.currentRoundTripTime, 1000),
      mbps: null,
      lossPct: 0,
      packets: 0,
      framesDropped: 0,
      frames: 0,
      bytes: 0,
      keyAsks: 0,
      bufferMs: null,
      decodeMs: null,
      compared: false,
    };
    if (before?.session !== session || !(counters.at > before.at)) return reading;

    const seconds = (counters.at - before.at) / 1000;
    const lost = grown(counters.lost, before.lost);
    const packets = grown(counters.received, before.received) + lost;
    // Mean milliseconds per frame of a running total of seconds, or null without frames.
    const perFrame = (total, count) =>
      counters[count] > before[count]
        ? Math.round((grown(counters[total], before[total]) * 1000) / (counters[count] - before[count]))
        : null;
    return {
      ...reading,
      mbps: ((counters.bytes - before.bytes) * 8) / (seconds * 1e6),
      lossPct: packets > 0 ? (lost * 100) / packets : 0,
      packets,
      framesDropped: grown(counters.dropped, before.dropped),
      frames: grown(counters.frames, before.frames) / seconds,
      bytes: grown(counters.bytes, before.bytes) / seconds,
      keyAsks: grown(counters.asks, before.asks),
      bufferMs: perFrame('buffered', 'emitted'),
      decodeMs: perFrame('decoding', 'decoded'),
      compared: true,
    };
  }
}
