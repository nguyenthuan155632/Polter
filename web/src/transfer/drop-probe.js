// Asks the host, while files are dragged over the stage, what lies under the pointer.
//
// Queries are spaced out, and a known target is kept while the pointer stays near the place
// it was found. `found` is the latest target with the point it belongs to.
import { fetchDropTarget, parseDropTarget } from './drop-target.js';

const QUERY_SPACING_MS = 130;
const SHORTEST_WAIT_MS = 20;
/** A known target is kept while the pointer stays this close, for up to KEEP_FOR_MS. */
const KEEP_WITHIN_PX = 12;
const KEEP_FOR_MS = 1000;
const NOWHERE = -1e9;

export class TargetProbe {
  /** Latest target: the parsed answer plus `norm`, `clientX`, `clientY`, `display` and `shared`. */
  found = null;
  /** True while a query is under way. */
  busy = false;
  #drag;
  #locate;
  #displayId;
  #windowId;
  #report;
  #enabled;
  #queriedAt = 0;
  #queriedX = NOWHERE;
  #queriedY = NOWHERE;
  #timer = null;
  #abort = null;

  /**
   * `drag` is the shared drag state ({ depth, overZones, at }); locate(x, y) maps a client
   * point to a normalized stage point or null; displayId() names the shown display and
   * windowId() its shared window ('' for the whole display). report(target) runs for every
   * new target and report(null) when the pointer left the stage. enabled() is false while
   * the host cannot tell what lies at a point: nothing is asked then.
   */
  constructor({ drag, locate, displayId, windowId = () => '', report, enabled = () => true }) {
    this.#enabled = enabled;
    this.#drag = drag;
    this.#locate = locate;
    this.#displayId = displayId;
    this.#windowId = windowId;
    this.#report = report;
  }

  /** Called for every pointer position of the drag; queries now, later or not at all. */
  consider(clientX, clientY) {
    if (this.#drag.overZones || !this.#enabled()) return;
    const waited = performance.now() - this.#queriedAt;
    const travelled = (clientX - this.#queriedX) ** 2 + (clientY - this.#queriedY) ** 2;
    if (this.found && travelled < KEEP_WITHIN_PX ** 2 && waited < KEEP_FOR_MS) return;
    if (waited >= QUERY_SPACING_MS && !this.busy) {
      this.#cancelTimer();
      void this.#query(clientX, clientY);
      return;
    }
    this.#timer ??= setTimeout(() => {
      this.#timer = null;
      const { depth, overZones, at } = this.#drag;
      if (depth > 0 && !overZones && at) void this.#query(at.x, at.y);
    }, Math.max(SHORTEST_WAIT_MS, QUERY_SPACING_MS - waited));
  }

  /** Forgets the target and gives up the pending and the running query. */
  reset() {
    this.found = null;
    this.#queriedAt = 0;
    this.#queriedX = this.#queriedY = NOWHERE;
    this.#cancelTimer();
    try {
      this.#abort?.abort();
    } catch {}
    this.#abort = null;
    this.busy = false;
  }

  #cancelTimer() {
    clearTimeout(this.#timer);
    this.#timer = null;
  }

  async #query(clientX, clientY) {
    const drag = this.#drag;
    if (drag.depth === 0 || drag.overZones || this.busy) return;
    const norm = this.#locate(clientX, clientY);
    if (!norm) {
      this.found = null;
      this.#report(null);
      return;
    }
    this.#queriedAt = performance.now();
    this.#queriedX = clientX;
    this.#queriedY = clientY;
    this.busy = true;
    const abort = new AbortController();
    this.#abort = abort;
    const display = this.#displayId();
    const shared = this.#windowId();
    try {
      const answer = await fetchDropTarget(norm, display, abort.signal, shared);
      if (drag.depth === 0 || abort.signal.aborted) return;
      const target = parseDropTarget(answer);
      if (!target) return;
      this.found = { ...target, norm, clientX, clientY, display, shared };
      this.#report(this.found);
    } catch {
      // A failed or aborted query keeps the current target.
    } finally {
      if (this.#abort === abort) this.#abort = null;
      this.busy = false;
    }
  }
}
