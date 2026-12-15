// Sends input events over the session's data channels with pacing and coalescing.
//
// The ordered 'input' channel carries buttons, keys, wheel, text and every move made while a
// button is held. Hover moves go over the unordered, no-retransmit 'mouse' channel when it is
// open; because those can be lost, the last hover position is re-sent on a short "settle"
// schedule, and replayed on 'input' before the next ordered event.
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

const MOVE_BASE_INTERVAL_MS = 1.95;
const MOVE_MAX_INTERVAL_MS = 8.0;
const DRAG_STORM_INTERVAL_MS = 14.0;
const DRAG_MAX_INTERVAL_MS = 32.0;
const JUMP_BYPASS_UNITS = 1000;
const WHEEL_MIN_INTERVAL_MS = 8;
const SETTLE_NORMAL_MS = [9, 22, 48, 100, 185];
const SETTLE_AFTER_JUMP_MS = [4, 12, 28, 70, 160];

const keyEncoder = new TextEncoder();

let activeSender = null;
let reliableClosedHandler = null;

/** Sets the callback run when the 'input' channel of the most recent sender closes. */
export function onReliableChannelClosed(handler) {
  reliableClosedHandler = handler;
}

/**
 * Returns send(event) for one session. Events are { type: 'pointer' | 'wheel' | 'key' | ... }.
 * send answers false when the event could not be queued (channel not open), true otherwise.
 * send.cancelPending() drops queued moves, wheel deltas and settle re-sends.
 */
