// The privacy screen: on hosts that offer it, the host's own displays stay black while this
// viewer works. The choice is a per-display preference, sent to every session as it starts.
import { hostRequest } from '../core/http.js';
import { t } from '../i18n/translate.js';

/**
 * Creates the privacy screen control. getHost() is the host status, getPrefs() the shown
 * display's preferences (saved with save()), getSession() the live session; failures are told
 * with showToast(text).
 */
export function createPrivacyScreen({ getHost, getPrefs, getSession, save, showToast, request = hostRequest }) {
  const offered = () => getHost()?.privacyScreen === true;

  function send(sessionId, on) {
    return request(`/api/sessions/${encodeURIComponent(sessionId)}/privacy`, 'POST', { on });
  }

  /** Asks a session that just started to hide the host's screen, when the preference says so. */
  async function sessionStarted(sessionId) {
    if (!sessionId || !offered() || getPrefs()?.privacy !== true) return;
    try {
      await send(sessionId, true);
    } catch {
      // A session replaced meanwhile asks again on its own.
      if (getSession()?.id === sessionId) showToast(t('stream.privacyFailed'));
    }
  }

  /**
   * Turns the privacy screen on or off: told to the live session first, then kept as the
   * preference. Resolves to false, with the preference as it was, when the host refused.
   */
  async function choose(on) {
    const prefs = getPrefs();
    if (!prefs) return false;
    const sessionId = getSession()?.id;
    if (sessionId) {
      try {
        await send(sessionId, on);
      } catch {
        showToast(t('stream.privacyFailed'));
        return false;
      }
    }
    prefs.privacy = on;
    save();
    return true;
  }

  return { offered, sessionStarted, choose };
}
