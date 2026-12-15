// Human-readable sizes, rates and remaining times for the transfer UI.
import { t } from '../i18n/translate.js';

/** '512 B', '1.5 KB', '2.0 MB', '1.25 GB'. */
export function formatByteSize(bytes) {
  const n = Number(bytes) || 0;
  if (n < 1024) return n + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
  if (n < 1024 * 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + ' MB';
  return (n / (1024 * 1024 * 1024)).toFixed(2) + ' GB';
}

/** '1.5 MB/s', or '' when the rate is unknown. */
export function formatRate(bytesPerSecond) {
  if (!Number.isFinite(bytesPerSecond) || bytesPerSecond <= 0) return '';
  return formatByteSize(bytesPerSecond) + '/s';
}

/** Localized remaining time ('12s left', '3m 5s left'), or '' when unknown. */
export function formatRemaining(seconds) {
  if (!Number.isFinite(seconds) || seconds <= 0) return '';
  const s = Math.max(1, Math.round(seconds));
  if (s < 60) return t('transfer.etaSeconds', { s });
  return t('transfer.etaMinutes', { m: Math.floor(s / 60), s: s % 60 });
}
