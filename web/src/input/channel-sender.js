// Writes input events to a session's data channels, pacing and merging the frequent ones.
//
// Two channels are involved. The ordered 'input' channel carries buttons, keys, wheel, text
// and every move made with a button held. The 'mouse' channel is unordered and never
// retransmits; plain hover moves use it while it is open. Since a hover move can be lost, its
// position is echoed a few times afterwards, and it is written once more on the ordered
// channel ("anchored") ahead of the next ordered event so the host acts at the right place.
import { EchoSchedule } from './echo-schedule.js';
import { ArrivalGauge, DrainGauge, dragSpacingMs, echoDelays, hoverSpacingMs } from './pacing.js';
import {
  BUTTON_SIZE,
  KEY_BUFFER_SIZE,
  MOVE_SIZE,
  WHEEL_PIXEL_FLAG,
  WHEEL_POSITION_FLAG,
  WHEEL_SIZE,
  toWireCoordinate,
  writeButton,
  writeKey,
  writeMove,
  writeWheel,
} from './wire-format.js';

/** A hover move at least this far (wire units) from the host's pointer skips the pacing. */
const JUMP_DISTANCE = 1000;
const JUMP_DISTANCE_SQUARED = JUMP_DISTANCE * JUMP_DISTANCE;
/** How long a wheel delta waits before the busy ordered channel is tried again. */
const WHEEL_RETRY_MS = 8;

const codeEncoder = new TextEncoder();

const isOpen = (link) => link.readyState === 'open';
const backlog = (link) => link.bufferedAmount || 0;
const modifierByte = (event) => (event.modifiers || 0) & 0xff;
const isPressOrRelease = (event) => event.action === 'down' || event.action === 'up';
const fitsKeyFrame = (code) => typeof code === 'string' && code.length > 0 && code.length <= 255;

// The sender whose ordered channel was most recently seen open, and who to tell when that
// channel closes. Older sessions closing late must not trigger the notification.
let frontSender = null;
let orderedCloseListener = null;

/** Registers the callback run when the ordered channel of the current sender closes. */
export function onOrderedChannelClosed(listener) {
  orderedCloseListener = listener;
}

class ChannelSender {
  #ordered;
  #lossy;
  #serial = 0;

  #moveFrame = new DataView(new ArrayBuffer(MOVE_SIZE));
  #buttonFrame = new DataView(new ArrayBuffer(BUTTON_SIZE));
  #wheelFrame = new DataView(new ArrayBuffer(WHEEL_SIZE));
  #keyScratch = new Uint8Array(KEY_BUFFER_SIZE);

  // The pointer state the host is known to have, in wire units. A lost hover move or a wheel
  // event with its own position makes it unknown.
  #hostKnown = false;
  #hostX = 0;
  #hostY = 0;
  #hostModifiers = 0;
  #hostViaOrdered = false;
  // Latest hover move the ordered channel has not confirmed yet.
  #unanchoredHover = null;

  #waitingMove = null;
  #moveTimer = 0;
  #waitingWheel = null;
  #wheelTimer = 0;

  #hoverSentAt = -Infinity;
  #dragSentAt = -Infinity;
  #dragArrivals = new ArrivalGauge();
  #orderedDrain = new DrainGauge(32);
  #lossyDrain = new DrainGauge(8);
  #echo = new EchoSchedule(() => this.#echoDue());

