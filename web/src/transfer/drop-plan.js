// Decides where a drop goes: the destination of the upload job and what happens afterwards.

const isTrackable = (target) =>
  Boolean(target.trackWindow && target.windowId) &&
  Number.isFinite(target.relX) &&
  Number.isFinite(target.relY) &&
  target.winW > 0 &&
  target.winH > 0;

// The app window under the drop, so that the paste can follow the window if it moves.
function windowAnchor({ windowId, relX, relY, winW, winH }) {
  return { windowId, relX, relY, winW, winH };
}

/**
 * Plans a drop. `zoneDestination` is the destination of the drop target zone the files were
 * released on (undefined outside the zones); `target` is the host's answer for the drop
 * point, if any; `drop` describes the drop itself: { point, displayId, sharedWindowId,
 * inputMark, session }, where sharedWindowId names the shared window the point lies on.
 *
 * Resolves to { destination, options } for the upload queue. A zone always wins. Otherwise
 * a folder target with a path receives the files, the desktop target puts them on the
 * desktop, and an app target sends them to the clipboard with a `pasteInto` request for the
 * drop point. Everything else lands in the downloads folder.
 */
export function planDrop(zoneDestination, target, drop) {
  if (zoneDestination) return { destination: zoneDestination, options: {} };
  switch (target?.kind) {
    case 'folder':
      if (!target.path) break;
      return { destination: 'folder', options: { destPath: target.path, targetLabel: target.label } };
    case 'desktop':
      return { destination: 'desktop', options: {} };
    case 'app':
      return {
        destination: 'clipboard',
        options: {
          pasteInto: {
            point: drop.point,
            display: drop.displayId,
            sharedWindowId: drop.sharedWindowId || '',
            app: target.label || 'App',
            shortcut: target.pasteShortcut || '',
            inputMark: drop.inputMark,
            session: drop.session,
            anchor: isTrackable(target) ? windowAnchor(target) : null,
          },
        },
      };
  }
  return { destination: 'downloads', options: {} };
}

/**
 * The fields that ask the host to paste dropped files, added to the POST /api/clipboard
 * body next to `files`. `request` is the pasteInto of planDrop; `session` and `inputMark`
 * describe the present. Nothing is asked for in another session, nor after stage input
 * unless the target window is anchored (the host then decides, told by `interacted`).
 * On a shared window the point is relative to that window, which `windowId` names.
 */
export function pasteRequestFields(request, session, inputMark) {
  if (!request) return {};
  const sameSession = Boolean(session && request.session) && session === request.session;
  const interacted = inputMark !== request.inputMark;
  const { anchor, point, display, sharedWindowId } = request;
  if (!sameSession || (interacted && !anchor)) return {};
  return {
    paste: true,
    x: point.x,
    y: point.y,
    ...(display ? { display } : null),
    ...(anchor ? { ...anchor, interacted } : null),
    ...(sharedWindowId ? { windowId: sharedWindowId } : null),
  };
}
