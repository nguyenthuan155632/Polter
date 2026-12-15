// Following a host update: while the host installs a new version the connection screen
// shows progress, /api/status is polled, and the page reloads once the new version answers.
import { byId } from '../core/dom.js';
import { UPDATED_VERSION_KEY } from '../core/storage-keys.js';
import { t } from '../i18n/translate.js';

/** How long to wait for the host to come back after an update. */
const RETURN_DEADLINE_MS = 45000;
const FIRST_POLL_MS = 400;
const POLL_INTERVAL_MS = 350;
const POLL_TIMEOUT_MS = 2000;

/**
 * `updating` is true while an installation is followed. `completedVersion` is the version
 * installed before the last reload (from sessionStorage); it is cleared once announced.
 */
export const hostUpdate = {
  updating: false,
  completedVersion: null,
};

/**
 * Reads the version kept across the update reload and returns receive(update), which handles
 * every update state the host reports (status answers and 'host-update-state' messages).
 */
export function createHostUpdateFollower({ getPanels, getSession, getTransfer, showConnection }) {
  let pollTimer;
  let pollGeneration = 0;

  hostUpdate.completedVersion = sessionStorage.getItem(UPDATED_VERSION_KEY);
  sessionStorage.removeItem(UPDATED_VERSION_KEY);

  function receive(update) {
    const panels = getPanels();
    panels.refreshUpdate(update);
    if (hostUpdate.updating && ['error', 'available', 'idle'].includes(update?.state)) {
      hostUpdate.updating = false;
      ++pollGeneration;
      clearTimeout(pollTimer);
      sessionStorage.removeItem(UPDATED_VERSION_KEY);
      hostUpdate.completedVersion = null;
      const session = getSession();
      if (session?.pc.connectionState === 'connected') {
        byId('connect-overlay').hidden = true;
        byId('connect-detail').hidden = true;
        session.armFirstFrameWatchdog?.();
      } else {
        showConnection(t('update.failed'), true, {
          context: 'Host update',
          error: update.error || 'Update failed',
        });
      }
      if (update.state === 'error') getTransfer().showToast(update.error || t('update.failed'), 5000);
      return;
    }
    if (update?.state !== 'installing' || hostUpdate.updating) return;
    panels.closePanel();
    sessionStorage.setItem(UPDATED_VERSION_KEY, update.available || '');
    showConnection(t('update.reconnectingTitle', { version: update.available || '' }));
    hostUpdate.updating = true;
    byId('connect-detail').textContent = t('update.reconnectingSub');
    byId('connect-detail').hidden = false;
    const expectedVersion = update.available;
    const generation = ++pollGeneration;
    const deadline = Date.now() + RETURN_DEADLINE_MS;
    const poll = async () => {
      if (!hostUpdate.updating || generation !== pollGeneration) return;
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        hostUpdate.updating = false;
        showConnection(t('conn.lost'), true, {
          context: 'Host update reconnect',
          error: 'Timed out waiting for host after update',
        });
        return;
      }
      try {
        const response = await fetch('/api/status', {
          cache: 'no-store',
          signal: AbortSignal.timeout(Math.min(remaining, POLL_TIMEOUT_MS)),
        });
        if (!hostUpdate.updating || generation !== pollGeneration) return;
        if (response.ok) {
          const status = await response.json();
          if (!hostUpdate.updating || generation !== pollGeneration) return;
          if (expectedVersion && status.update?.current === expectedVersion) {
            location.reload();
            return;
          }
          receive(status.update);
        }
      } catch {}
      if (hostUpdate.updating && generation === pollGeneration) {
        pollTimer = setTimeout(poll, Math.min(POLL_INTERVAL_MS, Math.max(0, deadline - Date.now())));
      }
    };
    pollTimer = setTimeout(poll, FIRST_POLL_MS);
  }

  return receive;
}
