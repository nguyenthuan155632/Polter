// Codec choice and SDP offer tuning: the browser's default offer under-states what its
// decoder can do, so the offer is raised to the H.264 / HEVC levels the decoder confirms.
import { DECODE_CACHE_KEY } from '../core/storage-keys.js';

// H.264 levels as [level_idc, max macroblocks per frame, max macroblocks per second].
const H264_LEVELS = [
  [0x1f, 3600, 108000], [0x20, 5120, 216000], [0x28, 8192, 245760],
  [0x2a, 8704, 522240], [0x32, 22080, 589824], [0x33, 36864, 983040],
  [0x34, 36864, 2073600],
];

// HEVC Main levels up to 6.2 (8K at 120 fps) as [level-id, max luma samples per frame, per second].
const HEVC_LEVELS = [
  [30, 36864, 552960], [60, 122880, 3686400], [63, 245760, 7372800],
  [90, 552960, 16588800], [93, 983040, 33177600], [120, 2228224, 66846720],
  [123, 2228224, 133693440], [150, 8912896, 267386880], [153, 8912896, 534773760],
  [156, 8912896, 1069547520], [180, 35651584, 1069547520], [183, 35651584, 2139095040],
  [186, 35651584, 4278190080],
];

/** Upper-case codec name without the 'video/' prefix or dots: 'video/H264' -> 'H264'. */
export function normalizeCodecName(name) {
  return String(name)
    .replace(/^video\//i, '')
    .replaceAll('.', '')
    .toUpperCase();
}

const evenFloor = (value) => Math.max(2, Math.floor(value / 2) * 2);

// Largest even size with the source aspect ratio that fits a level's frame and rate budget
// (blockSize 16 counts H.264 macroblocks, 1 counts HEVC luma samples).
function fitToLevel(width, height, fps, blockSize, perFrame, perSecond, maxSide = Infinity) {
  const sourceWidth = evenFloor(width);
  const sourceHeight = evenFloor(height);
  const budget = Math.min(perFrame, Math.floor(perSecond / fps));
  const fits = (w, h) =>
    Math.ceil(w / blockSize) * Math.ceil(h / blockSize) <= budget && Math.max(w, h) <= maxSide;
  if (fits(sourceWidth, sourceHeight)) return [sourceWidth, sourceHeight];
  let low = 0;
  let high = 1;
  for (let i = 0; i < 40; i++) {
    const scale = (low + high) / 2;
    const w = evenFloor(sourceWidth * scale);
    const h = evenFloor(sourceHeight * scale);
    if (fits(w, h)) low = scale;
    else high = scale;
  }
  return [evenFloor(sourceWidth * low), evenFloor(sourceHeight * low)];
}

function readDecodeCache() {
  try {
    const raw = localStorage.getItem(DECODE_CACHE_KEY);
    if (!raw) return { ua: navigator.userAgent, map: {} };
    const parsed = JSON.parse(raw);
    if (parsed && parsed.ua === navigator.userAgent && parsed.map && typeof parsed.map === 'object') {
      return parsed;
    }
  } catch {}
  return { ua: navigator.userAgent, map: {} };
}

// MediaCapabilities.decodingInfo for a WebRTC video configuration, cached per user agent.
async function decoderAccepts(cacheKey, video, accept) {
  const cache = readDecodeCache();
  if (typeof cache.map[cacheKey] === 'boolean') return cache.map[cacheKey];
  const info = await navigator.mediaCapabilities.decodingInfo({ type: 'webrtc', video }).catch(() => null);
  if (!info) return false;
  const ok = Boolean(accept(info));
  try {
    const fresh = readDecodeCache();
    fresh.map[cacheKey] = ok;
    localStorage.setItem(DECODE_CACHE_KEY, JSON.stringify(fresh));
  } catch {}
  return ok;
}

// Parses an fmtp parameter list ('a=1;b=2') into a Map of lower-case keys and values.
const fmtpParams = (text) => new Map(text.toLowerCase().split(';').map((field) => field.trim().split('=')));

// HEVC Main profile, Main tier, single RTP stream (RFC 7798 defaults apply to missing fields).
const isMainProfileSingleStream = (params) =>
  (params.get('profile-id') ?? '1') === '1' &&
  (params.get('tier-flag') ?? '0') === '0' &&
  (params.get('tx-mode') ?? 'srst') === 'srst';

function receiverHasUsableHevc(receiverCodecs) {
  for (const { mimeType, sdpFmtpLine = '' } of receiverCodecs) {
    if (mimeType.toLowerCase() !== 'video/h265') continue;
    if (isMainProfileSingleStream(fmtpParams(sdpFmtpLine))) return true;
  }
  return false;
}

/**
 * Highest HEVC level (at most the one this display needs) that the decoder reports as
 * supported and smooth, and power efficient when requirePowerEfficient is set; null if none.
 */
export async function probeHevcLevel(display, fps, requirePowerEfficient = true) {
  if (!navigator.mediaCapabilities?.decodingInfo) return null;
  const { pixelWidth: width, pixelHeight: height } = display;
  const pixels = width * height;
  const neededIndex = HEVC_LEVELS.findIndex(([, perFrame, perSecond]) =>
    pixels <= perFrame && pixels * fps <= perSecond && Math.max(width, height) <= Math.sqrt(perFrame * 8));
  const startIndex = neededIndex === -1 ? HEVC_LEVELS.length - 1 : neededIndex;

  // Walk down from the needed level; Chrome's default SDP level-id=93 is not used as a cap.
  const cachePrefix = requirePowerEfficient ? 'hevc' : 'hevc-s';
  for (let i = startIndex; i >= 0; i--) {
    const [level, perFrame, perSecond] = HEVC_LEVELS[i];
    const [w, h] = fitToLevel(width, height, fps, 1, perFrame, perSecond, Math.sqrt(perFrame * 8));
    const video = {
      contentType: 'video/H265;profile-id=1;tx-mode=SRST;level-id=' + level,
      width: w,
      height: h,
      framerate: fps,
      bitrate: Math.min(50000000, Math.round(w * h * fps * 0.12)),
    };
    const ok = await decoderAccepts(
      `${cachePrefix}:${level}:${w}x${h}@${fps}`,
      video,
      (info) => info.supported && info.smooth && (!requirePowerEfficient || info.powerEfficient),
    );
    if (ok) return level;
  }
  return null;
}

/**
 * Whether automatic codec selection should ask for HEVC: the host and the browser both offer
 * Main-profile HEVC, the decoder is power efficient at some level, and that level keeps a
 * display of at least 720p at 720p or more.
 */
export async function canAutoSelectHevc(hostCodecs, receiverCodecs, display, fps) {
  if (!hostCodecs.includes('H265') || !navigator.mediaCapabilities?.decodingInfo) return false;
  if (!receiverHasUsableHevc(receiverCodecs)) return false;

  const level = await probeHevcLevel(display, fps, true);
  if (!level) return false;
  const entry = HEVC_LEVELS.find(([candidate]) => candidate === level);
  if (!entry) return false;
  const [, perFrame, perSecond] = entry;
  const [w, h] = fitToLevel(display.pixelWidth, display.pixelHeight, fps, 1, perFrame, perSecond, Math.sqrt(perFrame * 8));
  const minimumPixels = Math.min(display.pixelWidth * display.pixelHeight, 1280 * 720);
  return w * h >= minimumPixels;
}

// Rewrites profile-level-id in packetization-mode=1 fmtp lines through the replacement map.
function raiseH264Levels(sdp, replacements) {
  if (!replacements.size) return sdp;
  return sdp.split('\r\n').map((line) =>
    line.startsWith('a=fmtp:') && line.includes('packetization-mode=1')
      ? line.replace(/profile-level-id=([0-9a-f]{6})\b/i,
        (original, id) => replacements.has(id) ? 'profile-level-id=' + replacements.get(id) : original)
      : line,
  ).join('\r\n');
}

// Sets level-id on Main-profile HEVC fmtp lines of the given payload types when the verified level is higher.
function raiseHevcLevel(sdp, hevcPayloadTypes, verifiedLevel) {
  if (!verifiedLevel || !hevcPayloadTypes.size) return sdp;
  return sdp.split('\r\n').map((line) => {
    const match = /^a=fmtp:(\d+)\s+(.*)$/.exec(line);
    if (!match || !hevcPayloadTypes.has(match[1])) return line;
    const params = fmtpParams(match[2]);
    if (!isMainProfileSingleStream(params)) return line;
    const offeredLevel = Number(params.get('level-id') ?? 93);
    if (verifiedLevel <= offeredLevel) return line;
    if (/\blevel-id=\d+\b/i.test(line)) {
      return line.replace(/\blevel-id=\d+\b/i, 'level-id=' + verifiedLevel);
    }
    return `${line};level-id=${verifiedLevel}`;
  }).join('\r\n');
}

/**
 * Creates the offer, raises its H.264 and HEVC levels to what the decoder supports for this
 * display and frame rate, and sets it as the local description. Browsers that refuse edited
 * fmtp lines get the H.264-only edit, then the untouched offer. Resolves to { hevcLevel }.
 */
export async function applyTunedOffer(pc, display, fps, codec) {
  const offer = await pc.createOffer();
  const requested = String(codec || 'auto').toUpperCase();
  const wantH264 = requested === 'AUTO' || requested === 'H264';
  const wantHevc = requested === 'AUTO' || requested === 'H265' || requested === 'HEVC';
  if ((!wantH264 && !wantHevc) || !navigator.mediaCapabilities?.decodingInfo) {
    await pc.setLocalDescription(offer);
    return { hevcLevel: null };
  }

  const { pixelWidth: width, pixelHeight: height } = display;
  const replacements = new Map();
  let h264Probe = Promise.resolve();
  if (wantH264) {
    const macroblocks = Math.ceil(width / 16) * Math.ceil(height / 16);
    const neededIndex = H264_LEVELS.findIndex(([, perFrame, perSecond]) =>
      macroblocks <= perFrame && macroblocks * fps <= perSecond);
    const startIndex = neededIndex === -1 ? H264_LEVELS.length - 1 : neededIndex;
    const neededLevel = H264_LEVELS[startIndex][0];

    // Chrome offers 720p30 levels even on 4K60-capable hardware: check each H.264 profile
    // that VideoToolbox also produces (Baseline 42e0, High 640c / 6400).
    const offeredIds = new Set([...offer.sdp.matchAll(/profile-level-id=((?:42e0|640c|6400)[0-9a-f]{2})\b/gi)]
      .map((match) => match[1]));
    h264Probe = Promise.all([...offeredIds].map(async (id) => {
      const offeredLevel = parseInt(id.slice(-2), 16);
      if (offeredLevel >= neededLevel) return;
      for (let i = startIndex; i >= 0; i--) {
        const [level, perFrame, perSecond] = H264_LEVELS[i];
        if (level <= offeredLevel) break;
        const raised = id.slice(0, 4) + level.toString(16).padStart(2, '0');
        const [w, h] = fitToLevel(width, height, fps, 16, perFrame, perSecond);
        const video = {
          contentType: 'video/H264;packetization-mode=1;profile-level-id=' + raised,
          width: w,
          height: h,
          framerate: fps,
          bitrate: Math.min(50000000, Math.round(w * h * fps * 0.12)),
        };
        const ok = await decoderAccepts(`h264:${raised}:${w}x${h}@${fps}`, video,
          (info) => info.supported && info.smooth);
        if (ok) {
          replacements.set(id, raised);
          break;
        }
      }
    }));
  }

  const hevcPayloadTypes = new Set(
    wantHevc
      ? [...offer.sdp.matchAll(/^a=rtpmap:(\d+)\s+(?:H265|HEVC)\/90000\b/gim)].map((match) => match[1])
      : [],
  );
  const hevcProbe = hevcPayloadTypes.size
    ? probeHevcLevel(display, fps, requested === 'AUTO')
    : Promise.resolve(null);

  const [, verifiedHevcLevel] = await Promise.all([h264Probe, hevcProbe]);

  const withH264 = raiseH264Levels(offer.sdp, replacements);
  const withBoth = raiseHevcLevel(withH264, hevcPayloadTypes, verifiedHevcLevel);

  if (withBoth === offer.sdp) {
    await pc.setLocalDescription(offer);
    return { hevcLevel: verifiedHevcLevel };
  }

  try {
    await pc.setLocalDescription({ type: offer.type, sdp: withBoth });
  } catch (error) {
    if (error.name !== 'InvalidModificationError') throw error;
    if (withBoth !== withH264 && withH264 !== offer.sdp) {
      try {
        await pc.setLocalDescription({ type: offer.type, sdp: withH264 });
        return { hevcLevel: verifiedHevcLevel };
      } catch (h264Error) {
        if (h264Error.name !== 'InvalidModificationError') throw h264Error;
      }
    }
    await pc.setLocalDescription(offer);
  }
  return { hevcLevel: verifiedHevcLevel };
}
