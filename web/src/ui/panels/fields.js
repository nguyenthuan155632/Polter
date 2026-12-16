// Labelled form rows for the popovers. Each builder answers { row, select }: the caller
// places `row`, and select(value) shows `value` as chosen without reporting it.
import { make } from '../../core/dom.js';

function captioned(tag, caption, control) {
  const row = make(tag, null, 'field');
  row.append(make('span', caption), control);
  return row;
}

/** A row of toggle buttons for [value, title] choices; onPick(value) runs on a press. */
export function choiceRow(caption, choices, chosen, onPick) {
  const group = make('div', null, 'choice-group');
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', caption);
  const buttons = choices.map(([value, title]) => {
    const button = make('button', title);
    button.type = 'button';
    button.onclick = () => {
      select(value);
      onPick(value);
    };
    return [value, button];
  });
  function select(value) {
    for (const [own, button] of buttons) button.setAttribute('aria-pressed', String(own === value));
  }
  group.append(...buttons.map(([, button]) => button));
  select(chosen);
  return { row: captioned('div', caption, group), select };
}

/** A <select> row for [value, title] choices; `select` is the element itself. */
export function menuRow(caption, choices, chosen, onPick) {
  const select = make('select');
  for (const [value, title] of choices) select.add(new Option(title, value));
  select.value = chosen;
  select.onchange = () => onPick(select.value);
  return { row: captioned('label', caption, select), select };
}
