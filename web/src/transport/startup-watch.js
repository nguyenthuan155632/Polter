// Recovery when a new connection shows no picture: ask for a keyframe, look again, then
// reconnect, switch from HEVC to H.264 after repeated decode stalls (from a 10-bit or 4:4:4
// colour format to the standard one first), or give up.
import { hostUpdate } from '../ui/host-update.js';
import { colourNeedsHevc } from './colour-format.js';
import { createHevcStallCounter, readVideoInbound } from './rtc-stats.js';

/** Without a picture after connecting, the first look happens after this long. */
const FIRST_LOOK_MS = 1500;
/** The second look follows the keyframe request by this plus a step per earlier recovery. */
const SECOND_LOOK_BASE_MS = 2500;
const SECOND_LOOK_STEP_MS = 2000;
const MAX_STARTUP_RECOVERIES = 2;

/** Startup failures that carry over from one connection attempt to the next. */
export class StartupLedger {
  /** Reconnects already spent on a connection that showed nothing. */
  recoveries = 0;
  /** Automatic codec choice stays on H.264 because HEVC arrived but did not decode. */
  avoidHevc = false;
  /** The host said it cannot encode HEVC any more: every codec choice becomes H.264. */
  hostLacksHevc = false;
  /** This device's decoder got stuck on HEVC: every codec choice becomes H.264 for the page. */
  decoderLacksHevc = false;
  /** HEVC in a 10-bit or 4:4:4 colour format did not decode: standard colour from now on. */
  colourDropped = false;
  stalls = createHevcStallCounter();

  clearFailures() {
    this.recoveries = 0;
    this.stalls.reset();
  }

  allowHevc() {
    this.colourDropped = false;
    this.avoidHevc = false;
    this.hostLacksHevc = false;
    this.decoderLacksHevc = false;
    this.stalls.reset();
  }

  /** The host's encoder failed on HEVC; H.264 from now on, even when chosen explicitly. */
  hostEncoderFailed() {
    this.hostLacksHevc = true;
    this.fallBackToH264();
  }

  /** The decoder stopped on HEVC in a running session; H.264 from now on, also when chosen. */
  decoderStalled() {
    this.decoderLacksHevc = true;
    this.fallBackToH264();
  }

  /** A new colour choice is tried again even after its format failed to decode. */
  allowColour() {
    this.colourDropped = false;
    this.clearFailures();
  }

  /**
   * Whether a decode failure of a session sent in `colour` is answered by going back to the
   * standard colour format (and keeping HEVC) rather than leaving HEVC.
   */
  dropsColourFirst(colour) {
    return colourNeedsHevc(colour) && !this.colourDropped;
  }

  /** HEVC in this colour format did not decode: the standard format from now on. */
  dropColour() {
    this.colourDropped = true;
    this.clearFailures();
  }

  /** The colour format to ask for: `colour`, unless one sent with HEVC failed to decode. */
  colourFor(colour) {
    return this.colourDropped && colourNeedsHevc(colour) ? 'standard' : colour;
  }

  /** The codec preference to ask for: `choice`, unless the host or this decoder lost HEVC. */
  codecFor(choice) {
    return (this.hostLacksHevc || this.decoderLacksHevc) && choice !== 'auto' ? 'H264' : choice;
  }

  fallBackToH264() {
    this.avoidHevc = true;
    this.clearFailures();
  }
}

/**
 * Watches one link from 'connected' until its first picture.
 *
 *   idle --arm--> waiting --FIRST_LOOK_MS--> (keyframe requested) --second look delay-->
 *     picture: confirmed | HEVC stalled twice: onColourStall() while a 10-bit or 4:4:4
 *     colour format can be dropped, else onHevcStall() |
 *     nothing decoded: onRetry() up to MAX_STARTUP_RECOVERIES times, then onGiveUp(h264Offered)
 *
 * Every step is skipped once the link is replaced, the page is hidden, the host is updating
 * or `isPaused()` holds. `hostCodecList()` and `codecChoice()` read the host's codecs and the
 * user's codec preference;
 * `colourInForce()` the colour format the link asked for.
 */
