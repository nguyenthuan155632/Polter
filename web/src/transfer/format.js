// Human-readable sizes, rates and remaining times for the transfer UI.
import { t } from '../i18n/translate.js';

/** Binary units from the largest down, with the decimals each one is shown with. */
const BYTE_UNITS = [
  { suffix: 'GB', factor: 1024 ** 3, decimals: 2 },
  { suffix: 'MB', factor: 1024 ** 2, decimals: 1 },
  { suffix: 'KB', factor: 1024, decimals: 1 },
];

/** '512 B', '1.5 KB', '2.0 MB', '1.25 GB'. */
export function formatByteSize(bytes) {
  const amount = Number(bytes) || 0;
  const unit = BYTE_UNITS.find(({ factor }) => amount >= factor);
  return unit ? `${(amount / unit.factor).toFixed(unit.decimals)} ${unit.suffix}` : `${amount} B`;
}

const isPositive = (value) => Number.isFinite(value) && value > 0;

/** '1.5 MB/s', or '' when the rate is unknown. */
export const formatRate = (bytesPerSecond) => (isPositive(bytesPerSecond) ? `${formatByteSize(bytesPerSecond)}/s` : '');

/** Localized remaining time ('12s left', '3m 5s left'), or '' when unknown. */
export function formatRemaining(seconds) {
  if (!isPositive(seconds)) return '';
  const whole = Math.max(1, Math.round(seconds));
  const minutes = Math.trunc(whole / 60);
  return minutes > 0
    ? t('files.minutesLeft', { m: minutes, s: whole - minutes * 60 })
    : t('files.secondsLeft', { s: whole });
}
