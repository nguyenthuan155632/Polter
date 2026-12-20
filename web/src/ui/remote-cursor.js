// Mirrors the host's cursor shape: as the CSS cursor of the stage for mouse viewers and as
// the drawing of the synthetic touch pointer.

/** CSS cursor names the host may report; anything else falls back to the default cursor. */
export const HOST_CURSOR_NAMES = new Set(
  'default text pointer ew-resize ns-resize nwse-resize nesw-resize move wait progress crosshair not-allowed grab grabbing'.split(' '),
);

/** Cursor pictures a session keeps (the host assumes 32 of them are kept). */
const CURSOR_PICTURES_KEPT = 64;
const PICTURE_ID = /^[0-9a-f]{16}$/;
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;
/** Largest cursor picture browsers accept, in CSS pixels. */
const CURSOR_SIDE_LIMIT = 128;

/** Width and height of a base64 PNG from its header; `null` when it is not a PNG. */
export function pngSize(png) {
  try {
    const head = atob(png.slice(0, 32));
    if (head.length < 24 || !head.startsWith('\x89PNG')) return null;
    const word = (at) => ((head.charCodeAt(at) << 24) | (head.charCodeAt(at + 1) << 16)
      | (head.charCodeAt(at + 2) << 8) | head.charCodeAt(at + 3)) >>> 0;
    const width = word(16);
    const height = word(20);
    return width > 0 && height > 0 ? { width, height } : null;
  } catch {
    return null;
  }
}

/**
 * Size and hot spot in CSS pixels of a `width` x `height` cursor picture with hot spot `x`, `y`
 * drawn at `scale` picture pixels per host point: its size in host points, as the host shows it,
 * whatever the video's own scale on this page (the CSS-named cursors are the browser's own
 * cursors in the same way). At most 128 square, with the hot spot inside.
 */
export function cursorSize(width, height, x, y, scale) {
  const factor = Math.min(1 / scale, CURSOR_SIDE_LIMIT / width, CURSOR_SIDE_LIMIT / height);
  const w = Math.max(1, Math.round(width * factor));
  const h = Math.max(1, Math.round(height * factor));
  return {
    width: w,
    height: h,
    x: Math.min(w - 1, Math.round(x * factor)),
    y: Math.min(h - 1, Math.round(y * factor)),
  };
}

/**
 * The picture at `src` redrawn `width` x `height` as a PNG data URL, `null` when it cannot be.
 * CSS draws a `cursor: url()` picture one CSS pixel per picture pixel. Rather than lean on
 * `image-set()` in `cursor`, whose support and hot spot units are not the same in every engine
 * (Android WebView and older WebKit included), a scaled picture is drawn again at its size in
 * CSS pixels, which needs nothing beyond plain `url()` cursors.
 */
function redrawPicture(src, width, height) {
  return new Promise((resolve) => {
    const image = new Image();
    image.onload = () => {
      try {
        const canvas = document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext('2d');
        context.imageSmoothingQuality = 'high';
        context.drawImage(image, 0, 0, width, height);
        resolve(canvas.toDataURL('image/png'));
      } catch {
        resolve(null);
      }
    };
    image.onerror = () => resolve(null);
    image.src = src;
  });
}

/**
 * The host's cursor pictures of one session, by content id: the host sends a picture once with
 * its hot spot and scale (picture pixels per host point; the id differs per scale) and later
 * names it by id only. `css(message)` resolves to the CSS cursor for a `cursor-image` message,
 * `null` when it is malformed or names a picture not kept here. A picture drawn at a scale other
 * than 1, or larger than browsers accept, is redrawn by `redraw(src, width, height)`.
 */
