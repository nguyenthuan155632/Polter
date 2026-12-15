// State of the current WebRTC session, shared by the modules that read it.

/**
 * `session` is the live session object (or null): { pc, sendInput, sendRaw, audio, id, ... }.
 * `iceState` and `connState` keep the last ICE and connection states that were seen.
 * `rtcSummary` is the last one-line stats summary from describeRtcStats.
 */
export const live = {
  session: null,
  iceState: 'none',
  connState: 'none',
  rtcSummary: null,
};