export class StartupWatch {
  #link;
  #video;
  #ledger;
  #hooks;
  #timer = null;
  #confirmed = false;

  constructor(link, video, ledger, hooks) {
    this.#link = link;
    this.#video = video;
    this.#ledger = ledger;
    this.#hooks = hooks;
  }

  #painted() {
    return this.#video.srcObject === this.#link.stream && this.#video.videoWidth > 0;
  }

  #playable() {
    return this.#painted() && this.#video.readyState >= 2;
  }

  #dormant() {
    return (
      this.#confirmed ||
      !this.#link.current ||
      document.visibilityState !== 'visible' ||
      hostUpdate.updating ||
      this.#hooks.isPaused()
    );
  }

  /** Whether the first picture arrived. */
  get confirmed() {
    return this.#confirmed;
  }

  arm() {
    if (this.#timer || this.#dormant()) return;
    this.#timer = setTimeout(() => this.#firstLook(), FIRST_LOOK_MS);
  }

  disarm() {
    clearTimeout(this.#timer);
    this.#timer = null;
  }

  /** Records the first picture and tells the host, as soon as the control channel is open. */
  confirm() {
    if (this.#confirmed) return;
    this.#confirmed = true;
    this.disarm();
    this.#ledger.clearFailures();
    const link = this.#link;
    const acknowledge = () => link.sendText('video-ready');
    if (link.control.readyState === 'open') acknowledge();
    else link.whenControlOpens(acknowledge);
  }

  confirmIfPainted() {
    if (this.#painted()) this.confirm();
  }

  // True when the picture turned up by itself, which ends the watch.
  #settled() {
    if (!this.#playable()) return false;
    this.confirm();
    this.#link.playback.resume();
    return true;
  }

  async #firstLook() {
    this.#timer = null;
    if (this.#dormant() || this.#settled()) return;
    const link = this.#link;
    const before = await readVideoInbound(link.pc);
    if (this.#dormant()) return;
    const undecoded = !before || before.framesDecoded === 0;
    const askedKeyframe = undecoded && Boolean(link.sendText('request-keyframe'));
    if (undecoded && !askedKeyframe && link.control.readyState !== 'open') {
      link.whenControlOpens(() => {
        if (link.current && !this.#confirmed) link.sendText('request-keyframe');
      });
    }
    link.playback.resume();
    const wait = SECOND_LOOK_BASE_MS + this.#ledger.recoveries * SECOND_LOOK_STEP_MS;
    this.#timer = setTimeout(() => this.#secondLook(before, askedKeyframe), wait);
  }

  async #secondLook(before, askedKeyframe) {
    this.#timer = null;
    if (this.#dormant() || this.#settled()) return;
    const { hostCodecList, codecChoice, onHevcStall, onRetry, onGiveUp } = this.#hooks;
    const dropColour = this.#ledger.dropsColourFirst(this.#hooks.colourInForce?.());
    const ledger = this.#ledger;
    const after = await readVideoInbound(this.#link.pc);
    if (this.#dormant()) return;
    const offered = hostCodecList();
    const h264Offered = offered.length === 0 || offered.includes('H264');
    const stalledTwice = ledger.stalls.record({
      before,
      after,
      askedKeyframe,
      codecChoice: codecChoice(),
      h264Offered,
      fellBack: ledger.avoidHevc,
      showing: this.#playable(),
      mayDropColour: dropColour,
    });
    if (stalledTwice && dropColour) {
      ledger.dropColour();
      this.#hooks.onColourStall();
    } else if (stalledTwice) {
      ledger.fallBackToH264();
      onHevcStall();
    } else if (after && after.framesDecoded !== 0 && this.#playable()) {
      this.#link.playback.resume();
    } else if (ledger.recoveries < MAX_STARTUP_RECOVERIES) {
      ledger.recoveries += 1;
      onRetry();
    } else {
      onGiveUp(h264Offered);
    }
  }
}
