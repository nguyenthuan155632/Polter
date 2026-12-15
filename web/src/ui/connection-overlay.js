// The connection screen: progress and failure messages, the access token form, the
// "Copy diagnostics" button and the slow-connection hints shown after 4 s.
import { byId, copyText } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { currentLanguage, t } from '../i18n/translate.js';
import { hostUpdate } from './host-update.js';
import { composeTroubleshootPrompt } from './troubleshoot.js';

const SLOW_CONNECT_AFTER_MS = 4000;
const COPIED_LABEL_MS = 2000;

export function createConnectionOverlay({
  getHost,
  getPrefs,
  getSession,
  getConnStates,
  getRtcSummary,
  refreshRtcSummary,
  rememberRtcStats,
  clearConnectOverlay,
  reveal,
  load,
}) {
  let failureDiag = null;
  let copiedResetTimer = null;
  let slowConnectTimer;
  let slowConnectPoll;

  /**
   * Shows the screen with `title`. A failed screen offers Reconnect, and with `diag`
   * ({ context, error }) also Copy diagnostics. Ignored while a host update is followed.
   */
  function show(title, failed = false, diag = null) {
    if (hostUpdate.updating) return;
    byId('connect-detail').hidden = true;
    clearConnectOverlay();
    byId('connect-overlay').hidden = false;
    byId('connect-overlay').classList.toggle('failed', failed);
    byId('connect-title').textContent = title;
    byId('token-form').hidden = true;
    byId('token-error').hidden = true;
    byId('take-over-button').hidden = true;
    byId('keep-direction-button').hidden = true;
    byId('add-virtual-button').hidden = true;
    byId('h264-fallback-button').hidden = true;
    byId('reconnect-button').hidden = !failed;
    const copyButton = byId('copy-diagnostics-button');
    clearTimeout(copiedResetTimer);
    copiedResetTimer = null;
    copyButton.classList.remove('copied');
    copyButton.textContent = t('ai.copy');
    if (failed && diag) {
      failureDiag = diag;
      copyButton.hidden = false;
      void refreshRtcSummary?.();
    } else {
      failureDiag = null;
      copyButton.hidden = true;
    }
    if (failed) clearSlowConnect();
    reveal();
  }

  function clearSlowConnect() {
    clearTimeout(slowConnectTimer);
    clearInterval(slowConnectPoll);
    slowConnectTimer = null;
    slowConnectPoll = null;
    byId('h264-fallback-button').hidden = true;
  }

  // After 4 s without a picture, explains every second what the connection is waiting for.
  function startSlowConnectHints(session) {
    clearSlowConnect();
    const isStale = () =>
      hostUpdate.updating ||
      getSession() !== session ||
      byId('connect-overlay').hidden ||
      byId('connect-overlay').classList.contains('failed');
    const update = async () => {
      if (isStale()) {
        clearSlowConnect();
        return;
      }
      const ice = session.pc.iceConnectionState || 'new';
      let packets = 0;
      let decoded = 0;
      try {
        const report = await session.pc.getStats();
        rememberRtcStats?.(report, session.pc);
        for (const entry of report.values()) {
          if (entry.type === 'inbound-rtp' && entry.kind === 'video') {
            packets = entry.packetsReceived || 0;
            decoded = entry.framesDecoded || 0;
            break;
          }
        }
      } catch {}
      if (isStale()) return;
      const detail = byId('connect-detail');
      if (ice !== 'connected' && ice !== 'completed') {
        detail.textContent = t('conn.diagIce', { state: ice });
      } else if (packets === 0) {
        detail.textContent = t('conn.diagNoVideo');
      } else {
        detail.textContent = t('conn.diagDecode', { pkts: packets, decoded });
      }
      detail.hidden = false;
      const host = getHost();
      const prefs = getPrefs();
      const hostCodecs = Array.isArray(host?.codecs) ? host.codecs : [];
      const canH264 = hostCodecs.length === 0 || hostCodecs.includes('H264');
      byId('h264-fallback-button').hidden = !(prefs && canH264 && (prefs.codec !== 'H264' || !prefs.dataSaver));
    };
    slowConnectTimer = setTimeout(() => {
      slowConnectTimer = null;
      update();
      slowConnectPoll = setInterval(update, 1000);
    }, SLOW_CONNECT_AFTER_MS);
  }

  /** Asks for the access token, with an optional error message. */
  function showAuth(message = '') {
    show(t('conn.authPrompt'), true);
    byId('reconnect-button').hidden = true;
    byId('token-form').hidden = false;
    byId('token-error').textContent = message;
    byId('token-error').hidden = !message;
    byId('token-submit').disabled = false;
    setTimeout(() => byId('token-input').focus(), 0);
  }

  byId('token-form').onsubmit = async (event) => {
    event.preventDefault();
    const token = byId('token-input').value.trim();
    if (!token) return;
    byId('token-submit').disabled = true;
    byId('token-error').hidden = true;
    try {
      await hostRequest('/api/auth', 'POST', { token });
      byId('token-input').value = '';
      show(t('conn.connecting'));
      await load();
    } catch (error) {
      showAuth(error.message || t('conn.badToken'));
    }
  };

  byId('copy-diagnostics-button').onclick = async () => {
    const diag = failureDiag;
    if (!diag) return;
    const prompt = composeTroubleshootPrompt({
      diag,
      rtcSummary: getRtcSummary?.(),
      language: currentLanguage(),
      userAgent: navigator.userAgent,
      href: location.href,
      host: getHost(),
      prefs: getPrefs(),
      session: getSession(),
      connStates: getConnStates(),
    });
    const copied = await copyText(prompt);
    if (!copied) return;
    const button = byId('copy-diagnostics-button');
    button.textContent = t('ai.copied');
    button.classList.add('copied');
    clearTimeout(copiedResetTimer);
    copiedResetTimer = setTimeout(() => {
      copiedResetTimer = null;
      button.textContent = t('ai.copy');
      button.classList.remove('copied');
    }, COPIED_LABEL_MS);
  };

  return { show, showAuth, clearSlowConnect, startSlowConnectHints };
}
