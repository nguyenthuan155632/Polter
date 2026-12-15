// Dragging files from this computer onto the remote stage.
//
// While a file drag is over the page, the drop target row appears and the host is asked
// (throttled) what lies under the pointer: a folder, the desktop or an app. A hint next to the
// pointer names the target, and the remote pointer follows the drag. On drop the files are
// gathered and handed to the upload queue with the chosen destination.
import { t } from '../i18n/translate.js';
import { byId } from '../core/dom.js';
import { gatherDroppedItems } from './dropped-items.js';
import { dropTargetUrl, parseDropTarget, queryDropTarget } from './drop-target.js';

const PROBE_INTERVAL_MS = 130;
/** A known target is kept while the pointer stays this close (and for up to 1 s). */
const PROBE_MOVE_PX = 12;
/** A probed target is reused at drop time when the drop is this close to where it was probed. */
const STALE_TARGET_PX = 16;
const FINAL_PROBE_TIMEOUT_MS = 280;
/** Minimum spacing of the remote pointer moves sent during a drag. */
const HOVER_MOVE_INTERVAL_MS = 16;

/**
 * Installs the window drag listeners. enqueue(items, topLevelNames, destination, options) is
 * the upload queue; interactionCount() and sessionKey() describe the state at drop time so a
 * later automatic paste can check nothing changed.
 */
