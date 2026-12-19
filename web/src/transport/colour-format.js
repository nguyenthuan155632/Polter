// Colour formats a host can encode besides the default 8-bit 4:2:0 video range: which ones
// this browser decodes, which ones the viewer may ask for with the codec in use, and the HEVC
// profile the offer must carry for the host to grant one.
//
//   full   8-bit 4:2:0, full range; H.264 or HEVC, signalled in the bitstream
//   10bit  HEVC Main10 4:2:0 (RTP profile-id=2)
//   444    HEVC Main 4:4:4 10-bit (format range extensions, RTP profile-id=4)

/** Every colour format by name; 'standard' is the default and needs nothing from either side. */
export const COLOUR_FORMATS = Object.freeze(['standard', 'full', '10bit', '444']);

/** The HEVC RTP profile-id each HEVC-only colour format is sent with. */
export const HEVC_COLOUR_PROFILES = Object.freeze({ '10bit': '2', '444': '4' });

/** WebCodecs strings of the HEVC profiles behind 10bit and 444, for isConfigSupported(). */
const DECODER_CONFIGS = Object.freeze({ '10bit': 'hvc1.2.4.L153.B0', '444': 'hvc1.4.10.L153.9C.08' });

/** Whether `colour` is sent only with HEVC. */
export function colourNeedsHevc(colour) {
  return Object.hasOwn(HEVC_COLOUR_PROFILES, colour);
}

/** Codec names as the host lists them: 'video/HEVC' and 'h.265' -> 'H265'. */
function codecName(name) {
  const plain = String(name ?? '').replace(/^video\//i, '').replaceAll('.', '').toUpperCase();
  return plain === 'HEVC' ? 'H265' : plain;
}

/** The colour formats besides standard that `host` lists, in this file's order; [] for older hosts. */
export function hostColours(host) {
  const listed = Array.isArray(host?.colours) ? host.colours : [];
  return COLOUR_FORMATS.filter((name) => name !== 'standard' && listed.includes(name));
}

/**
 * The RTP profile-id of an HEVC receiver codec ('1' when its fmtp line states none, as
 * RFC 7798 implies), or null for any other codec.
 */
export function hevcProfileOf({ mimeType, sdpFmtpLine } = {}) {
  if (codecName(mimeType) !== 'H265') return null;
  return /(?:^|;)\s*profile-id=(\d+)/i.exec(sdpFmtpLine || '')?.[1] ?? '1';
}

/**
 * The colour formats this browser can decode, as a Set: 'full' always; '10bit' and '444' when
 * the receiver lists HEVC with their profile-id and, where WebCodecs exists, its decoder
 * accepts the matching profile. `env` holds RTCRtpReceiver and VideoDecoder (globalThis).
 */
export async function decodableColours(env = globalThis) {
  const found = new Set(['full']);
  let codecs = [];
  try {
    codecs = env.RTCRtpReceiver?.getCapabilities?.('video')?.codecs || [];
  } catch {}
  const profiles = new Set(codecs.map(hevcProfileOf).filter(Boolean));
  const checks = Object.entries(HEVC_COLOUR_PROFILES).map(async ([colour, profile]) => {
    if (!profiles.has(profile)) return;
    if (typeof env.VideoDecoder?.isConfigSupported === 'function') {
      try {
        const answer = await env.VideoDecoder.isConfigSupported({ codec: DECODER_CONFIGS[colour] });
        if (!answer?.supported) return;
      } catch {
        return;
      }
    }
    found.add(colour);
  });
  await Promise.all(checks);
  return found;
}

let probe = null;
let probed = null;

/** decodableColours() of this page, worked out once; later calls share the answer. */
export function probeColours(env = globalThis) {
  probe ??= decodableColours(env).then((found) => (probed = found));
  return probe;
}

/** The page's decodable colour formats if probeColours() has finished, else only 'full'. */
export function knownColours() {
  return probed || new Set(['full']);
}

/**
 * The colour formats the viewer may choose, 'standard' first. A variant is listed when the
 * host encodes it (`host.colours`), this browser decodes it (`decodable`), the codec choice
 * carries it (`codecChoice`: 'auto' or a codec name; 10bit and 444 need HEVC, which the host
 * must also offer) and the picture is not decoded by the Android app (`nativeVideo`), whose
 * decoder choice checks neither HEVC profiles nor range.
 */
export function colourOptions({ host, decodable, codecChoice, nativeVideo }) {
  if (nativeVideo) return ['standard'];
  const codec = codecName(codecChoice || 'auto');
  const hostHevc = (Array.isArray(host?.codecs) ? host.codecs : []).some((name) => codecName(name) === 'H265');
  const canDecode = (colour) => (decodable ? decodable.has(colour) : colour === 'full');
  const carried = (colour) => {
    if (colourNeedsHevc(colour)) return hostHevc && (codec === 'AUTO' || codec === 'H265');
    return ['AUTO', 'H264', 'H265'].includes(codec);
  };
  return ['standard', ...hostColours(host).filter((colour) => canDecode(colour) && carried(colour))];
}

/**
 * The colour format a session asks for: `choice` (the stored preference) when colourOptions()
 * lists it for the same circumstances, else 'standard'. The stored choice is never changed.
 */
export function effectiveColour({ choice, ...circumstances }) {
  return colourOptions(circumstances).includes(choice) ? choice : 'standard';
}
