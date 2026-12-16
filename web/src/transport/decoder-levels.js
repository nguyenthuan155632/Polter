// What the browser's video decoder can play: H.264 and HEVC level ladders, the largest
// picture each level carries, and MediaCapabilities answers cached per user agent.
import { DECODE_CACHE_KEY } from '../core/storage-keys.js';

const rung = (id, perFrame, perSecond) => ({ id, perFrame, perSecond });

/** H.264 levels 3.1 to 5.2: level_idc with its macroblock budgets (16 x 16 pixel units). */
const H264_LADDER = {
  unit: 16,
  sideLimit: () => Infinity,
  rungs: [
    rung(0x1f, 3600, 108000),
    rung(0x20, 5120, 216000),
    rung(0x28, 8192, 245760),
    rung(0x2a, 8704, 522240),
    rung(0x32, 22080, 589824),
    rung(0x33, 36864, 983040),
    rung(0x34, 36864, 2073600),
  ],
};

/** HEVC Main levels 1 to 6.2 (8K at 120 fps): level-id with its luma sample budgets. */
const HEVC_LADDER = {
  unit: 1,
  sideLimit: ({ perFrame }) => Math.sqrt(perFrame * 8),
  rungs: [
    rung(30, 36864, 552960),
    rung(60, 122880, 3686400),
    rung(63, 245760, 7372800),
    rung(90, 552960, 16588800),
    rung(93, 983040, 33177600),
    rung(120, 2228224, 66846720),
    rung(123, 2228224, 133693440),
    rung(150, 8912896, 267386880),
    rung(153, 8912896, 534773760),
    rung(156, 8912896, 1069547520),
    rung(180, 35651584, 1069547520),
    rung(183, 35651584, 2139095040),
    rung(186, 35651584, 4278190080),
  ],
};

export const canAskDecoder = () => Boolean(navigator.mediaCapabilities?.decodingInfo);

/** Index of the lowest rung that carries the picture at this frame rate; the top rung when none does. */
function neededRung(ladder, { pixelWidth, pixelHeight }, fps) {
  const units = Math.ceil(pixelWidth / ladder.unit) * Math.ceil(pixelHeight / ladder.unit);
  const longSide = Math.max(pixelWidth, pixelHeight);
  const index = ladder.rungs.findIndex((level) =>
    units <= level.perFrame && units * fps <= level.perSecond && longSide <= ladder.sideLimit(level));
  return index === -1 ? ladder.rungs.length - 1 : index;
}

const toEven = (value) => Math.max(2, Math.floor(value / 2) * 2);

/** Largest even [width, height] with the picture's aspect ratio that a rung carries at this frame rate. */
function largestFit(ladder, level, { pixelWidth, pixelHeight }, fps) {
  const budget = Math.min(level.perFrame, Math.floor(level.perSecond / fps));
  const longSide = ladder.sideLimit(level);
  const full = [toEven(pixelWidth), toEven(pixelHeight)];
  const scaled = (factor) => full.map((side) => toEven(side * factor));
  const carried = ([width, height]) =>
    Math.ceil(width / ladder.unit) * Math.ceil(height / ladder.unit) <= budget &&
    Math.max(width, height) <= longSide;
  if (carried(full)) return full;
  // Bisect the scale factor: `fitting` always fits, `tooBig` never does.
  let fitting = 0;
  let tooBig = 1;
  for (let round = 0; round < 40; round += 1) {
    const middle = (fitting + tooBig) / 2;
    if (carried(scaled(middle))) fitting = middle;
    else tooBig = middle;
  }
  return scaled(fitting);
}

function loadVerdicts() {
  try {
    const stored = JSON.parse(localStorage.getItem(DECODE_CACHE_KEY) || 'null');
    const usable = stored?.ua === navigator.userAgent && stored.map && typeof stored.map === 'object';
    if (usable) return stored;
  } catch {
    // An unreadable cache starts over.
  }
  return { ua: navigator.userAgent, map: {} };
}

function storeVerdict(key, verdict) {
  try {
    const verdicts = loadVerdicts();
    verdicts.map[key] = verdict;
    localStorage.setItem(DECODE_CACHE_KEY, JSON.stringify(verdicts));
  } catch {
    // Without storage the decoder is simply asked again next time.
  }
}

/**
 * Asks MediaCapabilities whether a WebRTC stream of `contentType` at this size and frame rate
 * satisfies `accept(info)`. Answers are cached under `${label}:${width}x${height}@${fps}`;
 * a decoder that gives no answer counts as a refusal and is not cached.
 */
async function askDecoder(label, contentType, [width, height], fps, accept) {
  const key = `${label}:${width}x${height}@${fps}`;
  const known = loadVerdicts().map[key];
  if (typeof known === 'boolean') return known;
  const video = {
    contentType,
    width,
    height,
    framerate: fps,
    bitrate: Math.min(50000000, Math.round(width * height * fps * 0.12)),
  };
  const info = await navigator.mediaCapabilities.decodingInfo({ type: 'webrtc', video }).catch(() => null);
  if (!info) return false;
  const verdict = Boolean(accept(info));
  storeVerdict(key, verdict);
  return verdict;
}

/**
 * Highest HEVC rung (at most the one this picture needs) that the decoder reports as supported
 * and smooth, and power efficient when `efficientOnly` is set, as { id, size }; null if none.
 * The search walks down from the needed level; the browser's default level-id is not a cap.
 */
export async function playableHevc(picture, fps, efficientOnly = true) {
  if (!canAskDecoder()) return null;
  const label = efficientOnly ? 'hevc' : 'hevc-s';
  const accept = (info) => info.supported && info.smooth && (!efficientOnly || info.powerEfficient);
  for (let index = neededRung(HEVC_LADDER, picture, fps); index >= 0; index -= 1) {
    const level = HEVC_LADDER.rungs[index];
    const size = largestFit(HEVC_LADDER, level, picture, fps);
    const mime = `video/H265;profile-id=1;tx-mode=SRST;level-id=${level.id}`;
    if (await askDecoder(`${label}:${level.id}`, mime, size, fps, accept)) return { id: level.id, size };
  }
  return null;
}

/**
 * H.264 profile-level-id that raises `offered` (6 hex digits) to the highest level the decoder
 * confirms as supported and smooth for this picture, or null when the offer is already high
 * enough or nothing higher is confirmed.
 */
export async function raisedH264Profile(offered, picture, fps) {
  const offeredLevel = parseInt(offered.slice(-2), 16);
  const top = neededRung(H264_LADDER, picture, fps);
  if (offeredLevel >= H264_LADDER.rungs[top].id) return null;
  const accept = (info) => info.supported && info.smooth;
  for (let index = top; index >= 0; index -= 1) {
    const level = H264_LADDER.rungs[index];
    if (level.id <= offeredLevel) break;
    const profile = offered.slice(0, 4) + level.id.toString(16).padStart(2, '0');
    const size = largestFit(H264_LADDER, level, picture, fps);
    const mime = `video/H264;packetization-mode=1;profile-level-id=${profile}`;
    if (await askDecoder(`h264:${profile}`, mime, size, fps, accept)) return profile;
  }
  return null;
}
