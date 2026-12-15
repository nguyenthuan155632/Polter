// The Sound button: mutes and unmutes, and adds a receive-only audio track to a session
// that was started without one (POST /api/sessions/<id>/audio renegotiates).
import { byId, setButtonLabel } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';
import { live } from '../transport/session-store.js';

export function createAudioToggle({ video, getPrefs, save }) {
  /** Shows whether sound is on. */
  function refresh() {
    if (!getPrefs()) return;
    const prefs = getPrefs();
    const active = prefs.audio && !video.muted;
    setButtonLabel('sound-button', t('toolbar.sound'));
    byId('sound-button').setAttribute('aria-pressed', String(active));
    byId('sound-button').title = active ? t('toolbar.mute') : t('toolbar.unmute');
  }

  byId('sound-button').onclick = async () => {
    const session = live.session;
    const prefs = getPrefs();
    if (!prefs || !session?.id) return;
    const enable = !(prefs.audio && !video.muted);
    prefs.audio = enable;
    save();
    video.muted = !enable;
    refresh();
    if (!enable) return;
    const button = byId('sound-button');
    button.title = t('toolbar.sound');
    const playing = video.play().then(() => null, (error) => error);
    try {
      if (!session.audio) {
        button.disabled = true;
        session.pc.addTransceiver('audio', { direction: 'recvonly' });
        await session.pc.setLocalDescription(await session.pc.createOffer());
        const answer = await hostRequest('/api/sessions/' + encodeURIComponent(session.id) + '/audio', 'POST', {
          sdp: session.pc.localDescription.sdp,
        });
        if (live.session !== session) return;
        await session.pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
        session.audio = true;
      }
      const playbackError = await playing;
      if (playbackError) throw playbackError;
    } catch (error) {
      if (live.session !== session) return;
      video.muted = true;
      prefs.audio = false;
      save();
      refresh();
      button.title = error.message;
    } finally {
      if (live.session === session) button.disabled = false;
    }
  };

  return { refresh };
}
