// Watches a session that already shows a picture for two decoder troubles, from the inbound
// video counters read once a second:
//
//   stuck   - packets keep arriving and nothing is decoded: ask for a key frame once, and if
//             that does not help within STALL_RECHECK_MS, report it (onStall) so the session
//             can be started again with H.264.
//   behind  - frames are decoded, but a sustained share is dropped or each one takes longer
//             than a frame lasts: report it (onBehind) so the frame rate can be lowered.
//
// Nothing counts while the page is hidden, the connection is not up, the host sends nothing
// (an idle screen), packets are being lost (the network, not the decoder), or in the first
// SETTLE_MS after the start or a change of picture (switch, window resize or tab change).

export const SAMPLE_MS = 1000;
/** How long nothing may be decoded while video arrives before a key frame is asked for. */
export const STALL_MS = 2500;
/** How long after that key frame the decoder may stay stuck before onStall(). */
export const STALL_RECHECK_MS = 2000;
/** Quiet time after the start or a change of picture before overload is judged. */
export const SETTLE_MS = 5000;
/** Seconds in a row of overload that make onBehind() run. */
export const BEHIND_SAMPLES = 4;
/** Share of received frames dropped that counts as overload. */
const DROP_SHARE = 0.2;
/** Fewer packets per second than this is a host with nothing to send. */
const IDLE_PACKETS = 5;
/** Share of packets lost that makes a second the network's fault. */
const LOSS_SHARE = 0.02;

/**
 * What one interval between two counter readings says: 'idle', 'lossy', 'stuck', 'behind',
 * 'fine', or 'unknown' without two readings. `fps` is the frame rate asked of the host.
 */
export function judgeInterval(before, after, fps) {
  if (!before || !after) return 'unknown';
  const delta = (field) => (after[field] || 0) - (before[field] || 0);
  const packets = delta('packetsReceived');
  if (packets < IDLE_PACKETS) return 'idle';
  if (delta('packetsLost') > packets * LOSS_SHARE) return 'lossy';
  const decoded = delta('framesDecoded');
  if (decoded <= 0) return 'stuck';
  const received = Math.max(delta('framesReceived'), decoded);
  if (delta('framesDropped') >= received * DROP_SHARE) return 'behind';
  const decodeMs = (delta('totalDecodeTime') * 1000) / decoded;
  if (fps > 0 && decodeMs > 1000 / fps) return 'behind';
  return 'fine';
}

/**
 * The page's answer to a stuck decoder: a new session once per page, with H.264 when HEVC
 * got stuck (`ledger` keeps that for the page, whatever codec is saved), and a notice saying
 * so. HEVC in a 10-bit or 4:4:4 colour format (`link.colour`) first goes back to the standard
 * colour format with `notifyColour()`, which does not spend the page's one recovery.
 * `isCurrent(link)` tells whether the session is still the live one. Returns
 * onStall(link, sample).
 */
export function createStallRecovery({ ledger, isCurrent, notify, notifyColour = () => {}, reconnect }) {
  let used = false;
  return (link, sample) => {
    if (used || !isCurrent(link)) return false;
    const hevc = /h265|hevc/i.test(sample?.codec || '');
    if (hevc && ledger.dropsColourFirst?.(link.colour)) {
      ledger.dropColour();
      notifyColour();
      reconnect();
      return true;
    }
    used = true;
    if (hevc) {
      ledger.decoderStalled();
      notify();
    }
    reconnect();
    return true;
  };
}

/**
 * One watch per session. `read()` resolves to the inbound video counters (or null),
 * `active()` says whether watching makes sense now (current, connected, visible, showing a
 * picture), `fps()` is the frame rate in use, `askKeyframe()` asks the host for one;
 * onStall() and onBehind() report the two troubles. `now()` is the clock.
 */
export class DecodeWatch {
  #hooks;
  #timer = null;
  #last = null;
  #settleUntil = 0;
  #stuckSince = null;
  #keyframeAt = null;
  #behindRun = 0;
  #stallReported = false;

  constructor(hooks) {
    this.#hooks = { now: () => performance.now(), ...hooks };
  }

  start() {
    this.stop();
    this.settle();
    this.#schedule();
  }

  stop() {
    clearTimeout(this.#timer);
    this.#timer = null;
  }

  /** The picture changes on purpose: start judging afresh. */
  settle() {
    this.#last = null;
    this.#stuckSince = null;
    this.#keyframeAt = null;
    this.#behindRun = 0;
    this.#settleUntil = this.#hooks.now() + SETTLE_MS;
  }

  #schedule() {
    this.#timer = setTimeout(async () => {
      this.#timer = null;
      await this.check();
      if (this.#timer === null) this.#schedule();
    }, SAMPLE_MS);
    this.#timer?.unref?.();
  }

  /** One reading; exposed for tests. */
  async check() {
    const hooks = this.#hooks;
    if (!hooks.active()) {
      this.settle();
      return;
    }
    const sample = await hooks.read();
    if (!hooks.active()) {
      this.settle();
      return;
    }
    const verdict = judgeInterval(this.#last, sample, hooks.fps());
    this.#last = sample;
    const now = hooks.now();
    if (verdict === 'stuck') {
      this.#behindRun = 0;
      this.#stuckSince ??= now - SAMPLE_MS;
      if (this.#keyframeAt === null && now - this.#stuckSince >= STALL_MS) {
        this.#keyframeAt = now;
        hooks.askKeyframe();
      } else if (this.#keyframeAt !== null && now - this.#keyframeAt >= STALL_RECHECK_MS && !this.#stallReported) {
        this.#stallReported = true;
        hooks.onStall(sample);
      }
      return;
    }
    if (verdict !== 'unknown') {
      this.#stuckSince = null;
      this.#keyframeAt = null;
    }
    if (verdict !== 'behind' || now < this.#settleUntil) {
      if (verdict !== 'behind') this.#behindRun = 0;
      return;
    }
    this.#behindRun += 1;
    if (this.#behindRun < BEHIND_SAMPLES) return;
    this.#behindRun = 0;
    this.#settleUntil = now + SETTLE_MS;
    hooks.onBehind();
  }
}
