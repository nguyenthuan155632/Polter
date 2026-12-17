// The label that follows the pointer during a file drag and names where a drop would go.
import { byId } from '../core/dom.js';
import { t } from '../i18n/translate.js';

/** Size assumed for the hint before it has been laid out. */
const UNMEASURED = { width: 168, height: 30 };
/** Offset of the hint from the pointer, and its minimum distance from the window edges. */
const POINTER_GAP = { x: 16, y: 18 };
const EDGE_MARGIN = 8;

const WORDING = {
  folder: (target) => target.label && t('drop.toFolder', { name: target.label }),
  desktop: () => t('drop.toDesktop'),
  app: (target) => target.label && t('drop.pasteIn', { name: target.label }),
};

/** What the hint says for a host target; unnamed folders and apps read as the downloads folder. */
function hintWording(target) {
  return WORDING[target.kind]?.(target) || t('drop.toDownloads');
}

// Keeps `wanted` at least EDGE_MARGIN away from both ends of a window dimension.
const withinWindow = (wanted, extent, size) =>
  Math.min(Math.max(EDGE_MARGIN, wanted), Math.max(EDGE_MARGIN, extent - size - EDGE_MARGIN));

export class DropHint {
  #bubble = byId('drop-hint');
  #label = byId('drop-hint-label');

  /** Places the visible hint beside the pointer. */
  follow(clientX, clientY) {
    const bubble = this.#bubble;
    if (!bubble || bubble.hidden) return;
    const left = withinWindow(clientX + POINTER_GAP.x, window.innerWidth, bubble.offsetWidth || UNMEASURED.width);
    const top = withinWindow(clientY + POINTER_GAP.y, window.innerHeight, bubble.offsetHeight || UNMEASURED.height);
    bubble.style.transform = `translate3d(${Math.round(left)}px,${Math.round(top)}px,0)`;
  }

  conceal() {
    if (!this.#bubble) return;
    this.#bubble.classList.remove('visible');
    this.#bubble.hidden = true;
  }

  /** Names `target` at the pointer position `at`; without either the hint is hidden. */
  announce(target, at) {
    const bubble = this.#bubble;
    const label = this.#label;
    if (!bubble || !label) return;
    if (!target || !at) {
      this.conceal();
      return;
    }
    const kind = target.kind || 'downloads';
    if (bubble.dataset.kind !== kind) bubble.dataset.kind = kind;
    const wording = hintWording(target);
    if (label.textContent !== wording) label.textContent = wording;
    const appearing = bubble.hidden;
    bubble.hidden = false;
    this.follow(at.x, at.y);
    // Reading the width lets the fade-in start from the placed position.
    if (appearing) void bubble.offsetWidth;
    bubble.classList.add('visible');
  }
}
