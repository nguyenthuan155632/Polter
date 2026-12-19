// Dragging files from this computer onto the remote stage.
//
// While a file drag is over the page, the drop target row appears and the host is asked
// what lies under the pointer: a folder, the desktop or an app. A hint next to the pointer
// names the target, and the remote pointer follows the drag. On drop the files are gathered
// and handed to the upload queue with the planned destination.
import { byId } from '../core/dom.js';
import { t } from '../i18n/translate.js';
import { DropHint } from './drop-hint.js';
import { planDrop } from './drop-plan.js';
import { TargetProbe } from './drop-probe.js';
import { queryDropTarget } from './drop-target.js';
import { gatherDroppedItems } from './dropped-items.js';

/** A probed target is reused at drop time when the drop is this close to where it was probed. */
const REUSE_WITHIN_PX = 16;
const DROP_QUERY_TIMEOUT_MS = 280;
/** Minimum spacing of the remote pointer moves sent during a drag. */
const POINTER_ECHO_SPACING_MS = 16;

const hasFiles = (event) => [...(event.dataTransfer?.types ?? [])].includes('Files');
const outsideUnit = (value) => value < 0 || value > 1;

// A target found during the drag answers for the drop when nothing may have changed since:
// no query was under way, the display and shared window are the same, the window is not
// tracked (a tracked window may have moved) and the pointer was released next to the probed point.
function answersDrop(found, { busy, displayId, sharedWindowId, clientX, clientY }) {
  if (!found || busy || found.trackWindow || found.display !== displayId) return false;
  if ((found.shared || '') !== sharedWindowId) return false;
  return Math.hypot(clientX - found.clientX, clientY - found.clientY) <= REUSE_WITHIN_PX;
}

/**
 * Installs the window drag listeners. enqueue(items, roots, destination, options) is the
 * upload queue; inputMark() and sessionKey() describe the state at drop time so a later
 * automatic paste can check nothing changed. getHost() is the host's latest status.
 */
