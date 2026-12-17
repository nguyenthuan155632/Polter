// Small previews of the host's windows for the window switcher: asked for only while their
// card is in sight, two at a time, front window first, once per opening, and all dropped (the
// requests cancelled, the pictures' object URLs released) when the switcher closes.
import { hostImage } from '../../core/http.js';

/** Requests under way at most. */
export const THUMBNAIL_PARALLEL = 2;
/** The widths the host draws previews at, in pixels. */
export const THUMBNAIL_MIN_WIDTH = 120;
export const THUMBNAIL_MAX_WIDTH = 640;

/** The width to ask for a preview drawn `cssWidth` wide on a screen of `density`. */
export function thumbnailWidth(cssWidth, density = 1) {
  const pixels = Math.round((Number(cssWidth) || 0) * Math.max(1, Number(density) || 1));
  return Math.min(THUMBNAIL_MAX_WIDTH, Math.max(THUMBNAIL_MIN_WIDTH, pixels));
}

export const thumbnailPath = (windowId, width) =>
  `/api/windows/${encodeURIComponent(windowId)}/thumbnail?width=${width}`;

export class ThumbnailLoader {
  #fetchImage;
  #createUrl;
  #revokeUrl;
  #parallel;
  /** Previews asked for and not started: { rank, path, show, fail }, lowest rank first. */
  #waiting = [];
  #asked = new Set();
  #running = new Set();
  #urls = [];
  #closed = false;

  /**
   * `fetchImage(path, signal)` resolves to a Blob; `createUrl` and `revokeUrl` stand for
   * URL.createObjectURL and URL.revokeObjectURL.
   */
  constructor({
    fetchImage = hostImage,
    createUrl = (blob) => URL.createObjectURL(blob),
    revokeUrl = (url) => URL.revokeObjectURL(url),
    parallel = THUMBNAIL_PARALLEL,
  } = {}) {
    this.#fetchImage = fetchImage;
    this.#createUrl = createUrl;
    this.#revokeUrl = revokeUrl;
    this.#parallel = parallel;
  }

  /** Requests under way now. */
  get running() {
    return this.#running.size;
  }

  /**
   * Asks for the preview at `path` once: `show(url)` gets the picture, `fail(error)` runs when
   * there is none (404: window gone, 503: not possible now, or no connection). `rank` orders
   * the waiting requests: the front window is 0.
   */
  want(rank, path, show, fail = () => {}) {
    if (this.#closed || this.#asked.has(path)) return;
    this.#asked.add(path);
    const at = this.#waiting.findIndex((item) => item.rank > rank);
    const item = { rank, path, show, fail };
    if (at < 0) this.#waiting.push(item);
    else this.#waiting.splice(at, 0, item);
    this.#pump();
  }

  #pump() {
    while (!this.#closed && this.#running.size < this.#parallel && this.#waiting.length) {
      this.#start(this.#waiting.shift());
    }
  }

  async #start({ path, show, fail }) {
    const control = new AbortController();
    this.#running.add(control);
    try {
      const blob = await this.#fetchImage(path, control.signal);
      if (this.#closed) return;
      const url = this.#createUrl(blob);
      this.#urls.push(url);
      show(url);
    } catch (error) {
      if (!this.#closed) fail(error);
    } finally {
      this.#running.delete(control);
      this.#pump();
    }
  }

  /** Cancels what is waiting or under way and releases every picture handed out. */
  close() {
    if (this.#closed) return;
    this.#closed = true;
    this.#waiting = [];
    for (const control of this.#running) control.abort();
    this.#running.clear();
    for (const url of this.#urls) this.#revokeUrl(url);
    this.#urls = [];
  }
}
