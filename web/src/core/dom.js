// Small DOM helpers shared by every part of the viewer.

/** Returns the element with the given id, or null. */
export const byId = (id) => document.getElementById(id);

/** Creates an element with optional text content and class name. */
export function make(tag, text, className) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (className) node.className = className;
  return node;
}

/**
 * Sets the visible label of a control bar button: the text of its `.bar-label`
 * child when it has one, otherwise the button text itself.
 */
export function setButtonLabel(id, text) {
  const button = byId(id);
  const label = button.querySelector('.bar-label');
  if (label) label.textContent = text;
  else button.textContent = text;
}

/**
 * Copies text with the async Clipboard API, falling back to a hidden textarea
 * and execCommand('copy'). Resolves to whether the copy succeeded.
 */
export async function copyText(text) {
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {}
  }
  const field = document.createElement('textarea');
  field.value = text;
  field.setAttribute('readonly', '');
  field.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0';
  document.body.appendChild(field);
  field.select();
  let copied = false;
  try {
    copied = document.execCommand('copy');
  } catch {}
  field.remove();
  return copied;
}