export function createInputSender(channel, mouseChannel) {
  let queuedMove = null;
  let queuedWheel = null;
  let sequence = 0;
  let lastHoverSentAt = -Infinity;
  let lastDragSentAt = -Infinity;
  let lastDragArrivalAt = -Infinity;
  let dragArrivalEmaMs = 12.0;
  let mouseSendStartedAt = 0;
  let inputSendStartedAt = 0;
  let mouseDrainEmaMs = 0;
  let inputDrainEmaMs = 0;
  let sentX = -1;
  let sentY = -1;
  let sentModifiers = -1;
  let sentOnInputChannel = false;
  let hoverSinceBarrier = false;
  let lastHoverEvent = null;
  let movePaceTimer = 0;
  let wheelPaceTimer = 0;
  let settleEvent = null;
  let settleStep = 0;
  let settleTimer = 0;
  let settleDueAt = 0;
  let settleDeferred = false;
  let settleSchedule = null;
  const moveView = new DataView(new ArrayBuffer(MOVE_SIZE));
  const buttonView = new DataView(new ArrayBuffer(BUTTON_SIZE));
  const wheelView = new DataView(new ArrayBuffer(WHEEL_SIZE));
  const keyBytes = new Uint8Array(new ArrayBuffer(KEY_BUFFER_SIZE));

  const channelFor = (event) => (!event.buttons && mouseChannel?.readyState === 'open' ? mouseChannel : channel);
  const nextSequence = () => {
    sequence = (sequence + 1) >>> 0;
    if (sequence === 0) sequence = 1;
    return sequence;
  };

  function cancelSettle() {
    if (settleEvent && !sentOnInputChannel) {
      sentX = -1;
      sentY = -1;
    }
    if (settleTimer) {
      clearTimeout(settleTimer);
      settleTimer = 0;
    }
    settleEvent = null;
    settleStep = 0;
    settleDeferred = false;
    settleSchedule = null;
  }

  function armSettle(delayMs) {
    if (settleTimer) clearTimeout(settleTimer);
    settleDueAt = performance.now() + delayMs;
    settleTimer = setTimeout(onSettleDue, delayMs);
  }

  function flushDeferredSettle() {
    if (!settleDeferred || !settleEvent || queuedMove) return;
    if (
      mouseChannel?.readyState === 'open' &&
      (mouseChannel.bufferedAmount || 0) === 0 &&
      (channel.bufferedAmount || 0) === 0
    ) {
      settleDeferred = false;
      writeMoveTo(mouseChannel, settleEvent);
    }
  }

  function onSettleDue() {
    settleTimer = 0;
    if (!settleEvent || !settleSchedule || queuedMove) return;
    if (mouseChannel?.readyState !== 'open') {
      cancelSettle();
      return;
    }
    const now = performance.now();
    const wait = settleDueAt - now;
    if (wait > 0.5) {
      settleTimer = setTimeout(onSettleDue, wait);
      return;
    }
    if (settleStep < settleSchedule.length) {
      if ((mouseChannel.bufferedAmount || 0) === 0 && (channel.bufferedAmount || 0) === 0) {
        settleDeferred = false;
        writeMoveTo(mouseChannel, settleEvent);
      } else {
        settleDeferred = true;
      }
      settleStep++;
      if (settleStep < settleSchedule.length) {
        armSettle(Math.max(1, lastHoverSentAt + settleSchedule[settleStep] - now));
      } else {
        settleEvent = null;
        settleStep = 0;
        settleSchedule = null;
      }
      return;
    }
    cancelSettle();
  }

  // Writes a move message without deduplication; records what the host last saw.
  function writeMoveTo(target, event) {
    const x = toWireCoordinate(event.x);
    const y = toWireCoordinate(event.y);
    const modifiers = (event.modifiers || 0) & 0xff;
    writeMove(moveView, modifiers, x, y, nextSequence());
    if (target.bufferedAmount === 0) {
      if (target === mouseChannel) mouseSendStartedAt = performance.now();
      else inputSendStartedAt = performance.now();
    }
    target.send(moveView.buffer);
    sentX = x;
    sentY = y;
    sentModifiers = modifiers;
    sentOnInputChannel = target === channel;
    if (target === mouseChannel) {
      hoverSinceBarrier = true;
      lastHoverEvent = event;
    } else {
      hoverSinceBarrier = false;
    }
  }

  function sendMove(target, event) {
    const x = toWireCoordinate(event.x);
    const y = toWireCoordinate(event.y);
    const modifiers = (event.modifiers || 0) & 0xff;
    const onInput = target === channel;
    if (x === sentX && y === sentY && modifiers === sentModifiers && (!onInput || sentOnInputChannel)) return;
    const jumped = target === mouseChannel && isLargeJump(event);
    writeMoveTo(target, event);
    const now = performance.now();
    if (target === mouseChannel) {
      lastHoverSentAt = now;
      settleEvent = event;
      settleStep = 0;
      settleSchedule = jumped ? SETTLE_AFTER_JUMP_MS : SETTLE_NORMAL_MS;
      settleDueAt = now + settleSchedule[0];
      if (!settleTimer) {
        settleTimer = setTimeout(onSettleDue, settleSchedule[0]);
      }
    } else {
      lastDragSentAt = now;
      cancelSettle();
    }
  }

  function sendButton(event) {
    const x = toWireCoordinate(event.x);
    const y = toWireCoordinate(event.y);
    const modifiers = (event.modifiers || 0) & 0xff;
    writeButton(buttonView, event.action === 'down', modifiers, event.button || 0, x, y, nextSequence());
    channel.send(buttonView.buffer);
    sentX = x;
    sentY = y;
    sentModifiers = modifiers;
    sentOnInputChannel = true;
    hoverSinceBarrier = false;
  }

  function sendWheel(event) {
    const hasPosition = Number.isFinite(event.x) && Number.isFinite(event.y);
    const flags = (event.pixel === false ? 0 : WHEEL_PIXEL_FLAG) | (hasPosition ? WHEEL_POSITION_FLAG : 0);
    writeWheel(
      wheelView,
      (event.modifiers || 0) & 0xff,
      flags,
      hasPosition ? toWireCoordinate(event.x) : 0,
      hasPosition ? toWireCoordinate(event.y) : 0,
      event.dx || 0,
      event.dy || 0,
    );
    channel.send(wheelView.buffer);
    if (hasPosition) {
      sentX = -1;
      sentY = -1;
      sentOnInputChannel = false;
    }
  }

  function sendKey(event) {
    const length = writeKey(keyBytes, keyEncoder, event.action === 'down', (event.modifiers || 0) & 0xff, event.repeat, event.code);
    if (length === 0) return;
    channel.send(keyBytes.subarray(0, length));
  }

  channel.bufferedAmountLowThreshold = 0;
  if (mouseChannel) mouseChannel.bufferedAmountLowThreshold = 0;

  function channelIdle(target) {
    if (target.readyState !== 'open') return false;
    if (target === mouseChannel) {
      return (target.bufferedAmount || 0) === 0 && (channel.bufferedAmount || 0) === 0;
    }
    return (target.bufferedAmount || 0) === 0;
  }

  // Minimum spacing between moves: grows with the measured drain time of the channels and,
  // for drags, with how densely the browser is delivering pointer events.
  function moveSpacingMs(onInput) {
    if (onInput) {
      const drain = Math.max(mouseDrainEmaMs, inputDrainEmaMs);
      const backpressure = drain <= 0.6
        ? MOVE_BASE_INTERVAL_MS
        : Math.min(DRAG_MAX_INTERVAL_MS, Math.max(MOVE_BASE_INTERVAL_MS, drain * 5.0));
      if (dragArrivalEmaMs >= 5.5) return backpressure;
      const stormShare = Math.min(1, (5.5 - dragArrivalEmaMs) / 1.5);
      const storm = MOVE_BASE_INTERVAL_MS + stormShare * (DRAG_STORM_INTERVAL_MS - MOVE_BASE_INTERVAL_MS);
      return Math.max(backpressure, storm);
    }
    if (mouseDrainEmaMs <= 0.6) return MOVE_BASE_INTERVAL_MS;
    return Math.min(MOVE_MAX_INTERVAL_MS, Math.max(MOVE_BASE_INTERVAL_MS, mouseDrainEmaMs * 2.2));
  }

  function isLargeJump(event) {
    if (sentX < 0) return true;
    const dx = toWireCoordinate(event.x) - sentX;
    const dy = toWireCoordinate(event.y) - sentY;
    return dx * dx + dy * dy >= JUMP_BYPASS_UNITS * JUMP_BYPASS_UNITS;
  }

  function flushMove(force = false) {
    if (!queuedMove) return;
    const target = channelFor(queuedMove);
    if (target.readyState !== 'open') return;
    if (!force && !channelIdle(target)) return;
    const onInput = target !== mouseChannel;
    const now = performance.now();
    const elapsed = now - (onInput ? lastDragSentAt : lastHoverSentAt);
    const spacing = moveSpacingMs(onInput);
    if (!force && elapsed + 0.05 < spacing && (onInput || !isLargeJump(queuedMove))) {
      if (!movePaceTimer) {
        movePaceTimer = setTimeout(() => {
          movePaceTimer = 0;
          flushMove();
        }, Math.max(0.5, spacing - elapsed));
      }
      return;
    }
    if (movePaceTimer) {
      clearTimeout(movePaceTimer);
      movePaceTimer = 0;
    }
    const event = queuedMove;
    queuedMove = null;
    sendMove(target, event);
  }

  function flushWheel(force = false) {
    if (!queuedWheel || channel.readyState !== 'open') return;
    if (!force && (channel.bufferedAmount || 0) > 0) return;
    if (wheelPaceTimer) {
      clearTimeout(wheelPaceTimer);
      wheelPaceTimer = 0;
    }
    const event = queuedWheel;
    queuedWheel = null;
    sendWheel(event);
  }

  channel.onbufferedamountlow = () => {
    if (inputSendStartedAt > 0) {
      const dt = Math.min(32, Math.max(0, performance.now() - inputSendStartedAt));
      const alpha = dt < inputDrainEmaMs ? 0.5 : 0.2;
      inputDrainEmaMs = inputDrainEmaMs * (1 - alpha) + dt * alpha;
      inputSendStartedAt = 0;
    }
    if (channel.readyState === 'open') {
      flushWheel();
      flushMove();
      flushDeferredSettle();
    }
  };
  if (typeof channel.addEventListener === 'function') {
    channel.addEventListener('close', () => {
      inputSendStartedAt = 0;
      cancelPending();
      if (activeSender === send) {
        activeSender = null;
        reliableClosedHandler?.();
      }
    });
  }
  if (mouseChannel) {
    const onMouseChannelClosed = () => {
      cancelSettle();
      mouseSendStartedAt = 0;
      if (queuedMove && channel.readyState === 'open') {
        flushMove();
      } else {
        dropQueuedMove();
      }
    };
    if (typeof mouseChannel.addEventListener === 'function') {
      mouseChannel.addEventListener('close', onMouseChannelClosed);
    } else {
      mouseChannel.onclose = onMouseChannelClosed;
    }
    mouseChannel.onbufferedamountlow = () => {
      if (mouseSendStartedAt > 0) {
        const dt = Math.min(8, Math.max(0, performance.now() - mouseSendStartedAt));
        const alpha = dt < mouseDrainEmaMs ? 0.5 : 0.2;
        mouseDrainEmaMs = mouseDrainEmaMs * (1 - alpha) + dt * alpha;
        mouseSendStartedAt = 0;
      }
      if (mouseChannel.readyState === 'open') {
        flushMove();
        flushDeferredSettle();
      }
    };
  }

  function dropQueuedMove() {
    queuedMove = null;
    if (movePaceTimer) {
      clearTimeout(movePaceTimer);
      movePaceTimer = 0;
    }
  }

  // Before a button event: a queued drag move is sent first, a queued hover move is dropped.
  function settleBeforeButton() {
    cancelSettle();
    if (queuedMove?.buttons) {
      flushMove(true);
    } else {
      dropQueuedMove();
    }
  }

  // Before any other ordered event: the queued move, or else the last unreliable hover
  // position, is sent on the 'input' channel so the host sees it first.
  function moveBarrier() {
    cancelSettle();
    if (queuedMove) {
      const event = queuedMove;
      dropQueuedMove();
      if (channel.readyState === 'open') {
        sendMove(channel, event);
      }
      return;
    }
    dropQueuedMove();
    if (hoverSinceBarrier && lastHoverEvent && channel.readyState === 'open') {
      writeMoveTo(channel, lastHoverEvent);
    }
  }

  function cancelPending() {
    dropQueuedMove();
    queuedWheel = null;
    if (wheelPaceTimer) {
      clearTimeout(wheelPaceTimer);
      wheelPaceTimer = 0;
    }
    cancelSettle();
  }

  const send = (event) => {
    if (channel.readyState === 'open') activeSender = send;
    if (event.type === 'pointer' && event.action === 'move') {
      const target = channelFor(event);
      if (target.readyState !== 'open') return false;
      if (queuedWheel) flushWheel(true);
      if (event.buttons) {
        const now = performance.now();
        if (lastDragArrivalAt > -Infinity) {
          const dt = Math.min(50, Math.max(0, now - lastDragArrivalAt));
          const alpha = dt < dragArrivalEmaMs ? 0.5 : 0.25;
          dragArrivalEmaMs = dragArrivalEmaMs * (1 - alpha) + dt * alpha;
        }
        lastDragArrivalAt = now;
      }
      if (queuedMove && queuedMove.buttons && (queuedMove.buttons !== event.buttons || queuedMove.modifiers !== event.modifiers)) {
        flushMove(true);
      }
      queuedMove = event;
      flushMove();
      return true;
    }
    if (channel.readyState !== 'open') return false;
    if (event.type === 'wheel') {
      moveBarrier();
      if (
        queuedWheel &&
        queuedWheel.modifiers === event.modifiers &&
        (queuedWheel.pixel !== false) === (event.pixel !== false)
      ) {
        queuedWheel = { ...event, dx: queuedWheel.dx + event.dx, dy: queuedWheel.dy + event.dy };
      } else {
        flushWheel(true);
        queuedWheel = event;
      }
      if ((channel.bufferedAmount || 0) === 0) {
        flushWheel();
      } else if (!wheelPaceTimer) {
        wheelPaceTimer = setTimeout(() => {
          wheelPaceTimer = 0;
          flushWheel();
        }, WHEEL_MIN_INTERVAL_MS);
      }
    } else if (event.type === 'pointer' && (event.action === 'down' || event.action === 'up')) {
      settleBeforeButton();
      if (event.action === 'down') {
        lastDragSentAt = -Infinity;
        lastDragArrivalAt = -Infinity;
        dragArrivalEmaMs = 12.0;
      }
      flushWheel(true);
      sendButton(event);
    } else if (
      event.type === 'key' &&
      (event.action === 'down' || event.action === 'up') &&
      typeof event.code === 'string' &&
      event.code.length > 0 &&
      event.code.length <= 255
    ) {
      moveBarrier();
      flushWheel(true);
      sendKey(event);
    } else {
      moveBarrier();
      flushWheel(true);
      channel.send(JSON.stringify(event));
    }
    return true;
  };
  send.cancelPending = cancelPending;
  activeSender = send;
  return send;
}
