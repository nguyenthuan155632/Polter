// One peer connection to the host with its two data channels and incoming media stream.
import { createInputSender } from '../input/channel-sender.js';
import { peerConfigFor } from './encoded-tap.js';
import { PlayoutDelay } from './playout-delay.js';
import { live } from './session-store.js';

/**
 * The session object kept in live.session. `id` is the host's session id once the answer
 * arrived; `audio` tells whether the connection carries an audio transceiver. The controller
 * adds `playback`, `watch` and `armFirstFrameWatchdog` after construction. `tapMode` is how
 * the encoded video is tapped for the Android app's decoder ('none' in a browser), which the
 * peer connection's configuration has to know from the start.
 */
export class Link {
  id = null;
  /** The colour format this session asked for (see colour-format.js). */
  colour = 'standard';

  constructor(audio, tapMode = 'none') {
    const pc = new RTCPeerConnection({ iceServers: [], ...peerConfigFor(tapMode) });
    this.pc = pc;
    this.audio = audio;
    this.tapMode = tapMode;
    // Ordered and reliable: keys, clipboard and control messages. Pointer moves may be dropped.
    this.control = pc.createDataChannel('input');
    const pointer = pc.createDataChannel('mouse', { ordered: false, maxRetransmits: 0 });
    this.sendInput = createInputSender(this.control, pointer);
    this.stream = new MediaStream();
    this.playout = new PlayoutDelay(pc, () => this.current);
  }

  get current() {
    return live.session === this;
  }

  /** Sends a text command on the control channel; false while the channel is not open. */
  sendText(text) {
    if (this.control.readyState !== 'open') return false;
    this.control.send(text);
    return true;
  }

  whenControlOpens(run) {
    this.control.addEventListener('open', run, { once: true });
  }
}
