// The upload queue: runs the jobs created by file drops, a few files at a time.
import { QueuePanel } from './queue-panel.js';
import { sendEntry, storedPath } from './upload.js';
import { UploadJob } from './upload-job.js';

const PARALLEL_UPLOADS = 2;
/** A job below both limits stays out of the panel unless it runs longer than REVEAL_AFTER_MS. */
const QUIET_JOB_BYTES = 10 * 1024 * 1024;
const QUIET_JOB_FILES = 5;
const REVEAL_AFTER_MS = 500;
/** A finished row stays this long; a job that never showed gets a toast this long instead. */
const FINISHED_ROW_MS = 4000;
const FINISHED_TOAST_MS = 2500;

/**
 * Returns enqueue(items, roots, destination, options) with the options of UploadJob.
 * Clipboard jobs end with putOnClipboard(paths, pasteInto), which resolves to whether the
 * host pasted the files.
 */
export function createUploadQueue(showToast, putOnClipboard) {
  const jobs = [];
  let slotsTaken = 0;
  const panel = new QueuePanel(() => jobs.filter((job) => job.listed), cancel);

  const touch = (job) => {
    if (job.listed) panel.invalidate();
  };

  function forget(job) {
    job.stopTimers();
    const at = jobs.indexOf(job);
    if (at >= 0) jobs.splice(at, 1);
    panel.invalidate();
  }

  // The close button of a row: stops a running job, removes a finished one.
  function cancel(job) {
    if (job.status === 'committing') return;
    if (!job.isRunning) {
      forget(job);
      return;
    }
    job.abandon();
    panel.invalidate();
    fillSlots();
  }

  // The smallest waiting file of all running jobs goes first, so that small files are not
  // stuck behind large ones; among equals the earliest wins.
  function nextWaiting() {
    let pick = null;
    for (const job of jobs) {
      if (!job.isRunning) continue;
      for (const item of job.items) {
        if (item.state === 'pending' && (!pick || item.size < pick.item.size)) pick = { job, item };
      }
    }
    return pick;
  }

  function fillSlots() {
    while (slotsTaken < PARALLEL_UPLOADS) {
      const next = nextWaiting();
      if (!next) return;
      slotsTaken += 1;
      void upload(next.job, next.item);
    }
  }

  async function upload(job, item) {
    item.state = 'uploading';
    let request = null;
    try {
      const stored = await sendEntry({
        file: item.file,
        isDir: Boolean(item.isDir),
        name: item.name,
        relPath: item.relPath,
        destination: job.destination,
        destPath: job.destPath,
        transferId: job.transferId,
        onRegister(xhr) {
          request = xhr;
          job.requests.add(xhr);
        },
        onProgress(loaded) {
          if (!job.isRunning) return;
          item.sent = item.size > 0 ? Math.min(item.size, loaded) : loaded;
          job.measure();
          touch(job);
        },
      });
      if (job.isRunning) recordStored(job, item, stored);
    } catch (error) {
      if (!error?.aborted && job.isRunning) recordFailure(job, item, error);
    } finally {
      if (request) job.requests.delete(request);
      slotsTaken = Math.max(0, slotsTaken - 1);
      if (job.isRunning && job.isSettled) void conclude(job);
      fillSlots();
    }
  }

  function recordStored(job, item, stored) {
    item.state = 'done';
    item.sent = item.size;
    job.filesDone += 1;
    if (job.destination === 'clipboard') {
      // A dropped folder goes to the clipboard as one entry: its top-level directory.
      job.clipboardPaths.add(
        item.inFolder ? `${job.transferId}/${item.root}` : storedPath(stored, job.transferId, item.file.name),
      );
    }
    job.measure();
    touch(job);
  }

  function recordFailure(job, item, error) {
    item.state = 'error';
    job.filesFailed += 1;
    job.failure ||= error.message;
    job.measure();
    touch(job);
  }

  // Hands the uploaded files of a clipboard job to the host clipboard.
  async function commit(job) {
    job.status = 'committing';
    touch(job);
    try {
      job.pasted = await putOnClipboard([...job.clipboardPaths], job.pasteInto);
    } catch (error) {
      job.filesFailed += 1;
      job.failure = error.message;
    }
  }

  // Runs once every item of a running job has ended.
  async function conclude(job) {
    if (!job.isRunning) return;
    clearTimeout(job.revealTimer);
    if (job.destination === 'clipboard' && job.filesFailed === 0 && job.clipboardPaths.size > 0) {
      await commit(job);
    }
    if (!job.isActive) return;

    if (job.filesFailed > 0) {
      job.status = 'error';
      job.listed = true;
      panel.invalidate();
      return;
    }
    job.status = 'done';
    job.sentBytes = job.totalBytes;
    job.secondsLeft = 0;
    if (job.listed) {
      panel.invalidate();
      job.lingerTimer = setTimeout(() => forget(job), FINISHED_ROW_MS);
    } else {
      forget(job);
      showToast(job.notice, { autoHideMs: FINISHED_TOAST_MS });
    }
  }

  return function enqueue(items, roots, destination, options) {
    const job = new UploadJob(items, roots, destination, options);
    jobs.push(job);
    job.listed = job.totalBytes >= QUIET_JOB_BYTES || items.length >= QUIET_JOB_FILES;
    if (job.listed) {
      panel.invalidate();
    } else {
      job.revealTimer = setTimeout(() => {
        if (!job.isRunning) return;
        job.listed = true;
        panel.invalidate();
      }, REVEAL_AFTER_MS);
    }
    fillSlots();
  };
}
