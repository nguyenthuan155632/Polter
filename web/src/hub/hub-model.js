// What the hub page shows, read from the host's /api/status: no DOM here, so it can be tested.

/** Ports the Direct Network cannot use: the host's own loopback and Tailscale ports. */
const RESERVED_PORTS = [7443, 17581];

/** The links to share: the Tailscale one (or why there is none) and one per direct address. */
export function shareLinks(status) {
  const direct = status?.direct ?? {};
  const addresses = Array.isArray(direct.addresses) ? direct.addresses : [];
  return {
    tailscale: typeof status?.url === 'string' && status.url ? status.url : null,
    tailscaleProblem: status?.networkError || null,
    directOn: Boolean(direct.enabled),
    direct: direct.enabled
      ? addresses
          .map((row) => ({ label: row.label || row.interface || row.address, url: row.shareUrl || row.url }))
          .filter((row) => typeof row.url === 'string' && row.url)
      : [],
    directError: direct.error || null,
    port: Number.isInteger(direct.port) ? direct.port : null,
    noInterface: Boolean(direct.enabled) && addresses.length === 0,
  };
}

/** The host's reports of what does not work, as [field, text] pairs, in a fixed order. */
export function problemsOf(status) {
  const fields = ['displayError', 'videoProblem', 'soundProblem', 'inputProblem', 'clipboardProblem'];
  return fields.filter((field) => typeof status?.[field] === 'string' && status[field]).map((field) => [field, status[field]]);
}

/** The port typed in the port field, or null when the Direct Network cannot use it. */
export function portFrom(text) {
  const raw = String(text ?? '').trim();
  if (!/^\d{4,5}$/.test(raw)) return null;
  const port = Number(raw);
  return port >= 1024 && port <= 65535 && !RESERVED_PORTS.includes(port) ? port : null;
}

/** The address of the QR code picture of `text`, drawn by the host. */
export function qrSource(text) {
  return `/api/qr?text=${encodeURIComponent(text)}`;
}

/** The other computers of the tailnet, online first, then by name. */
export function sortedPeers(peers) {
  if (!Array.isArray(peers)) return [];
  return peers
    .filter((peer) => peer && typeof peer.url === 'string' && /^https:\/\//.test(peer.url))
    .sort((a, b) => Number(Boolean(b.online)) - Number(Boolean(a.online)) || String(a.name).localeCompare(String(b.name)));
}

/** One line for a display: its name and size in pixels. */
export function displayLine(display) {
  const width = display?.pixelWidth || display?.width;
  const height = display?.pixelHeight || display?.height;
  const size = width && height ? `${width} × ${height}` : '';
  return [display?.name, size].filter(Boolean).join(' · ');
}

/**
 * The start at login switch: whether it is on, whether it can be changed here, and why not.
 * `autostart` is the answer of /api/autostart (null when the host does not offer it), else the
 * status' read-only `launchAtLogin` is shown.
 */
export function loginSwitch(status, autostart) {
  if (!autostart || typeof autostart !== 'object') {
    return { checked: Boolean(status?.launchAtLogin), changeable: false, reason: null };
  }
  const changeable = autostart.available === true;
  return {
    checked: Boolean(autostart.enabled),
    changeable,
    reason: changeable ? null : (typeof autostart.reason === 'string' && autostart.reason) || null,
  };
}

/** Why the person at this computer still has to approve screen sharing, or null. */
export function approvalOf(status) {
  if (status?.platform !== 'linux' || status.screenRecording !== false) return null;
  const state = status.screenSharing?.state;
  return state === 'waiting' ? 'hub.approveNow' : 'hub.approveFirst';
}
