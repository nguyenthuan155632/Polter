// The Sound button: mutes and unmutes, and adds a receive-only audio track to a session
// that was started without one (POST /api/sessions/<id>/audio renegotiates).
import { byId, setButtonLabel } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { live } from '../transport/session-store.js';

/** Why the host cannot send sound (its `soundProblem`), or null when it can. */
export function soundProblemOf(host) {
  return typeof host?.soundProblem === 'string' && host.soundProblem ? host.soundProblem : null;
}

export function createAudioToggle({ video, getPrefs, save, getHost = () => null }) {
  const button = byId('sound-button');
  const audible = (prefs) => prefs.audio && !video.muted;
  let blocked = false;

  /** Shows whether sound is on, or why the host has none. */
  function refresh() {
    const prefs = getPrefs();
    if (!prefs) return;
    const problem = soundProblemOf(getHost());
    if (problem || blocked) {
      blocked = Boolean(problem);
      button.disabled = blocked;
    }
    if (problem) {
      setButtonLabel('sound-button', t('bar.sound'));
      button.setAttribute('aria-pressed', 'false');
      button.title = problem;
      return;
    }
    const on = audible(prefs);
    setButtonLabel('sound-button', t('bar.sound'));
    button.setAttribute('aria-pressed', String(on));
    button.title = t(on ? 'bar.mute' : 'bar.unmute');
  }

  function setAudio(prefs, on) {
    prefs.audio = on;
    save();
    video.muted = !on;
    refresh();
  }

  // Renegotiates with an audio transceiver; false when the session was replaced meanwhile.
  async function addAudioTrack(session) {
    const { pc } = session;
    pc.addTransceiver('audio', { direction: 'recvonly' });
    await pc.setLocalDescription(await pc.createOffer());
    const route = `/api/sessions/${encodeURIComponent(session.id)}/audio`;
    const { sdp } = await hostRequest(route, 'POST', { sdp: pc.localDescription.sdp });
    if (live.session !== session) return false;
    await pc.setRemoteDescription({ type: 'answer', sdp });
    session.audio = true;
    return true;
  }

  async function unmute(session, prefs) {
    button.title = t('bar.sound');
    const started = video.play().then(() => null, (reason) => reason);
    try {
      if (!session.audio) {
        button.disabled = true;
        if (!(await addAudioTrack(session))) return;
      }
      const refusal = await started;
      if (refusal) throw refusal;
    } catch (failure) {
      if (live.session !== session) return;
      setAudio(prefs, false);
      button.title = failure.message;
    } finally {
      if (live.session === session) button.disabled = false;
    }
  }

  button.onclick = () => {
    if (soundProblemOf(getHost())) return;
    const session = live.session;
    const prefs = getPrefs();
    if (!prefs || !session?.id) return;
    const turnOn = !audible(prefs);
    setAudio(prefs, turnOn);
    if (turnOn) unmute(session, prefs);
  };

  return { refresh };
}
