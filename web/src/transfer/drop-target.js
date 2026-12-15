// Asking the host what lies under the drop point: GET /api/drop-target?x=&y=[&display=].

/** Query URL for a normalized point (4 decimals) on a display. */
export function dropTargetUrl(point, displayId) {
  const params = new URLSearchParams({
    x: point.x.toFixed(4),
    y: point.y.toFixed(4),
  });
  if (displayId) params.set('display', displayId);
  return '/api/drop-target?' + params.toString();
}

/**
 * Validated fields of a drop-target answer, or null when it has no string `kind`.
 * kind is 'downloads' | 'desktop' | 'folder' | 'app'; window tracking fields describe the
 * app window under the point so a paste can follow it if it moves.
 */
export function parseDropTarget(data) {
  if (!data || typeof data.kind !== 'string') return null;
  return {
    kind: data.kind,
    label: typeof data.label === 'string' ? data.label : '',
    path: typeof data.path === 'string' ? data.path : '',
    pasteShortcut: typeof data.pasteShortcut === 'string' ? data.pasteShortcut : '',
    trackWindow: Boolean(data.trackWindow),
    windowId: typeof data.windowId === 'string' ? data.windowId : '',
    relX: Number.isFinite(data.relX) ? data.relX : null,
    relY: Number.isFinite(data.relY) ? data.relY : null,
    winW: Number.isFinite(data.winW) ? data.winW : 0,
    winH: Number.isFinite(data.winH) ? data.winH : 0,
  };
}

/** One query with a timeout; resolves to the parsed target plus `norm` and `display`, or null. */
export async function queryDropTarget(point, displayId, timeoutMs) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetch(dropTargetUrl(point, displayId), {
      cache: 'no-store',
      signal: controller.signal,
    });
    if (!response.ok) return null;
    const target = parseDropTarget(await response.json());
    if (!target) return null;
    return { ...target, norm: point, display: displayId };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}
