// Mirrors the host's cursor shape: as the CSS cursor of the stage for mouse viewers and as
// the drawing of the synthetic touch pointer.

/** CSS cursor names the host may report; anything else falls back to the default cursor. */
export const HOST_CURSOR_NAMES = new Set([
  'default', 'text', 'pointer', 'ew-resize', 'ns-resize', 'nwse-resize',
  'nesw-resize', 'move', 'wait', 'progress', 'crosshair', 'not-allowed', 'grab', 'grabbing',
]);

/** Touch pointer drawings (24x24 SVG content) and their hot spots, by cursor name. */
export const TOUCH_POINTER_SHAPES = {
  default: {
    cx: 3.8, cy: 2.3,
    svg: '<path d="M4 2.5L4 19.2L8.4 14.9L11.6 21.4L14.2 20.1L11 13.7L17.2 13.7Z" fill="#111114" stroke="#ffffff" stroke-width="1.65" stroke-linejoin="round"/>',
  },
  pointer: {
    cx: 9.2, cy: 2.2,
    svg: '<path d="M8.2 11.2V3.3a1.45 1.45 0 0 1 2.9 0v5.1h.6a1.35 1.35 0 0 1 2.4.7h.5a1.35 1.35 0 0 1 2.3.8h.3a1.35 1.35 0 0 1 2.3 1v3.7c0 3.7-2.4 6.2-5.9 6.2H11c-2.1 0-3.7-1-4.8-2.9l-2.3-3.8a1.45 1.45 0 0 1 2.4-1.6l1.9 2.2Z" fill="#ffffff" stroke="#111114" stroke-width="1.2" stroke-linejoin="round"/><path d="M11.3 9.2v2.9M14.1 9.8v2.5M16.9 10.6v2" fill="none" stroke="#111114" stroke-width="0.95" stroke-linecap="round"/>',
  },
  text: {
    cx: 12, cy: 12,
    svg: '<path d="M9 4h6M9 20h6M12 4v16" fill="none" stroke="#ffffff" stroke-width="3.4" stroke-linecap="round"/><path d="M9 4h6M9 20h6M12 4v16" fill="none" stroke="#111114" stroke-width="1.6" stroke-linecap="round"/>',
  },
  grab: {
    cx: 12, cy: 11,
    svg: '<path d="M7.8 11.8V6.1a1.35 1.35 0 0 1 2.7 0v3.7h.3V4.9a1.35 1.35 0 0 1 2.7 0v4.9h.3V5.8a1.35 1.35 0 0 1 2.7 0v4.4h.3V7.6a1.35 1.35 0 0 1 2.6 0v6.6c0 3.5-2.3 6-5.8 6h-2.4c-2.1 0-3.7-1-4.8-2.8l-1.9-3.1a1.4 1.4 0 0 1 2.3-1.6l1 1.3Z" fill="#ffffff" stroke="#111114" stroke-width="1.15" stroke-linejoin="round"/><path d="M10.6 9.8v2.4M13.6 9.8v2.4M16.6 10.2v2.2" fill="none" stroke="#111114" stroke-width="0.9" stroke-linecap="round"/>',
  },
  grabbing: {
    cx: 12, cy: 12,
    svg: '<path d="M7.5 11.4V9.3a1.35 1.35 0 0 1 2.7 0v-.5a1.35 1.35 0 0 1 2.7 0v.2a1.35 1.35 0 0 1 2.7 0v.6a1.35 1.35 0 0 1 2.6 0v4.8c0 3.2-2.2 5.4-5.5 5.4h-2.4c-2.1 0-3.6-1-4.6-2.7l-1.3-2.3a1.35 1.35 0 0 1 2.3-1.4l.8 1Z" fill="#ffffff" stroke="#111114" stroke-width="1.15" stroke-linejoin="round"/><path d="M10.3 9.8v2.2M13 9.8v2.2M15.7 10.2v2" fill="none" stroke="#111114" stroke-width="0.9" stroke-linecap="round"/>',
  },
  'ew-resize': {
    cx: 12, cy: 12,
    svg: '<path d="M3 12l4-3.5V11h10V8.5L21 12l-4 3.5V13H7v2.5Z" fill="#111114" stroke="#ffffff" stroke-width="1.4" stroke-linejoin="round"/>',
  },
  'ns-resize': {
    cx: 12, cy: 12,
    svg: '<path d="M12 3l3.5 4H13v10h2.5L12 21l-3.5-4H11V7H8.5Z" fill="#111114" stroke="#ffffff" stroke-width="1.4" stroke-linejoin="round"/>',
  },
  'nwse-resize': {
    cx: 12, cy: 12,
    svg: '<g transform="rotate(45 12 12)"><path d="M3 12l4-3.5V11h10V8.5L21 12l-4 3.5V13H7v2.5Z" fill="#111114" stroke="#ffffff" stroke-width="1.4" stroke-linejoin="round"/></g>',
  },
  'nesw-resize': {
    cx: 12, cy: 12,
    svg: '<g transform="rotate(-45 12 12)"><path d="M3 12l4-3.5V11h10V8.5L21 12l-4 3.5V13H7v2.5Z" fill="#111114" stroke="#ffffff" stroke-width="1.4" stroke-linejoin="round"/></g>',
  },
  move: {
    cx: 12, cy: 12,
    svg: '<path d="M12 2.5l3 3.2h-2v4.3h4.3V8l3.2 3-3.2 3v-2H13v4.3h2L12 21.5l-3-3.2h2V14H6.7v2L3.5 13l3.2-3v2H11V5.7H9Z" fill="#111114" stroke="#ffffff" stroke-width="1.25" stroke-linejoin="round"/>',
  },
  crosshair: {
    cx: 12, cy: 12,
    svg: '<path d="M12 4v16M4 12h16" stroke="#ffffff" stroke-width="3.2" stroke-linecap="round"/><path d="M12 4v16M4 12h16" stroke="#111114" stroke-width="1.5" stroke-linecap="round"/>',
  },
  'not-allowed': {
    cx: 12, cy: 12,
    svg: '<circle cx="12" cy="12" r="7.5" fill="rgba(17,17,20,0.85)" stroke="#ffffff" stroke-width="1.7"/><path d="M7.2 7.2l9.6 9.6" stroke="#f87171" stroke-width="2" stroke-linecap="round"/>',
  },
};

export function createRemoteCursor(stage, pointerEl) {
  let activeShape = 'default';

  /** Draws the touch pointer for a cursor name (unknown names draw the default arrow). */
  function setTouchShape(shape) {
    if (!pointerEl) return;
    const key = TOUCH_POINTER_SHAPES[shape] ? shape : 'default';
    if (key === activeShape) return;
    activeShape = key;
    const spec = TOUCH_POINTER_SHAPES[key];
    const svg = pointerEl.querySelector('svg');
    if (!svg) return;
    pointerEl.style.setProperty('--cx', spec.cx + 'px');
    pointerEl.style.setProperty('--cy', spec.cy + 'px');
    svg.innerHTML = spec.svg;
  }

  /** Back to the default cursor, with the host cursor not embedded in the video. */
  function reset() {
    stage.classList.remove('host-cursor-embedded');
    stage.style.cursor = '';
    setTouchShape('default');
  }

  return { setTouchShape, reset };
}
