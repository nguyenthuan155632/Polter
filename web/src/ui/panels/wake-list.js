// The Wake-on-LAN section of the stream popover: offline peers on the host's network, each
// with a button that asks the host to send it a magic packet.
import { make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';

/** Units of "time ago", largest first. */
const AGO_UNITS = [
  [86400, 'ago.days'],
  [3600, 'ago.hours'],
  [60, 'ago.minutes'],
];

/** How long ago an ISO time was, in words; '' when unknown or before the year 2000. */
export function sinceText(iso) {
  if (typeof iso !== 'string' || !iso) return '';
  const at = Date.parse(iso);
  if (!Number.isFinite(at) || new Date(at).getUTCFullYear() < 2000) return '';
  const seconds = Math.max(0, Math.floor((Date.now() - at) / 1000));
  for (const [size, key] of AGO_UNITS) {
    if (seconds >= size) return t(key, { n: Math.floor(seconds / size) });
  }
  return t('ago.now');
}

function peerRow(peer, { getHost, showToast }) {
  const seen = sinceText(peer.lastSeen);
  const info = make('div', null, 'wake-text');
  info.append(
    make('span', peer.name || peer.mac, 'wake-label'),
    make('span', seen ? `${t('wake.offline')} · ${seen}` : t('wake.offline'), 'wake-seen'),
  );
  const button = make('button', t('wake.button'), 'wake-go');
  button.type = 'button';
  button.onclick = async () => {
    button.disabled = true;
    const target = peer.broadcast ? { mac: peer.mac, broadcast: peer.broadcast } : { mac: peer.mac };
    try {
      const answer = await hostRequest('/api/wake', 'POST', target);
      showToast?.(t('wake.sent', { host: answer?.via || getHost()?.name || '' }), 4000);
    } catch (error) {
      showToast?.(error?.message || t('wake.failed'), 5000);
    } finally {
      button.disabled = false;
    }
  };
  const row = make('div', null, 'wake-peer');
  row.append(info, button);
  return row;
}

/** The section for the host's wakeable peers, or null when none has a MAC address. */
export function wakeSection(peers, deps) {
  if (!Array.isArray(peers)) return null;
  const rows = peers.filter((peer) => peer?.mac).map((peer) => peerRow(peer, deps));
  if (rows.length === 0) return null;
  const list = make('div', null, 'wake-peers');
  list.append(...rows);
  const section = make('div', null, 'wake-block');
  section.append(make('div', t('wake.heading'), 'wake-heading'), list);
  return section;
}
