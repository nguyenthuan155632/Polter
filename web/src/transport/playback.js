// Playing one session's stream in the video element under the browser's autoplay rules.

/**
 * `isCurrent()` tells whether the session still owns the video element, `wantsAudio()` reads
 * the sound preference and `onMuteChange()` refreshes the Sound button.
 */
export class Playback {
  #video;
  #stream;
  #hooks;
  /** The browser refused to play with sound; stay muted until a user gesture. */
  #blocked = false;

  constructor(video, stream, hooks) {
    this.#video = video;
    this.#stream = stream;
    this.#hooks = hooks;
  }

  /** Plays the stream, muted when audio is off or autoplay with sound was refused. */
  resume() {
    const video = this.#video;
    const { isCurrent, wantsAudio, onMuteChange } = this.#hooks;
    if (!isCurrent() || video.srcObject !== this.#stream) return;
    video.muted = this.#blocked || !wantsAudio();
    onMuteChange();
    video.play().catch(() => {
      if (!isCurrent() || video.muted) return;
      this.#blocked = true;
      this.#mutedRetry();
    });
  }

  /** Restarts playback as it is; only a refusal to play with sound mutes it. */
  nudge() {
    const video = this.#video;
    const { isCurrent } = this.#hooks;
    if (!isCurrent()) return;
    video.play().catch(() => {
      if (isCurrent() && !video.muted) this.#mutedRetry();
    });
  }

  #mutedRetry() {
    this.#video.muted = true;
    this.#hooks.onMuteChange();
    this.#video.play().catch(() => {});
  }

  /** Applies a changed sound preference, trying unmuted playback again. */
  reapplyAudio() {
    this.#blocked = false;
    this.resume();
    this.#hooks.onMuteChange();
  }

  /** A click or key press may unmute audio that autoplay rules kept muted. */
  unmuteOnGesture() {
    const video = this.#video;
    const { isCurrent, wantsAudio, onMuteChange } = this.#hooks;
    if (!this.#blocked || !isCurrent() || !wantsAudio() || !video.muted || !video.srcObject) return;
    this.#blocked = false;
    video.muted = false;
    onMuteChange();
    video.play().catch(() => {
      if (!isCurrent()) return;
      this.#blocked = true;
      video.muted = true;
      onMuteChange();
    });
  }
}
