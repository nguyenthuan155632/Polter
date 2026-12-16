// The connection screen: progress and failure messages, the access token form and the
// "Copy diagnostics" button.
import { byId, copyText } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { currentLanguage, t } from '../i18n/translate.js';
import { hostUpdate } from './host-update.js';
import { composeTroubleshootPrompt } from './troubleshoot.js';

const COPIED_FEEDBACK_MS = 2000;
/** Parts of the screen that only show when a caller asks for them after show(). */
const ON_REQUEST_PARTS = [
  'token-form',
  'token-error',
  'take-over-button',
  'keep-direction-button',
  'add-virtual-button',
  'h264-fallback-button',
];

export class ConnectionScreen {
  #deps;
  #stopSlowHints;
  /** The failure the diagnostics button would describe: { context, error }. */
  #failure = null;
  #copiedTimer = null;

  /** `deps` are the callbacks of createOverlay; stopSlowHints() ends the slow-connection hints. */
  constructor(deps, stopSlowHints) {
    this.#deps = deps;
    this.#stopSlowHints = stopSlowHints;
    byId('token-form').onsubmit = (event) => this.#submitToken(event);
    byId('copy-diagnostics-button').onclick = () => this.#copyDiagnostics();
  }

  // The diagnostics button in its resting state, before or after a "copied" confirmation.
  #restCopyButton(copied = false) {
    const button = byId('copy-diagnostics-button');
    button.textContent = t(copied ? 'help.copied' : 'help.copy');
    button.classList.toggle('copied', copied);
    return button;
  }

  /**
   * Shows the screen with `title`. A failed screen offers Reconnect, and with `diag`
   * ({ context, error }) also Copy diagnostics. Ignored while a host update is followed.
   */
  show = (title, failed = false, diag = null) => {
    if (hostUpdate.updating) return;
    byId('connect-detail').hidden = true;
    this.#deps.clearConnectOverlay();
    const screen = byId('connect-overlay');
    screen.hidden = false;
    screen.classList.toggle('failed', failed);
    byId('connect-title').textContent = title;
    for (const id of ON_REQUEST_PARTS) byId(id).hidden = true;
    byId('reconnect-button').hidden = !failed;

    clearTimeout(this.#copiedTimer);
    this.#copiedTimer = null;
    this.#failure = failed && diag ? diag : null;
    this.#restCopyButton().hidden = !this.#failure;
    if (this.#failure) void this.#deps.refreshRtcSummary?.();
    if (failed) this.#stopSlowHints();
    this.#deps.reveal();
  };

  /** Asks for the access token, with an optional error message. */
  showAuth = (message = '') => {
    this.show(t('start.tokenPrompt'), true);
    byId('reconnect-button').hidden = true;
    byId('token-form').hidden = false;
    const error = byId('token-error');
    error.textContent = message;
    error.hidden = !message;
    byId('token-submit').disabled = false;
    setTimeout(() => byId('token-input').focus(), 0);
  };

  async #submitToken(event) {
    event.preventDefault();
    const field = byId('token-input');
    const token = field.value.trim();
    if (!token) return;
    byId('token-submit').disabled = true;
    byId('token-error').hidden = true;
    try {
      await hostRequest('/api/auth', 'POST', { token });
      field.value = '';
      this.show(t('start.connecting'));
      await this.#deps.load();
    } catch (error) {
      this.showAuth(error.message || t('start.tokenRejected'));
    }
  }

  async #copyDiagnostics() {
    const diag = this.#failure;
    if (!diag) return;
    const { getHost, getPrefs, getSession, getConnStates, getRtcSummary } = this.#deps;
    const report = composeTroubleshootPrompt({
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
    if (!(await copyText(report))) return;
    this.#restCopyButton(true);
    clearTimeout(this.#copiedTimer);
    this.#copiedTimer = setTimeout(() => {
      this.#copiedTimer = null;
      this.#restCopyButton();
    }, COPIED_FEEDBACK_MS);
  }
}
