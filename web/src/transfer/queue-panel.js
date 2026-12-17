// The upload queue panel: one row per listed job with its progress, and a collapse toggle.
import { byId, make } from '../core/dom.js';
import { t } from '../i18n/translate.js';
import { formatByteSize, formatRate, formatRemaining } from './format.js';

const dotted = (parts) => parts.filter(Boolean).join(' · ');

// The two ends of a row's last line, by job status.
const STATUS_LINES = {
  running: progressLine,
  committing: progressLine,
  done: (job) => [job.finishedLine, formatByteSize(job.totalBytes)],
  cancelled: () => [t('files.cancelled'), ''],
  error: (job) => [job.failure || t('files.uploadFailed'), ''],
};

function progressLine(job) {
  const amount = job.totalBytes > 0
    ? `${formatByteSize(job.sentBytes)} / ${formatByteSize(job.totalBytes)}`
    : `${job.filesDone}/${job.items.length}`;
  return [`${job.percent}% · ${amount}`, dotted([formatRate(job.rate), formatRemaining(job.secondsLeft)])];
}

function closeButton(job, onCancel) {
  const button = make('button', '×', 'xfer-cancel');
  button.type = 'button';
  if (job.status === 'committing') {
    // The files are already on the host; nothing is left to cancel.
    button.disabled = button.hidden = true;
    return button;
  }
  button.setAttribute('aria-label', t(job.isRunning ? 'files.cancel' : 'notice.dismiss'));
  button.onclick = () => onCancel(job);
  return button;
}

function jobRow(job, onCancel) {
  const title = make('span', job.title, 'xfer-name');
  title.title = title.textContent;
  const head = make('div', null, 'xfer-job-top');
  head.append(make('span', job.badge, `xfer-dest dest-${job.destination}`), title, closeButton(job, onCancel));

  const fill = make('div', null, 'xfer-bar');
  fill.style.width = `${job.status === 'done' || job.status === 'committing' ? 100 : job.percent}%`;
  const track = make('div', null, 'xfer-track');
  track.append(fill);

  const [leading, trailing] = STATUS_LINES[job.status](job);
  const foot = make('div', null, 'xfer-meta');
  foot.append(make('span', leading), make('span', trailing, 'xfer-meta-end'));

  const row = make('div', null, `xfer-job is-${job.status}`);
  row.append(head, track, foot);
  return row;
}

export class QueuePanel {
  #panel = byId('upload-queue');
  #heading = byId('upload-queue-title');
  #list = byId('upload-queue-list');
  #folded = false;
  #framePending = false;
  #listedJobs;
  #onCancel;

  /** listedJobs() returns the jobs to show; onCancel(job) runs for a row's close button. */
  constructor(listedJobs, onCancel) {
    this.#listedJobs = listedJobs;
    this.#onCancel = onCancel;
    const toggle = byId('upload-queue-toggle');
    if (toggle) toggle.onclick = () => this.#fold(toggle, !this.#folded);
  }

  #fold(toggle, folded) {
    this.#folded = folded;
    this.#panel.classList.toggle('collapsed', folded);
    toggle.setAttribute('aria-expanded', String(!folded));
    toggle.setAttribute('aria-label', t(folded ? 'files.expand' : 'files.collapse'));
  }

  /** Redraws on the next animation frame; calls in between are merged. */
  invalidate = () => {
    if (this.#framePending) return;
    this.#framePending = true;
    requestAnimationFrame(() => {
      this.#framePending = false;
      this.#draw();
    });
  };

  #draw() {
    if (!this.#panel || !this.#list) return;
    const jobs = this.#listedJobs();
    this.#panel.hidden = jobs.length === 0;
    if (jobs.length === 0) {
      this.#list.textContent = '';
      return;
    }
    const active = jobs.filter((job) => job.isActive).length;
    this.#heading.textContent = active > 0 ? t('files.queueBusy', { active }) : t('files.queueIdle');
    this.#list.replaceChildren(...jobs.map((job) => jobRow(job, this.#onCancel)));
  }
}