export function attachDropZone({ stage, viewport, getSession, getDisplay, getWindow, getHost, showToast, enqueue, inputMark, sessionKey }) {
  const zoneRow = byId('drop-targets');
  const zones = Array.from(zoneRow.querySelectorAll('.drop-target'));
  const fallbackZone = zones.find((zone) => zone.dataset.destination === 'downloads') ?? zones[0] ?? null;
  const hint = new DropHint();
  /** depth counts nested dragenter events; `at` is the latest pointer position. */
  const drag = { depth: 0, overZones: false, at: null };
  let pointerEchoedAt = 0;

  const shownDisplayId = () => getDisplay?.()?.id || '';
  const sharedWindowId = () => getWindow?.()?.id || '';
  const markZone = (chosen) => {
    for (const zone of zones) zone.classList.toggle('active', zone === chosen);
  };
  const hintAnchor = () => (drag.depth > 0 && !drag.overZones ? drag.at : null);

  // Client coordinates as fractions of the remote picture, or null outside of it.
  function toStagePoint(clientX, clientY) {
    const frame = viewport?.frame || stage?.getBoundingClientRect?.();
    if (!frame?.width || !frame.height) return null;
    const point = { x: (clientX - frame.left) / frame.width, y: (clientY - frame.top) / frame.height };
    return outsideUnit(point.x) || outsideUnit(point.y) ? null : point;
  }

  const probe = new TargetProbe({
    drag,
    locate: toStagePoint,
    displayId: shownDisplayId,
    windowId: sharedWindowId,
    // A host that says it cannot find what lies at a point (`dropAtPoint: false`) is not asked.
    enabled: () => getHost?.()?.dropAtPoint !== false,
    report(target) {
      if (!target) {
        hint.conceal();
      } else if (!drag.overZones) {
        markZone(target.kind === 'downloads' ? fallbackZone : null);
        hint.announce(target, hintAnchor());
      }
    },
  });

  // Marks the zone under the pointer, or the downloads zone while the host names no other place.
  function trackPointer(element) {
    drag.overZones = Boolean(element?.closest?.('#drop-targets'));
    const hostChose = Boolean(probe.found?.kind) && probe.found.kind !== 'downloads';
    const implied = drag.depth > 0 && !hostChose ? fallbackZone : null;
    markZone(element?.closest?.('.drop-target') || implied);
    if (drag.overZones) hint.conceal();
    else if (probe.found) hint.announce(probe.found, hintAnchor());
  }

  function endDrag() {
    Object.assign(drag, { depth: 0, overZones: false, at: null });
    pointerEchoedAt = 0;
    probe.reset();
    zoneRow.hidden = true;
    stage.classList.remove('drag-over');
    hint.conceal();
    trackPointer(null);
  }

  // Moves the remote pointer with the drag so that hover effects on the host follow it.
  function echoPointer(clientX, clientY) {
    if (drag.overZones) return;
    const now = performance.now();
    if (now - pointerEchoedAt < POINTER_ECHO_SPACING_MS) return;
    const point = toStagePoint(clientX, clientY);
    if (!point) return;
    pointerEchoedAt = now;
    getSession()?.sendInput?.({ type: 'pointer', action: 'move', ...point, buttons: 0, modifiers: 0 });
  }

  // Everything a moving drag does on the stage side.
  function followDrag({ clientX, clientY }) {
    echoPointer(clientX, clientY);
    probe.consider(clientX, clientY);
  }

  const isOurs = (event) => hasFiles(event) && Boolean(getSession());

  window.addEventListener('dragenter', (event) => {
    if (!isOurs(event)) return;
    event.preventDefault();
    drag.depth += 1;
    zoneRow.hidden = false;
    stage.classList.add('drag-over');
    drag.at = { x: event.clientX, y: event.clientY };
    trackPointer(event.target);
    followDrag(event);
  });

  window.addEventListener('dragover', (event) => {
    if (!isOurs(event)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'copy';
    drag.at = { x: event.clientX, y: event.clientY };
    trackPointer(event.target);
    if (drag.overZones) return;
    hint.follow(event.clientX, event.clientY);
    followDrag(event);
  });

  window.addEventListener('dragleave', (event) => {
    if (!hasFiles(event)) return;
    drag.depth = Math.max(0, drag.depth - 1);
    if (drag.depth === 0) endDrag();
  });

  // The host target of a drop outside the zones: the one found during the drag when it
  // still answers for the drop, otherwise a fresh query.
  function targetOfDrop(point, drop) {
    if (!point) return null;
    if (answersDrop(drop.found, drop)) return drop.found;
    return queryDropTarget(point, drop.displayId, DROP_QUERY_TIMEOUT_MS, drop.sharedWindowId);
  }

  window.addEventListener('drop', async (event) => {
    if (!isOurs(event)) return;
    event.preventDefault();
    // The DataTransfer, the event and the drag state are only valid before the first await.
    const { clientX, clientY, dataTransfer } = event;
    const entries = Array.from(dataTransfer?.items ?? [], (item) => item.webkitGetAsEntry?.()).filter(Boolean);
    const files = Array.from(dataTransfer?.files ?? []);
    const zone = event.target?.closest?.('.drop-target');
    const drop = {
      clientX,
      clientY,
      displayId: shownDisplayId(),
      sharedWindowId: sharedWindowId(),
      inputMark: inputMark(),
      session: sessionKey(),
      point: zone ? null : toStagePoint(clientX, clientY),
      found: zone ? null : probe.found,
      busy: probe.busy,
    };
    endDrag();

    const [{ items, roots }, target] = await Promise.all([
      gatherDroppedItems(entries, files),
      targetOfDrop(drop.point, drop),
    ]);
    if (items.length === 0) {
      if (roots.length > 0) showToast(t('files.emptyFolder'), { autoHideMs: 3000 });
      return;
    }

    const { destination, options } = planDrop(zone && (zone.dataset.destination || 'downloads'), target, drop);
    enqueue(items, roots, destination, options);
    if (destination === 'clipboard') stage.focus({ preventScroll: true });
  });
}
