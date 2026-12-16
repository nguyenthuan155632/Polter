// Following a host update: while the host installs a new version the connection screen
// shows progress, /api/status is polled, and the page reloads once the new version answers.
import { byId } from '../core/dom.js';
import { UPDATED_VERSION_KEY } from '../core/storage-keys.js';
import { t } from '../i18n/translate.js';

/** How long to wait for the host to come back after an update. */
const RETURN_WINDOW_MS = 45000;
/** Status polls: the first one, the pause between them and the longest a single one may take. */
const POLLING = { firstAfterMs: 400, everyMs: 350, timeoutMs: 2000 };
const FAILURE_TOAST_MS = 5000;
/** States the host reports when an installation did not go through. */
const GAVE_UP_STATES = ['error', 'available', 'idle'];

/**
 * `updating` is true while an installation is followed. `completedVersion` is the version
 * installed before the last reload (from sessionStorage); it is cleared once announced.
 */
export const hostUpdate = {
  updating: false,
  completedVersion: null,
};

/**
 * Tracks the update states the host reports (status answers and 'host-update-state'
 * messages). Constructing it picks up the version kept across the update reload.
 */
export class HostUpdateFollower {
  #getPanels;
  #getSession;
  #getTransfer;
  #showConnection;
  /** The installation being followed: { version, deadline }. A newer watch retires the older. */
  #watch = null;
  #pollTimer = null;

  constructor({ getPanels, getSession, getTransfer, showConnection }) {
    this.#getPanels = getPanels;
    this.#getSession = getSession;
    this.#getTransfer = getTransfer;
    this.#showConnection = showConnection;
    hostUpdate.completedVersion = sessionStorage.getItem(UPDATED_VERSION_KEY);
    sessionStorage.removeItem(UPDATED_VERSION_KEY);
  }

  /** Takes one update state from the host. */
  receive = (update) => {
    const panels = this.#getPanels();
    panels.refreshUpdate(update);
    const state = update?.state;
    if (hostUpdate.updating) {
      if (GAVE_UP_STATES.includes(state)) this.#giveUp(update);
    } else if (state === 'installing') {
      panels.closePanel();
      this.#follow(update.available);
    }
  };

  // The installation ended without a new version: back to the stream, or to a failure screen.
  #giveUp(update) {
    hostUpdate.updating = false;
    hostUpdate.completedVersion = null;
    this.#watch = null;
    clearTimeout(this.#pollTimer);
    sessionStorage.removeItem(UPDATED_VERSION_KEY);
    const session = this.#getSession();
    if (session?.pc.connectionState === 'connected') {
      for (const id of ['connect-overlay', 'connect-detail']) byId(id).hidden = true;
      session.armFirstFrameWatchdog?.();
    } else {
      this.#showConnection(t('upgrade.failed'), true, {
        context: 'Host update',
        error: update.error || 'Update failed',
      });
    }
    if (update.state === 'error') this.#getTransfer().showToast(update.error || t('upgrade.failed'), FAILURE_TOAST_MS);
  }

  // The host is installing `version` and will restart: shows the wait and starts polling.
  #follow(version) {
    sessionStorage.setItem(UPDATED_VERSION_KEY, version || '');
    // The screen refuses changes while an update is followed, so it is set up first.
    this.#showConnection(t('upgrade.restartTitle', { version: version || '' }));
    hostUpdate.updating = true;
    const detail = byId('connect-detail');
    detail.textContent = t('upgrade.restartNote');
    detail.hidden = false;
    const watch = { version, deadline: Date.now() + RETURN_WINDOW_MS };
    this.#watch = watch;
    this.#pollTimer = setTimeout(() => this.#poll(watch), POLLING.firstAfterMs);
  }

  #isFollowing(watch) {
    return hostUpdate.updating && this.#watch === watch;
  }

  async #poll(watch) {
    if (!this.#isFollowing(watch)) return;
    const left = watch.deadline - Date.now();
    if (left <= 0) {
      hostUpdate.updating = false;
      this.#showConnection(t('start.lost'), true, {
        context: 'Host update reconnect',
        error: 'Timed out waiting for host after update',
      });
      return;
    }
    const status = await this.#readStatus(Math.min(left, POLLING.timeoutMs));
    if (!this.#isFollowing(watch)) return;
    if (status) {
      if (watch.version && status.update?.current === watch.version) {
        location.reload();
        return;
      }
      try {
        this.receive(status.update);
      } catch {}
      if (!this.#isFollowing(watch)) return;
    }
    const pause = Math.min(POLLING.everyMs, Math.max(0, watch.deadline - Date.now()));
    this.#pollTimer = setTimeout(() => this.#poll(watch), pause);
  }

  // GET /api/status; null while the host is away or answers with an error.
  async #readStatus(timeoutMs) {
    try {
      const response = await fetch('/api/status', { cache: 'no-store', signal: AbortSignal.timeout(timeoutMs) });
      return response.ok ? await response.json() : null;
    } catch {
      return null;
    }
  }
}