export function createCursorPictures(limit = CURSOR_PICTURES_KEPT, redraw = redrawPicture) {
  const kept = new Map();
  const cursorOf = async (png, x, y, scale) => {
    const src = `data:image/png;base64,${png}`;
    const size = pngSize(png);
    const target = size && cursorSize(size.width, size.height, x, y, scale);
    if (!target || (target.width === size.width && target.height === size.height)) {
      return `url("${src}") ${x} ${y}, default`;
    }
    const drawn = await redraw(src, target.width, target.height);
    // Without a redrawn picture the host's picture at its own size is still the right shape.
    if (typeof drawn !== 'string' || !drawn.startsWith('data:image/png;base64,')) {
      return `url("${src}") ${x} ${y}, default`;
    }
    return `url("${drawn}") ${target.x} ${target.y}, default`;
  };
  return {
    async css({ id, png, x, y, scale = 1 }) {
      if (typeof id !== 'string' || !PICTURE_ID.test(id)) return null;
      if (png !== undefined) {
        const valid = typeof png === 'string' && BASE64.test(png)
          && Number.isInteger(x) && Number.isInteger(y) && x >= 0 && y >= 0 && x < 1024 && y < 1024
          && typeof scale === 'number' && Number.isFinite(scale) && scale >= 0.25 && scale <= 8;
        if (!valid) return null;
        kept.delete(id);
        kept.set(id, cursorOf(png, x, y, scale));
        while (kept.size > limit) kept.delete(kept.keys().next().value);
      }
      const css = kept.get(id);
      if (css === undefined) return null;
      // Most recently used last, so the oldest goes first.
      kept.delete(id);
      kept.set(id, css);
      return css;
    },
  };
}

const INK = '#111114';
/** The touch pointer's own colour, picked to stand out on any picture. */
const TINT = '#1fdc68';
const PAPER = '#ffffff';

// A closed outline: a filled path with a contrasting border.
const outline = (d, fill, border, width) =>
  `<path d="${d}" fill="${fill}" stroke="${border}" stroke-width="${width}" stroke-linejoin="round"/>`;
// Open strokes with round ends, drawn inside a hand (`unfilled`) or as a symbol of their own.
const strokes = (d, colour, width, unfilled = true) =>
  `<path d="${d}"${unfilled ? ' fill="none"' : ''} stroke="${colour}" stroke-width="${width}" stroke-linecap="round"/>`;
// A symbol made of lines: drawn wide in white, then narrow in the tint on top.
const haloed = (d, wide, narrow, unfilled) => strokes(d, PAPER, wide, unfilled) + strokes(d, TINT, narrow, unfilled);
const turned = (degrees, drawing) => `<g transform="rotate(${degrees} 12 12)">${drawing}</g>`;

