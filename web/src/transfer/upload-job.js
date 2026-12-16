// One upload job: the files of a single drop on their way to one destination.
import { t } from '../i18n/translate.js';
import { newTransferId } from './upload.js';

/** The transfer rate is sampled this often and smoothed with RATE_BLEND. */
const RATE_SAMPLE_MS = 250;
const RATE_BLEND = { kept: 0.7, latest: 0.3 };

// Wording per place: the badge of a queue row, the line of a finished row and the toast of
// a job that finished without ever showing in the queue.
const PLACES = new Map(Object.entries({
  folder: {
    badge: (job) => job.folderName,
    finished: (job) => t('files.inFolder', { name: job.folderName }),
    notice: (job, summary) => t('files.doneFolder', { name: job.folderName, summary }),
  },
  desktop: {
    badge: () => t('drop.desktop'),
    finished: () => t('files.onDesktop'),
    notice: (job, summary) => t('files.doneDesktop', { summary }),
  },
  clipboard: {
    badge: (job) => job.pasteInto?.app || t('drop.clipboard'),
    finished: () => t('files.onClipboard'),
    notice(job, summary) {
      const request = job.pasteInto;
      if (!request) return t('files.doneClipboard', { summary });
      return job.pasted
        ? t('files.donePasted', { name: request.app, summary })
        : t('files.donePasteManually', { shortcut: request.shortcut || 'Ctrl+V' });
    },
  },
  downloads: {
    badge: () => t('drop.downloads'),
    finished: () => t('files.inDownloads'),
    notice: (job, summary) => t('files.doneDownloads', { summary }),
  },
}));

export class UploadJob {
  /** 'running' | 'committing' | 'done' | 'error' | 'cancelled' */
  status = 'running';
  transferId = newTransferId();
  sentBytes = 0;
  filesDone = 0;
  filesFailed = 0;
  failure = '';
  /** Whether the job has a row in the queue panel. */
  listed = false;
  /** Whether the host pasted the files after a drop onto an app. */
  pasted = false;
  /** Smoothed bytes per second, and the seconds left at that rate (null while unknown). */
  rate = 0;
  secondsLeft = null;
  /** Requests under way, and the host paths of the uploaded clipboard entries. */
  requests = new Set();
  clipboardPaths = new Set();
  /** Timers that reveal a slow job in the queue and remove a finished row. */
  revealTimer = null;
  lingerTimer = null;
  #sampledAt = performance.now();
  #sampledBytes = 0;

  /**
   * `items` and `roots` come from gatherDroppedItems. `destination` is downloads | desktop |
   * clipboard | folder; a folder job has destPath and targetLabel, a job dropped onto an app
   * has pasteInto (see planDrop).
   */
  constructor(items, roots, destination, { destPath = '', targetLabel = '', pasteInto = null } = {}) {
    this.items = items;
    this.roots = roots;
    this.destination = destination;
    this.destPath = destPath;
    this.folderName = targetLabel;
    this.pasteInto = pasteInto;
    this.totalBytes = items.reduce((sum, item) => sum + item.size, 0);
  }

  get #place() {
    const named = this.destination !== 'folder' || this.folderName;
    return (named && PLACES.get(this.destination)) || PLACES.get('downloads');
  }

  get isRunning() {
    return this.status === 'running';
  }

  /** Running or handing its files to the host clipboard. */
  get isActive() {
    return this.isRunning || this.status === 'committing';
  }

  get isSettled() {
    return this.filesDone + this.filesFailed >= this.items.length;
  }

  /** Progress in percent: by bytes when the job has any, else by files. */
  get percent() {
    if (this.totalBytes > 0) return Math.min(100, Math.round((this.sentBytes / this.totalBytes) * 100));
    if (this.status === 'done' || this.status === 'committing') return 100;
    return Math.round((this.filesDone / Math.max(1, this.items.length)) * 100);
  }

  get badge() {
    return this.#place.badge(this);
  }

  get finishedLine() {
    return this.#place.finished(this);
  }

  /** Toast text for a job that finished without a queue row. */
  get notice() {
    const [only] = this.roots;
    const summary = this.roots.length === 1
      ? only.name + (only.isDir ? '/' : '')
      : t('files.count', { count: this.items.length });
    return this.#place.notice(this, summary);
  }

  /** Row title: the file name, or the folder / drop size with the files done so far. */
  get title() {
    const { roots, items } = this;
    const [only] = roots;
    const progress = { done: this.filesDone, total: items.length };
    if (roots.length === 1 && only.isDir) return t('files.folderStatus', { name: only.name, ...progress });
    if (roots.length === 1 && items.length === 1) return only.name;
    return t('files.batchStatus', { count: roots.length, ...progress });
  }

  /** Adds up the items' progress and refreshes the smoothed rate. */
  measure() {
    const sent = this.items.reduce((sum, item) => sum + item.sent, 0);
    this.sentBytes = Math.min(this.totalBytes, sent);
    const now = performance.now();
    const span = now - this.#sampledAt;
    if (span < RATE_SAMPLE_MS) return;
    const latest = (Math.max(0, this.sentBytes - this.#sampledBytes) * 1000) / span;
    this.rate = this.rate === 0 ? latest : this.rate * RATE_BLEND.kept + latest * RATE_BLEND.latest;
    this.#sampledAt = now;
    this.#sampledBytes = this.sentBytes;
    this.secondsLeft = this.rate > 0 ? Math.max(0, this.totalBytes - this.sentBytes) / this.rate : null;
  }

  stopTimers() {
    clearTimeout(this.revealTimer);
    clearTimeout(this.lingerTimer);
  }

  /** Marks the job cancelled, drops the items not yet started and aborts the rest. */
  abandon() {
    this.stopTimers();
    this.status = 'cancelled';
    for (const item of this.items) {
      if (item.state === 'pending') item.state = 'cancelled';
    }
    const running = [...this.requests];
    this.requests.clear();
    for (const request of running) {
      try {
        request.abort();
      } catch {}
    }
  }
}