export function attachDropZone({ stage, viewport, getSession, getDisplay, showToast, enqueue, interactionCount, sessionKey }) {
  const targetRow = byId('drop-targets');
  const zones = [...targetRow.querySelectorAll('.drop-target')];
  const defaultZone = zones.find((zone) => zone.dataset.destination === 'downloads') || zones[0] || null;
  const hint = byId('drop-hint');
  const hintLabel = byId('drop-hint-label');
  let dragDepth = 0;
  let probedTarget = null;
  let lastProbeAt = 0;
  let lastProbeX = -1e9;
  let lastProbeY = -1e9;
  let probeTimer = null;
  let probeAbort = null;
  let probeInFlight = false;
  let lastDragPoint = null;
  let overTargetRow = false;
  let lastHoverMoveAt = 0;

  function normalizedPoint(clientX, clientY) {
    const frame = viewport?.frame || stage?.getBoundingClientRect?.();
    if (!frame || !frame.width || !frame.height) return null;
    const x = (clientX - frame.left) / frame.width;
    const y = (clientY - frame.top) / frame.height;
    if (x < 0 || x > 1 || y < 0 || y > 1) return null;
    return { x, y };
  }

  function hintText(target) {
    if (!target) return '';
    if (target.kind === 'folder' && target.label) return t('drop.copyToFolder', { name: target.label });
    if (target.kind === 'desktop') return t('drop.copyToDesktop');
    if (target.kind === 'app' && target.label) return t('drop.pasteInto', { name: target.label });
    return t('drop.copyToDownloads');
  }

  function placeHint(clientX, clientY) {
    if (!hint || hint.hidden) return;
    const width = hint.offsetWidth || 168;
    const height = hint.offsetHeight || 30;
    const x = Math.min(Math.max(8, clientX + 16), Math.max(8, window.innerWidth - width - 8));
    const y = Math.min(Math.max(8, clientY + 18), Math.max(8, window.innerHeight - height - 8));
    hint.style.transform = `translate3d(${Math.round(x)}px,${Math.round(y)}px,0)`;
  }

  function hideHint() {
    if (!hint) return;
    hint.classList.remove('visible');
    hint.hidden = true;
  }

  function showHint(target) {
    if (!hint || !hintLabel) return;
    if (dragDepth === 0 || overTargetRow || !target || !lastDragPoint) {
      hideHint();
      return;
    }
    const kind = target.kind || 'downloads';
    const text = hintText(target);
    if (hint.dataset.kind !== kind) {
      hint.dataset.kind = kind;
    }
    if (hintLabel.textContent !== text) {
      hintLabel.textContent = text;
    }
    if (hint.hidden) {
      hint.hidden = false;
      placeHint(lastDragPoint.x, lastDragPoint.y);
      void hint.offsetWidth;
      hint.classList.add('visible');
    } else {
      placeHint(lastDragPoint.x, lastDragPoint.y);
      hint.classList.add('visible');
    }
  }

  function highlightZone(element) {
    const hovered = element?.closest?.('.drop-target') || null;
    overTargetRow = Boolean(element?.closest?.('#drop-targets'));
    const hostChoseTarget = Boolean(probedTarget && probedTarget.kind && probedTarget.kind !== 'downloads');
    const active = hovered || (dragDepth > 0 && !hostChoseTarget ? defaultZone : null);
    for (const zone of zones) zone.classList.toggle('active', zone === active);
    if (overTargetRow) {
      hideHint();
    } else if (probedTarget) {
      showHint(probedTarget);
    }
  }

  async function probe(clientX, clientY) {
    if (dragDepth === 0 || overTargetRow || probeInFlight) return;
    const point = normalizedPoint(clientX, clientY);
    if (!point) {
      probedTarget = null;
      hideHint();
      return;
    }
    lastProbeAt = performance.now();
    lastProbeX = clientX;
    lastProbeY = clientY;
    probeInFlight = true;
    const controller = new AbortController();
    probeAbort = controller;
    const displayId = getDisplay?.()?.id || '';
    try {
      const response = await fetch(dropTargetUrl(point, displayId), {
        cache: 'no-store',
        signal: controller.signal,
      });
      if (!response.ok) return;
      const data = await response.json();
      if (dragDepth === 0 || controller.signal.aborted) return;
      const target = parseDropTarget(data);
      if (target) {
        probedTarget = { ...target, norm: point, clientX, clientY, display: displayId };
        if (!overTargetRow) {
          for (const zone of zones) {
            zone.classList.toggle('active', probedTarget.kind === 'downloads' && zone === defaultZone);
          }
          showHint(probedTarget);
        }
      }
    } catch {
      // A failed or aborted probe keeps the current target.
    } finally {
      if (probeAbort === controller) probeAbort = null;
      probeInFlight = false;
    }
  }

  function scheduleProbe(clientX, clientY) {
    if (overTargetRow) return;
    const dx = clientX - lastProbeX;
    const dy = clientY - lastProbeY;
    const distanceSquared = dx * dx + dy * dy;
    const elapsed = performance.now() - lastProbeAt;
    if (probedTarget && distanceSquared < PROBE_MOVE_PX * PROBE_MOVE_PX && elapsed < 1000) {
      return;
    }
    if (elapsed >= PROBE_INTERVAL_MS && !probeInFlight) {
      clearTimeout(probeTimer);
      probeTimer = null;
      void probe(clientX, clientY);
      return;
    }
    if (!probeTimer) {
      const wait = Math.max(20, PROBE_INTERVAL_MS - elapsed);
      probeTimer = setTimeout(() => {
        probeTimer = null;
        if (dragDepth > 0 && !overTargetRow && lastDragPoint) {
          void probe(lastDragPoint.x, lastDragPoint.y);
        }
      }, wait);
    }
  }

  const carriesFiles = (event) => Array.from(event.dataTransfer?.types || []).includes('Files');

  function endDrag() {
    dragDepth = 0;
    overTargetRow = false;
    lastDragPoint = null;
    probedTarget = null;
    lastProbeAt = 0;
    lastProbeX = -1e9;
    lastProbeY = -1e9;
    lastHoverMoveAt = 0;
    clearTimeout(probeTimer);
    probeTimer = null;
    try {
      probeAbort?.abort();
    } catch {}
    probeAbort = null;
    probeInFlight = false;
    targetRow.hidden = true;
    stage.classList.remove('file-drag');
    hideHint();
    highlightZone(null);
  }

  // Moves the remote pointer with the drag so that hover effects on the host follow it.
  function followWithRemotePointer(clientX, clientY) {
    if (overTargetRow) return;
    const now = performance.now();
    if (now - lastHoverMoveAt < HOVER_MOVE_INTERVAL_MS) return;
    const point = normalizedPoint(clientX, clientY);
    if (!point) return;
    lastHoverMoveAt = now;
    getSession()?.sendInput?.({
      type: 'pointer',
      action: 'move',
      x: point.x,
      y: point.y,
      buttons: 0,
      modifiers: 0,
    });
  }

  window.addEventListener('dragenter', (event) => {
    if (!carriesFiles(event) || !getSession()) return;
    event.preventDefault();
    dragDepth++;
    targetRow.hidden = false;
    stage.classList.add('file-drag');
    lastDragPoint = { x: event.clientX, y: event.clientY };
    highlightZone(event.target);
    followWithRemotePointer(event.clientX, event.clientY);
    scheduleProbe(event.clientX, event.clientY);
  });
  window.addEventListener('dragover', (event) => {
    if (!carriesFiles(event) || !getSession()) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'copy';
    lastDragPoint = { x: event.clientX, y: event.clientY };
    highlightZone(event.target);
    if (!overTargetRow) {
      placeHint(event.clientX, event.clientY);
      followWithRemotePointer(event.clientX, event.clientY);
      scheduleProbe(event.clientX, event.clientY);
    }
  });
  window.addEventListener('dragleave', (event) => {
    if (!carriesFiles(event)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) endDrag();
  });

  window.addEventListener('drop', async (event) => {
    if (!carriesFiles(event) || !getSession()) return;
    event.preventDefault();
    // Everything from the DataTransfer and the event is read before the first await.
    const entries = Array.from(event.dataTransfer?.items || [])
      .map((item) => (typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null))
      .filter(Boolean);
    const fallbackFiles = Array.from(event.dataTransfer?.files || []);
    const zone = event.target?.closest?.('.drop-target');
    const dropX = event.clientX;
    const dropY = event.clientY;
    const dropInteractionCount = interactionCount();
    const dropSessionKey = sessionKey();
    const dropPoint = zone ? null : normalizedPoint(dropX, dropY);
    const displayId = getDisplay?.()?.id || '';
    const cachedTarget = zone ? null : probedTarget;
    const probeWasInFlight = probeInFlight;
    endDrag();

    const distance =
      cachedTarget && Number.isFinite(cachedTarget.clientX) && Number.isFinite(cachedTarget.clientY)
        ? Math.hypot(dropX - cachedTarget.clientX, dropY - cachedTarget.clientY)
        : Infinity;
    const cachedIsFresh = Boolean(
      !zone &&
      dropPoint &&
      !probeWasInFlight &&
      cachedTarget &&
      !cachedTarget.trackWindow &&
      cachedTarget.display === displayId &&
      distance <= STALE_TARGET_PX
    );

    const [{ items, topLevelNames }, freshTarget] = await Promise.all([
      gatherDroppedItems(entries, fallbackFiles),
      !zone && dropPoint
        ? (cachedIsFresh ? Promise.resolve(cachedTarget) : queryDropTarget(dropPoint, displayId, FINAL_PROBE_TIMEOUT_MS))
        : Promise.resolve(null),
    ]);

    if (items.length === 0) {
      if (topLevelNames.length > 0) {
        showToast(t('transfer.emptyFolder'), { autoHideMs: 3000 });
      }
      return;
    }

    let destination = zone?.dataset.destination || 'downloads';
    let options = {};
    const target = zone ? null : freshTarget;
    if (!zone && target) {
      if (target.kind === 'folder' && target.path) {
        destination = 'folder';
        options = { destPath: target.path, targetLabel: target.label };
      } else if (target.kind === 'desktop') {
        destination = 'desktop';
      } else if (target.kind === 'app') {
        destination = 'clipboard';
        const point = dropPoint || target.norm;
        const windowTrack =
          target.trackWindow &&
          target.windowId &&
          Number.isFinite(target.relX) &&
          Number.isFinite(target.relY) &&
          target.winW > 0 &&
          target.winH > 0
            ? {
                windowId: target.windowId,
                relX: target.relX,
                relY: target.relY,
                winW: target.winW,
                winH: target.winH,
              }
            : null;
        options = {
          autoPaste: point ? {
            x: point.x,
            y: point.y,
            display: displayId || target.display || '',
            appLabel: target.label || 'App',
            pasteShortcut: target.pasteShortcut || '',
            interactionSeq: dropInteractionCount,
            sessionKey: dropSessionKey,
            windowTrack,
          } : null,
        };
      }
    }
    enqueue(items, topLevelNames, destination, options);
    if (destination === 'clipboard') {
      stage.focus({ preventScroll: true });
    }
  });
}