const arrow = outline('M4 2.5L4 19.2L8.4 14.9L11.6 21.4L14.2 20.1L11 13.7L17.2 13.7Z', TINT, PAPER, 1.65);
const sideways = outline('M3 12l4-3.5V11h10V8.5L21 12l-4 3.5V13H7v2.5Z', TINT, PAPER, 1.4);
const upDown = outline('M12 3l3.5 4H13v10h2.5L12 21l-3.5-4H11V7H8.5Z', TINT, PAPER, 1.4);
const fourWay = outline(
  'M12 2.5l3 3.2h-2v4.3h4.3V8l3.2 3-3.2 3v-2H13v4.3h2L12 21.5l-3-3.2h2V14H6.7v2L3.5 13l3.2-3v2H11V5.7H9Z',
  TINT, PAPER, 1.25,
);
// Hands: a white glove with the finger gaps drawn in.
const hand = (glove, gloveWidth, gaps, gapWidth) => outline(glove, PAPER, INK, gloveWidth) + strokes(gaps, INK, gapWidth);
const pointingHand = hand(
  'M8.2 11.2V3.3a1.45 1.45 0 0 1 2.9 0v5.1h.6a1.35 1.35 0 0 1 2.4.7h.5a1.35 1.35 0 0 1 2.3.8h.3a1.35 1.35 0 0 1 2.3 1v3.7c0 3.7-2.4 6.2-5.9 6.2H11c-2.1 0-3.7-1-4.8-2.9l-2.3-3.8a1.45 1.45 0 0 1 2.4-1.6l1.9 2.2Z',
  1.2, 'M11.3 9.2v2.9M14.1 9.8v2.5M16.9 10.6v2', 0.95,
);
const openHand = hand(
  'M7.8 11.8V6.1a1.35 1.35 0 0 1 2.7 0v3.7h.3V4.9a1.35 1.35 0 0 1 2.7 0v4.9h.3V5.8a1.35 1.35 0 0 1 2.7 0v4.4h.3V7.6a1.35 1.35 0 0 1 2.6 0v6.6c0 3.5-2.3 6-5.8 6h-2.4c-2.1 0-3.7-1-4.8-2.8l-1.9-3.1a1.4 1.4 0 0 1 2.3-1.6l1 1.3Z',
  1.15, 'M10.6 9.8v2.4M13.6 9.8v2.4M16.6 10.2v2.2', 0.9,
);
const closedHand = hand(
  'M7.5 11.4V9.3a1.35 1.35 0 0 1 2.7 0v-.5a1.35 1.35 0 0 1 2.7 0v.2a1.35 1.35 0 0 1 2.7 0v.6a1.35 1.35 0 0 1 2.6 0v4.8c0 3.2-2.2 5.4-5.5 5.4h-2.4c-2.1 0-3.6-1-4.6-2.7l-1.3-2.3a1.35 1.35 0 0 1 2.3-1.4l.8 1Z',
  1.15, 'M10.3 9.8v2.2M13 9.8v2.2M15.7 10.2v2', 0.9,
);
const noEntry =
  `<circle cx="12" cy="12" r="7.5" fill="rgba(17,17,20,0.85)" stroke="${PAPER}" stroke-width="1.7"/>` +
  strokes('M7.2 7.2l9.6 9.6', '#f87171', 2, false);

const CENTRE = [12, 12];
const drawing = (svg, [cx, cy] = CENTRE) => ({ cx, cy, svg });

/** Touch pointer drawings (24x24 SVG content) and their hot spots, by cursor name. */
const TOUCH_POINTER_SHAPES = {
  default: drawing(arrow, [3.8, 2.3]),
  pointer: drawing(pointingHand, [9.2, 2.2]),
  text: drawing(haloed('M9 4h6M9 20h6M12 4v16', 3.4, 1.6, true)),
  grab: drawing(openHand, [12, 11]),
  grabbing: drawing(closedHand),
  'ew-resize': drawing(sideways),
  'ns-resize': drawing(upDown),
  'nwse-resize': drawing(turned(45, sideways)),
  'nesw-resize': drawing(turned(-45, sideways)),
  move: drawing(fourWay),
  crosshair: drawing(haloed('M12 4v16M4 12h16', 3.2, 1.5, false)),
  'not-allowed': drawing(noEntry),
};

export class RemoteCursor {
  #stage;
  #pointer;
  #drawn = 'default';

  constructor(stage, pointerEl) {
    this.#stage = stage;
    this.#pointer = pointerEl;
  }

  /** Draws the touch pointer for a cursor name (unknown names draw the default arrow). */
  setTouchShape = (name) => {
    if (!this.#pointer) return;
    const known = Object.hasOwn(TOUCH_POINTER_SHAPES, name) ? name : 'default';
    if (known === this.#drawn) return;
    this.#drawn = known;
    const canvas = this.#pointer.querySelector('svg');
    if (!canvas) return;
    const { cx, cy, svg } = TOUCH_POINTER_SHAPES[known];
    this.#pointer.style.setProperty('--cx', `${cx}px`);
    this.#pointer.style.setProperty('--cy', `${cy}px`);
    canvas.innerHTML = svg;
  };

  /** Back to the default cursor, with the host cursor not embedded in the video. */
  reset = () => {
    this.#stage.classList.remove('cursor-in-video');
    this.#stage.style.cursor = '';
    this.setTouchShape('default');
  };
}
