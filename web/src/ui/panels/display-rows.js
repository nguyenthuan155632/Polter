// Rows of the display popover's lists: one per host display, plus the "add virtual display"
// row, and one per window that can be shared on its own.
import { make } from '../../core/dom.js';
import { t } from '../../i18n/translate.js';

const scaleOf = (display) => `${Number((display.pixelWidth / display.width).toFixed(2))}×`;

/** "1440 × 900 · 2×": the size in points and the backing scale. */
export const sizeLine = (display) => `${display.width} × ${display.height} · ${scaleOf(display)}`;

function iconButton(text, className, label) {
  const button = make('button', text, className);
  button.type = 'button';
  button.title = label;
  button.setAttribute('aria-label', label);
  return button;
}

function newTabLink(display) {
  const link = make('a', '↗', 'screen-tool');
  link.href = `/display/${encodeURIComponent(display.id)}`;
  link.target = '_blank';
  link.rel = 'noopener';
  link.title = t('displays.newTab');
  link.setAttribute('aria-label', t('displays.newTabFor', { name: display.name }));
  return link;
}

/**
 * A display's row. onPick() runs when another display than the current one is chosen;
 * onRemove(button) is offered for virtual displays.
 */
export function displayRow(display, current, { onPick, onRemove }) {
  const pick = make('button', null, 'screen-pick');
  pick.type = 'button';
  pick.disabled = current;
  pick.setAttribute('aria-pressed', String(current));
  pick.onclick = onPick;
  const mark = make('span', current ? '✓' : '', 'screen-tick');
  mark.setAttribute('aria-hidden', 'true');
  const text = make('span', null, 'screen-text');
  text.append(make('span', display.name, 'screen-name'), make('span', sizeLine(display), 'screen-size'));
  pick.append(mark, text);

  const tools = make('div', null, 'screen-tools');
  tools.append(newTabLink(display));
  if (display.isVirtual) {
    const remove = iconButton('×', 'screen-tool danger', t('displays.removeVirtual'));
    remove.onclick = () => onRemove(remove);
    tools.append(remove);
  }
  const row = make('div', null, current ? 'screen-row active' : 'screen-row');
  row.append(pick, tools);
  return row;
}

/**
 * A shareable window's row: app name, title and size, all as plain text since window titles
 * come from whatever runs on the host. onPick() runs when another window than the current
 * one is chosen.
 */
export function windowRow(shared, current, onPick) {
  const pick = make('button', null, 'screen-pick');
  pick.type = 'button';
  pick.disabled = current;
  pick.setAttribute('aria-pressed', String(current));
  pick.onclick = onPick;
  const mark = make('span', current ? '✓' : '', 'screen-tick');
  mark.setAttribute('aria-hidden', 'true');
  const text = make('span', null, 'screen-text');
  text.append(make('span', shared.app || t('windows.unnamed'), 'screen-name'));
  if (shared.title) {
    text.append(make('span', shared.title, 'screen-title'));
    pick.title = shared.title;
  }
  if (shared.width && shared.height) text.append(make('span', `${shared.width} × ${shared.height}`, 'screen-size'));
  pick.append(mark, text);
  const row = make('div', null, current ? 'screen-row active' : 'screen-row');
  row.append(pick);
  return row;
}

/** The "add virtual display" row. */
export function addVirtualRow(busy, onAdd) {
  const add = make('button', t('displays.addVirtual'), 'screen-add');
  add.type = 'button';
  add.title = t('displays.addVirtualHint');
  add.disabled = busy;
  add.onclick = () => onAdd(add);
  return add;
}

const SIZE_FIELDS = ['width', 'height', 'pixelWidth', 'pixelHeight'];
const FLAG_FIELDS = ['isVirtual', 'canRestore'];

/** True when two records of the same display differ in size, scale or kind. */
export const displayReshaped = (before, after) =>
  SIZE_FIELDS.some((field) => after[field] !== before[field]) ||
  FLAG_FIELDS.some((field) => Boolean(after[field]) !== Boolean(before[field]));

/** A string that changes whenever the popover's list would look different. */
export const listFingerprint = (host) =>
  JSON.stringify([
    host.virtualDisplays !== false,
    (host.displays || []).map((d) => [d.id, d.name, ...SIZE_FIELDS.map((field) => d[field]), ...FLAG_FIELDS.map((field) => Boolean(d[field]))]),
  ]);
