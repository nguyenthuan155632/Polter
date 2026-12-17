// The size of the stage with the on-screen keyboard closed, at each width the stage has had.
//
// A shared window is sized for this room, whatever the keyboard does: some keyboards cover the
// page (the stage keeps its size) and others shrink it (the stage loses the keyboard's height).
// Measured while the page is whole, the stage is the room; while a keyboard shrinks it, the
// room is the tallest stage seen at that width. A width first seen shrunk (the phone turned
// while typing) has no such measure yet: if it is the last whole room turned on its side, that
// room's width stands in for the height, until the keyboard closes and the stage is measured.

/** A width within this share of the last closed height counts as that room turned on its side. */
const TURNED_SLACK = 0.25;

export class ClosedRoom {
  /** Closed height by whole stage width. */
  #heights = new Map();
  /** The last room measured with the keyboard closed. */
  #last = null;

  /**
   * Takes in a stage measurement (`box`, `shrunk` by a keyboard or whole) and answers the
   * closed room at that width: { width, height }.
   */
  note(box, shrunk) {
    const width = Math.round(box.width);
    if (!shrunk) {
      this.#heights.set(width, box.height);
      this.#last = { width: box.width, height: box.height };
      return { width: box.width, height: box.height };
    }
    let height = this.#heights.get(width);
    if (height === undefined) {
      const last = this.#last;
      const turned = last && Math.abs(box.width - last.height) <= last.height * TURNED_SLACK;
      height = turned ? Math.max(box.height, last.width) : box.height;
    } else {
      height = Math.max(height, box.height);
    }
    this.#heights.set(width, height);
    return { width: box.width, height };
  }
}