  #moveTimerFired = () => {
    this.#moveTimer = 0;
    this.#flushMove();
  };
  #wheelTimerFired = () => {
    this.#wheelTimer = 0;
    this.#flushWheel();
  };

  constructor(ordered, lossy) {
    this.#ordered = ordered;
    this.#lossy = lossy;
    this.#watchOrdered();
    if (lossy) this.#watchLossy();
    frontSender = this;
  }

  /** Queues or writes one event. False means the channel it needs is not open. */
  submit(event) {
    const ordered = this.#ordered;
    const open = isOpen(ordered);
    if (open) frontSender = this;
    const { type } = event;
    if (type === 'pointer' && event.action === 'move') return this.#offerMove(event);
    if (!open) return false;
    if (type === 'wheel') {
      this.#offerWheel(event);
    } else if (type === 'pointer' && isPressOrRelease(event)) {
      this.#sendButton(event);
    } else {
      this.#anchorPointer();
      this.#flushWheel(true);
      if (type === 'key' && isPressOrRelease(event) && fitsKeyFrame(event.code)) this.#sendKey(event);
      else ordered.send(JSON.stringify(event));
    }
    return true;
  }

  /** Forgets the waiting move, the waiting wheel delta and the hover echoes. */
  cancelPending() {
    this.#dropWaitingMove();
    this.#waitingWheel = null;
    if (this.#wheelTimer) {
      clearTimeout(this.#wheelTimer);
      this.#wheelTimer = 0;
    }
    this.#stopEchoes();
  }

  // ----- channel events

  #watchOrdered() {
    const ordered = this.#ordered;
    ordered.bufferedAmountLowThreshold = 0;
    ordered.onbufferedamountlow = () => {
      this.#orderedDrain.finish();
      if (!isOpen(ordered)) return;
      this.#flushWheel();
      this.#flushMove();
      this.#retryHeldEcho();
    };
    if (typeof ordered.addEventListener !== 'function') return;
    ordered.addEventListener('close', () => {
      this.#orderedDrain.abandon();
      this.cancelPending();
      if (frontSender !== this) return;
      frontSender = null;
      orderedCloseListener?.();
    });
  }

  #watchLossy() {
    const lossy = this.#lossy;
    lossy.bufferedAmountLowThreshold = 0;
    lossy.onbufferedamountlow = () => {
      this.#lossyDrain.finish();
      if (!isOpen(lossy)) return;
      this.#flushMove();
      this.#retryHeldEcho();
    };
    // A hover move still waiting when the unreliable channel goes away moves to the ordered one.
    const closed = () => {
      this.#stopEchoes();
      this.#lossyDrain.abandon();
      if (this.#waitingMove && isOpen(this.#ordered)) this.#flushMove();
      else this.#dropWaitingMove();
    };
    if (typeof lossy.addEventListener === 'function') lossy.addEventListener('close', closed);
    else lossy.onclose = closed;
  }

  // ----- moves

  #linkFor(move) {
    const lossy = this.#lossy;
    return !move.buttons && lossy && isOpen(lossy) ? lossy : this.#ordered;
  }

  #offerMove(event) {
    if (!isOpen(this.#linkFor(event))) return false;
    if (this.#waitingWheel) this.#flushWheel(true);
    if (event.buttons) this.#dragArrivals.note(performance.now());
    // A waiting drag move with other buttons or modifiers is a distinct step and goes out first.
    const waiting = this.#waitingMove;
    if (waiting?.buttons && (waiting.buttons !== event.buttons || waiting.modifiers !== event.modifiers)) {
      this.#flushMove(true);
    }
    this.#waitingMove = event;
    this.#flushMove();
    return true;
  }

  #dropWaitingMove() {
    this.#waitingMove = null;
    this.#clearMoveTimer();
  }

  #clearMoveTimer() {
    if (!this.#moveTimer) return;
    clearTimeout(this.#moveTimer);
    this.#moveTimer = 0;
  }

  // Writes the waiting move when its channel is idle and the pacing allows; `force` skips both.
  #flushMove(force = false) {
    const move = this.#waitingMove;
    if (!move) return;
    const link = this.#linkFor(move);
    if (!isOpen(link)) return;
    if (!force) {
      if (!this.#isIdle(link)) return;
      const wait = this.#pacingWait(link, move);
      if (wait > 0) {
        if (!this.#moveTimer) this.#moveTimer = setTimeout(this.#moveTimerFired, wait);
        return;
      }
    }
    this.#clearMoveTimer();
    this.#waitingMove = null;
    this.#sendMove(link, move);
  }

  // The unreliable channel counts as idle only while the ordered one is empty too.
  #isIdle(link) {
    return backlog(link) === 0 && (link === this.#ordered || backlog(this.#ordered) === 0);
  }

  // Milliseconds the move must still wait for its channel's spacing; 0 when it may go now.
  #pacingWait(link, move) {
    const hovering = link === this.#lossy;
    const lossyDrainMs = this.#lossyDrain.average;
    let sinceLast = performance.now();
    let spacing;
    if (hovering) {
      sinceLast -= this.#hoverSentAt;
      spacing = hoverSpacingMs(lossyDrainMs);
    } else {
      sinceLast -= this.#dragSentAt;
      spacing = dragSpacingMs(Math.max(lossyDrainMs, this.#orderedDrain.average), this.#dragArrivals.average);
    }
    if (sinceLast + 0.05 >= spacing) return 0;
    if (hovering && this.#isFarFromHost(toWireCoordinate(move.x), toWireCoordinate(move.y))) return 0;
    return Math.max(0.5, spacing - sinceLast);
  }

  #isFarFromHost(x, y) {
    if (!this.#hostKnown) return true;
    const acrossX = x - this.#hostX;
    const acrossY = y - this.#hostY;
    return acrossX * acrossX + acrossY * acrossY >= JUMP_DISTANCE_SQUARED;
  }

  // Writes a move unless the host already has exactly this state. A position that only went
  // over the unreliable channel does not count as delivered for the ordered one.
  #sendMove(link, move) {
    const x = toWireCoordinate(move.x);
    const y = toWireCoordinate(move.y);
    const modifiers = modifierByte(move);
    const viaOrdered = link === this.#ordered;
    if (
      this.#hostKnown &&
      this.#hostX === x &&
      this.#hostY === y &&
      this.#hostModifiers === modifiers &&
      (this.#hostViaOrdered || !viaOrdered)
    ) {
      return;
    }
    const jumped = !viaOrdered && this.#isFarFromHost(x, y);
    this.#putMove(link, move, x, y, modifiers);
    const now = performance.now();
    if (viaOrdered) {
      this.#dragSentAt = now;
      this.#stopEchoes();
    } else {
      this.#hoverSentAt = now;
      this.#echo.restart(move, echoDelays(jumped), now);
    }
  }

  #repeatMove(link, move) {
    this.#putMove(link, move, toWireCoordinate(move.x), toWireCoordinate(move.y), modifierByte(move));
  }

  #putMove(link, move, x, y, modifiers) {
    writeMove(this.#moveFrame, modifiers, x, y, this.#nextSerial());
    const viaLossy = link === this.#lossy;
    if (link.bufferedAmount === 0) (viaLossy ? this.#lossyDrain : this.#orderedDrain).begin();
    link.send(this.#moveFrame.buffer);
    this.#hostNowAt(x, y, modifiers, !viaLossy);
    this.#unanchoredHover = viaLossy ? move : null;
  }

  #nextSerial() {
    this.#serial = (this.#serial + 1) >>> 0 || 1;
    return this.#serial;
  }

  #hostNowAt(x, y, modifiers, viaOrdered) {
    this.#hostKnown = true;
    this.#hostX = x;
    this.#hostY = y;
    this.#hostModifiers = modifiers;
    this.#hostViaOrdered = viaOrdered;
  }

  // Gives the host the pointer position on the ordered channel before another ordered event:
  // the waiting move if there is one, else the last hover position it may have missed.
  #anchorPointer() {
    this.#stopEchoes();
    const waiting = this.#waitingMove;
    if (waiting) {
      this.#dropWaitingMove();
      this.#sendMove(this.#ordered, waiting);
    } else if (this.#unanchoredHover) {
      this.#repeatMove(this.#ordered, this.#unanchoredHover);
    }
  }

  // ----- hover echoes

  #stopEchoes() {
    // With the echoes gone, a position that only travelled unreliably can no longer be trusted.
    if (this.#echo.cancel() && !this.#hostViaOrdered) this.#hostKnown = false;
  }

  #canEchoNow() {
    return backlog(this.#lossy) === 0 && backlog(this.#ordered) === 0;
  }

  #echoDue() {
    const echo = this.#echo;
    if (!echo.event || this.#waitingMove) return;
    if (!isOpen(this.#lossy)) {
      this.#stopEchoes();
      return;
    }
    const now = performance.now();
    if (echo.firedEarly(now)) return;
    echo.held = !this.#canEchoNow();
    if (!echo.held) this.#repeatMove(this.#lossy, echo.event);
    echo.advance(now);
  }

  #retryHeldEcho() {
    const echo = this.#echo;
    if (!echo.held || !echo.event || this.#waitingMove) return;
    const lossy = this.#lossy;
    if (!lossy || !isOpen(lossy) || !this.#canEchoNow()) return;
    echo.held = false;
    this.#repeatMove(lossy, echo.event);
  }

  // ----- buttons, wheel, keys

  #sendButton(event) {
    // A waiting drag move belongs before the button change; a waiting hover move is obsolete.
    this.#stopEchoes();
    if (this.#waitingMove?.buttons) this.#flushMove(true);
    else this.#dropWaitingMove();
    const pressed = event.action === 'down';
    if (pressed) {
      this.#dragSentAt = -Infinity;
      this.#dragArrivals.reset();
    }
    this.#flushWheel(true);
    const x = toWireCoordinate(event.x);
    const y = toWireCoordinate(event.y);
    const modifiers = modifierByte(event);
    writeButton(this.#buttonFrame, pressed, modifiers, event.button || 0, x, y, this.#nextSerial());
    this.#ordered.send(this.#buttonFrame.buffer);
    this.#hostNowAt(x, y, modifiers, true);
    this.#unanchoredHover = null;
  }

  // Wheel deltas with the same modifiers and unit add up while the channel is busy.
  #offerWheel(event) {
    this.#anchorPointer();
    const waiting = this.#waitingWheel;
    const mergeable =
      waiting && waiting.modifiers === event.modifiers && (waiting.pixel === false) === (event.pixel === false);
    if (mergeable) {
      this.#waitingWheel = { ...event, dx: waiting.dx + event.dx, dy: waiting.dy + event.dy };
    } else {
      this.#flushWheel(true);
      this.#waitingWheel = event;
    }
    if (backlog(this.#ordered) === 0) this.#flushWheel();
    else if (!this.#wheelTimer) this.#wheelTimer = setTimeout(this.#wheelTimerFired, WHEEL_RETRY_MS);
  }

  #flushWheel(force = false) {
    const wheel = this.#waitingWheel;
    const ordered = this.#ordered;
    if (!wheel || !isOpen(ordered)) return;
    if (!force && backlog(ordered) > 0) return;
    if (this.#wheelTimer) {
      clearTimeout(this.#wheelTimer);
      this.#wheelTimer = 0;
    }
    this.#waitingWheel = null;

    const positioned = Number.isFinite(wheel.x) && Number.isFinite(wheel.y);
    let flags = wheel.pixel === false ? 0 : WHEEL_PIXEL_FLAG;
    let x = 0;
    let y = 0;
    if (positioned) {
      flags |= WHEEL_POSITION_FLAG;
      x = toWireCoordinate(wheel.x);
      y = toWireCoordinate(wheel.y);
    }
    writeWheel(this.#wheelFrame, modifierByte(wheel), flags, x, y, wheel.dx || 0, wheel.dy || 0);
    ordered.send(this.#wheelFrame.buffer);
    // The host moves its pointer to the wheel position, so the last move is stale.
    if (positioned) this.#hostKnown = false;
  }

  #sendKey(event) {
    const scratch = this.#keyScratch;
    const pressed = event.action === 'down';
    const length = writeKey(scratch, codeEncoder, pressed, modifierByte(event), event.repeat, event.code);
    if (length > 0) this.#ordered.send(scratch.subarray(0, length));
  }
}

/**
 * Returns send(event) for one session's channels (`lossy` may be absent). Events are the
 * protocol messages { type: 'pointer' | 'wheel' | 'key' | ... }. send answers false when the
 * event could not be taken because its channel is not open. send.cancelPending() drops the
 * waiting move, the waiting wheel delta and the hover echoes.
 */
export function createInputSender(ordered, lossy) {
  const sender = new ChannelSender(ordered, lossy);
  const send = (event) => sender.submit(event);
  send.cancelPending = () => sender.cancelPending();
  return send;
}
