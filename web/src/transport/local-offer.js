// The viewer's side of offer/answer: which codec to ask for, the receiver's codec order,
// an SDP offer raised to the H.264 / HEVC levels the decoder confirms (browsers under-state
// them), and the body of POST /api/offer.
import { contentPriority } from '../app/preferences.js';
import { colourNeedsHevc, HEVC_COLOUR_PROFILES, hevcProfileOf } from './colour-format.js';
import { canAskDecoder, playableHevc, raisedH264Profile } from './decoder-levels.js';

/** Upper-case codec name without the 'video/' prefix or dots: 'video/H264' -> 'H264'. */
export function normalizeCodecName(name) {
  return String(name).replace(/^video\//i, '').replaceAll('.', '').toUpperCase();
}

/** The display's pixel size rounded to even numbers, which is what the host encodes. */
export function streamPicture(display) {
  const even = (pixels) => Math.max(2, Math.floor(Math.round(pixels) / 2) * 2);
  return { pixelWidth: even(display.pixelWidth), pixelHeight: even(display.pixelHeight) };
}

// Parses an fmtp parameter list ('a=1;b=2') into a Map of lower-case names and values.
function parseFmtp(text) {
  const fields = new Map();
  for (const part of text.toLowerCase().split(';')) {
    const [name, value] = part.trim().split('=');
    fields.set(name, value);
  }
  return fields;
}

// HEVC Main profile, Main tier, single RTP stream; RFC 7798 implies these when a field is absent.
const HEVC_BASELINE = [['profile-id', '1'], ['tier-flag', '0'], ['tx-mode', 'srst']];
const isBaselineHevc = (fields) =>
  HEVC_BASELINE.every(([name, implied]) => (fields.get(name) ?? implied) === implied);

/**
 * Whether automatic codec selection should ask for HEVC: the host and the browser both offer
 * Main-profile HEVC, the decoder is power efficient at some level, and that level keeps a
 * display of at least 720p at 720p or more.
 */
async function canAutoSelectHevc(hostCodecs, receiverCodecs, picture, fps) {
  if (!hostCodecs.includes('H265') || !canAskDecoder()) return false;
  const offered = receiverCodecs.some(({ mimeType, sdpFmtpLine = '' }) =>
    mimeType.toLowerCase() === 'video/h265' && isBaselineHevc(parseFmtp(sdpFmtpLine)));
  if (!offered) return false;
  const playable = await playableHevc(picture, fps, true);
  if (!playable) return false;
  const [width, height] = playable.size;
  return width * height >= Math.min(picture.pixelWidth * picture.pixelHeight, 1280 * 720);
}

/**
 * Settles the codec of a new session. `choice` is the user's preference ('auto' or a codec
 * name); `avoidHevc` turns an automatic choice into H.264 after HEVC failed to decode;
 * `colour` is the colour format the session asks for (see transport/colour-format.js), and
 * one sent only with HEVC turns an automatic choice into HEVC with H.264 as its fallback.
 * Resolves to { asked, hevcAuto, preferred, colour }: the codec to tune the offer for, whether
 * HEVC was picked automatically, the normalized name that leads the receiver's codec list,
 * and the colour format.
 */
export async function settleCodec({ choice, avoidHevc, hostCodecs, receiverCodecs, picture, fps, colour = 'standard' }) {
  const asked = avoidHevc && choice === 'auto' ? 'H264' : choice;
  if (asked === 'auto' && colourNeedsHevc(colour)) return { asked: 'H265', hevcAuto: true, preferred: 'H265', colour };
  if (asked !== 'auto') return { asked, hevcAuto: false, preferred: normalizeCodecName(asked), colour };
  const hevcAuto = await canAutoSelectHevc(hostCodecs, receiverCodecs, picture, fps);
  return { asked, hevcAuto, preferred: hevcAuto ? 'H265' : 'H264', colour };
}

/**
 * Receiver codecs with the preferred codec first (for H.264: High profile with
 * packetization-mode 1 ahead of its other variants), then H.264 as the fallback of an
 * automatic HEVC choice, then everything else in the browser's order.
 *
 * A colour format sent only with HEVC (10bit, 444) needs the host to pick an HEVC payload
 * type of its profile-id: those lead, every other HEVC entry is left out, H.264 follows as
 * the fallback, then the rest. When the browser lists no HEVC of that profile the order is
 * the plain one.
 */
export function orderReceiverCodecs(codecs, { preferred, hevcAuto, colour }) {
  const profile = HEVC_COLOUR_PROFILES[colour];
  if (profile && codecs.some((codec) => hevcProfileOf(codec) === profile)) {
    const place = (codec) => {
      const hevc = hevcProfileOf(codec);
      if (hevc) return hevc === profile ? 0 : -1;
      return normalizeCodecName(codec.mimeType) === 'H264' ? 1 : 2;
    };
    return codecs
      .map((codec) => ({ codec, at: place(codec) }))
      .filter(({ at }) => at >= 0)
      .sort((left, right) => left.at - right.at)
      .map(({ codec }) => codec);
  }
  const place = ({ mimeType, sdpFmtpLine }) => {
    const name = normalizeCodecName(mimeType);
    if (name !== preferred) return hevcAuto && name === 'H264' ? 2 : 3;
    const fmtp = sdpFmtpLine || '';
    const highProfile = fmtp.includes('profile-level-id=6400') && fmtp.includes('packetization-mode=1');
    return preferred === 'H264' && highProfile ? 0 : 1;
  };
  return codecs
    .map((codec) => ({ codec, at: place(codec) }))
    .sort((left, right) => left.at - right.at)
    .map(({ codec }) => codec);
}

const editSdpLines = (sdp, edit) => sdp.split('\r\n').map((line) => edit(line)).join('\r\n');

/** Replaces profile-level-id in packetization-mode=1 fmtp lines through the `profiles` map. */
function withRaisedH264(sdp, profiles) {
  if (!profiles.size) return sdp;
  return editSdpLines(sdp, (line) => {
    if (!line.startsWith('a=fmtp:') || !line.includes('packetization-mode=1')) return line;
    return line.replace(/profile-level-id=([0-9a-f]{6})\b/i, (stated, id) =>
      (profiles.has(id) ? `profile-level-id=${profiles.get(id)}` : stated));
  });
}

/** Sets level-id on the Main-profile HEVC fmtp lines of `payloadTypes` that state a lower level (93 when unstated). */
function withRaisedHevc(sdp, payloadTypes, levelId) {
  if (!levelId || !payloadTypes.size) return sdp;
  const statedLevel = /\blevel-id=\d+\b/i;
  return editSdpLines(sdp, (line) => {
    const [, payloadType, fmtp] = /^a=fmtp:(\d+)\s+(.*)$/.exec(line) ?? [];
    if (!payloadTypes.has(payloadType)) return line;
    const fields = parseFmtp(fmtp);
    if (!isBaselineHevc(fields) || levelId <= Number(fields.get('level-id') ?? 93)) return line;
    return statedLevel.test(line)
      ? line.replace(statedLevel, `level-id=${levelId}`)
      : `${line};level-id=${levelId}`;
  });
}

// Browsers offer 720p30 H.264 levels even on 4K60-capable hardware. Each offered Baseline
// (42e0) and High (640c, 6400) profile, the ones the host encodes, is checked for a higher level.
async function confirmedH264Raises(sdp, picture, fps) {
  const offered = new Set(
    [...sdp.matchAll(/profile-level-id=((?:42e0|640c|6400)[0-9a-f]{2})\b/gi)].map(([, id]) => id),
  );
  const raises = await Promise.all(
    [...offered].map(async (id) => [id, await raisedH264Profile(id, picture, fps)]),
  );
  return new Map(raises.filter(([, raised]) => raised));
}

/**
 * Creates the offer, raises its H.264 and HEVC levels to what the decoder supports for this
 * picture and frame rate, and sets it as the local description. Browsers that refuse edited
 * fmtp lines get the H.264-only edit, then the untouched offer. Resolves to { hevcLevel }.
 */
export async function applyTunedOffer(pc, picture, fps, codec) {
  const offer = await pc.createOffer();
  const choice = String(codec || 'auto').toUpperCase();
  const anyCodec = choice === 'AUTO';
  const tuneH264 = anyCodec || choice === 'H264';
  const tuneHevc = anyCodec || choice === 'H265' || choice === 'HEVC';
  if (!(tuneH264 || tuneHevc) || !canAskDecoder()) {
    await pc.setLocalDescription(offer);
    return { hevcLevel: null };
  }

  const hevcPayloads = new Set(
    tuneHevc ? [...offer.sdp.matchAll(/^a=rtpmap:(\d+)\s+(?:H265|HEVC)\/90000\b/gim)].map(([, type]) => type) : [],
  );
  const [profiles, hevc] = await Promise.all([
    tuneH264 ? confirmedH264Raises(offer.sdp, picture, fps) : new Map(),
    hevcPayloads.size ? playableHevc(picture, fps, anyCodec) : null,
  ]);
  const outcome = { hevcLevel: hevc?.id ?? null };

  const h264Only = withRaisedH264(offer.sdp, profiles);
  const tuned = withRaisedHevc(h264Only, hevcPayloads, outcome.hevcLevel);
  if (tuned !== offer.sdp) {
    for (const sdp of new Set([tuned, h264Only])) {
      if (sdp === offer.sdp) continue;
      try {
        await pc.setLocalDescription({ type: offer.type, sdp });
        return outcome;
      } catch (refusal) {
        if (refusal.name !== 'InvalidModificationError') throw refusal;
      }
    }
  }
  await pc.setLocalDescription(offer);
  return outcome;
}

/**
 * How far past its own pixels a touch screen is sent a picture: enough for a pinch to 1.5x
 * to stay sharp on a shared display, where text is small. Beyond that the picture is
 * enlarged; the decoder's load grows with the square of this factor.
 */
export const TOUCH_ZOOM_ROOM = 1.5;
const even = (pixels) => Math.max(2, Math.floor(Math.round(pixels) / 2) * 2);

/** Pixels of a 4K picture, the most a touch screen is ever sent. */
const FOUR_K_AREA = 3840 * 2160;

/**
 * Largest picture for a touch screen. The host applies it per axis for the whole session,
 * to a display and to a shared window alike.
 * - No side is below the screen's long side in the larger of its own and the host's pixels
 *   per point: a window fitted to this screen (in Sharp, one picture pixel per screen pixel)
 *   then fits in either orientation without being scaled.
 * - Otherwise the picture has at most the screen's pixels times TOUCH_ZOOM_ROOM squared (and
 *   never more than 4K), so a display shown whole keeps room for a 1.5x pinch.
 * Data Saver, and a screen of unknown size, keep the 4K limit used before.
 */
export function touchLimit(display, dataSaver = false) {
  const fourK = { maxWidth: 3840, maxHeight: 2160 };
  if (dataSaver) return fourK;
  const wide = !display || (display.width || 0) >= (display.height || 0);
  const scale = Math.max(1, globalThis.window?.devicePixelRatio || 1);
  const sides = [globalThis.screen?.width, globalThis.screen?.height].map((side) => Number(side) || 0);
  const longPoints = Math.max(...sides);
  const shortPoints = Math.min(...sides);
  if (!(shortPoints >= 200)) return fourK;
  const hostScale = display?.width > 0 ? Math.max(1, (display.pixelWidth || display.width) / display.width) : 2;
  const windowSide = Math.min(3840, longPoints * Math.max(scale, hostScale));
  const area = Math.min(FOUR_K_AREA, longPoints * shortPoints * (scale * TOUCH_ZOOM_ROOM) ** 2);
  const short = even(Math.max(windowSide, Math.min(shortPoints * scale * TOUCH_ZOOM_ROOM, Math.sqrt(area))));
  const long = even(Math.min(3840, Math.max(short, area / short)));
  return wide ? { maxWidth: long, maxHeight: short } : { maxWidth: short, maxHeight: long };
}

/**
 * Largest picture a desktop viewer can show: the screen in device pixels rounded down to even
 * numbers; null when the screen size is unknown or tiny.
 */
export function desktopLimit() {
  const scale = globalThis.window?.devicePixelRatio || 1;
  const [width, height] = [globalThis.screen?.width, globalThis.screen?.height]
    .map((side) => Math.floor(Math.round((side || 0) * scale) / 2) * 2);
  const usable = Number.isFinite(width) && Number.isFinite(height) && width >= 320 && height >= 320;
  return usable ? { maxWidth: width, maxHeight: height } : null;
}

// Largest picture this viewer can show: see touchLimit() on touch devices, desktopLimit()
// otherwise.
function viewerLimit(touchUi, display, dataSaver) {
  return touchUi ? touchLimit(display, dataSaver) : desktopLimit();
}

/**
 * Body of POST /api/offer for the local description `sdp`. `windowFields` (windowId and
 * windowFit) ask for one window of the display instead of all of it. A colour format other
 * than standard (`codec.colour`, from settleCodec) is asked for by name.
 */
export function offerBody({ sdp, display, prefs, codec, avoidHevc, hevcLevel, switchDirection, touchUi, windowFields }) {
  const body = { sdp, displayID: display.id, fps: prefs.fps, audio: prefs.audio, showCursor: false, priority: contentPriority(prefs) };
  if (prefs.dataSaver) body.maxBitrateMbps = 3;
  if (prefs.codec !== 'auto') body.codec = prefs.codec;
  if (codec.hevcAuto) body.preferredCodec = 'H265';
  else if (avoidHevc && prefs.codec === 'auto') body.preferredCodec = 'H264';
  if (hevcLevel) body.hevcLevel = hevcLevel;
  if (codec.colour && codec.colour !== 'standard') body.colour = codec.colour;
  if (switchDirection) body.switchDirection = true;
  return Object.assign(body, windowFields, viewerLimit(touchUi, display, prefs.dataSaver));
}
