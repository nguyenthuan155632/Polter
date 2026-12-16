// Small DOM helpers shared by every part of the viewer.

/** Returns the element with the given id, or null. */
export const byId = (id) => document.getElementById(id);

/** Creates an element with optional text content and class name. */
export function make(tag, text, className) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (text) element.textContent = text;
  return element;
}

/**
 * Sets the visible label of a control bar button: the text of its `.dock-caption`
 * child when it has one, otherwise the button text itself.
 */
export function setButtonLabel(id, text) {
  const button = byId(id);
  (button.querySelector('.dock-caption') ?? button).textContent = text;
}

async function copyWithClipboardApi(text) {
  if (!navigator.clipboard?.writeText) return false;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    return false;
  }
  return true;
}

// Selects the text in an off-screen read-only textarea and runs the legacy copy command.
function copyWithSelection(text) {
  const scratch = make('textarea');
  scratch.value = text;
  scratch.setAttribute('readonly', '');
  Object.assign(scratch.style, { position: 'fixed', left: '-9999px', top: '0', opacity: '0' });
  document.body.append(scratch);
  scratch.select();
  try {
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    scratch.remove();
  }
}

/**
 * Copies text with the async Clipboard API, falling back to a hidden textarea
 * and execCommand('copy'). Resolves to whether the copy succeeded.
 */
export async function copyText(text) {
  return (await copyWithClipboardApi(text)) || copyWithSelection(text);
}
