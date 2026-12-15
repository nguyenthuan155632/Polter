// Form rows used in the popovers.
import { make } from '../../core/dom.js';

/** A labelled row of toggle buttons; onChange(value) runs when one is pressed. */
export function segmentedField(parent, label, choices, selected, onChange) {
  const row = make('div', null, 'field');
  const group = make('div', null, 'segmented');
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', label);
  const buttons = [];
  for (const [value, title] of choices) {
    const button = make('button', title);
    button.type = 'button';
    button.setAttribute('aria-pressed', String(value === selected));
    button.onclick = () => {
      for (const item of buttons) item.setAttribute('aria-pressed', String(item === button));
      onChange(value);
    };
    buttons.push(button);
    group.append(button);
  }
  row.append(make('span', label), group);
  parent.append(row);
  return row;
}

/** A labelled select; onChange(value) runs on every change. */
export function selectField(parent, label, choices, selected, onChange) {
  const row = make('label', null, 'field');
  const select = make('select');
  for (const [value, title] of choices) select.add(new Option(title, value));
  select.value = selected;
  select.onchange = () => onChange(select.value);
  row.append(make('span', label), select);
  parent.append(row);
  return row;
}
