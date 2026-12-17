// Asking the host what lies under the drop point:
// GET /api/drop-target?x=&y=[&display=][&windowId=].

/**
 * Query URL for a normalized point (4 decimals) on a display, or on the shared window
 * `windowId` of it.
 */
export function dropTargetUrl(point, displayId, windowId) {
  const query = new URLSearchParams();
  for (const axis of ['x', 'y']) query.set(axis, point[axis].toFixed(4));
  if (displayId) query.set('display', displayId);
  if (windowId) query.set('windowId', windowId);
  return `/api/drop-target?${query}`;
}

const stringOr = (value, fallback) => (typeof value === 'string' ? value : fallback);
const finiteOr = (value, fallback) => (Number.isFinite(value) ? value : fallback);

/**
 * Validated fields of a drop-target answer, or null when it has no string `kind`.
 * kind is 'downloads' | 'desktop' | 'folder' | 'app'; window tracking fields describe the
 * app window under the point so a paste can follow it if it moves.
 */
export function parseDropTarget(data) {
  const kind = stringOr(data?.kind, null);
  if (kind === null) return null;
  return {
    kind,
    label: stringOr(data.label, ''),
    path: stringOr(data.path, ''),
    pasteShortcut: stringOr(data.pasteShortcut, ''),
    trackWindow: Boolean(data.trackWindow),
    windowId: stringOr(data.windowId, ''),
    relX: finiteOr(data.relX, null),
    relY: finiteOr(data.relY, null),
    winW: finiteOr(data.winW, 0),
    winH: finiteOr(data.winH, 0),
  };
}

/**
 * One query. Resolves to the raw answer, or null when the host refused. Rejects when the
 * request fails or `signal` aborts it.
 */
export async function fetchDropTarget(point, displayId, signal, windowId) {
  const response = await fetch(dropTargetUrl(point, displayId, windowId), { cache: 'no-store', signal });
  return response.ok ? response.json() : null;
}

/**
 * One query with a timeout; resolves to the parsed target plus `norm`, `display` and
 * `shared` (the shared window queried on, '' for a whole display), or null.
 */
export async function queryDropTarget(point, displayId, timeoutMs, windowId = '') {
  const deadline = new AbortController();
  const timer = setTimeout(() => deadline.abort(), timeoutMs);
  try {
    const target = parseDropTarget(await fetchDropTarget(point, displayId, deadline.signal, windowId));
    return target && { ...target, norm: point, display: displayId, shared: windowId };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}
