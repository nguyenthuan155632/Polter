// Upload jobs created by file drops: scheduling, progress and the upload queue panel.
import { byId } from '../core/dom.js';
import { t } from '../i18n/translate.js';
import { formatByteSize, formatRate, formatRemaining } from './format.js';
import { newTransferId, uploadEntry } from './upload.js';

const MAX_PARALLEL_UPLOADS = 2;
/** Files below this size are uploaded before larger ones. */
const SMALL_FILE_BYTES = 5 * 1024 * 1024;
/** Jobs below both limits only get a toast when done, unless they run longer than SHOW_QUEUE_AFTER_MS. */
const SMALL_JOB_MAX_BYTES = 10 * 1024 * 1024;
const SMALL_JOB_MAX_FILES = 5;
const SHOW_QUEUE_AFTER_MS = 500;
const DONE_ROW_LINGER_MS = 4000;

/**
 * Returns enqueue(items, topLevelNames, destination, { destPath, targetLabel, autoPaste }).
 * Clipboard jobs end with commitDroppedFiles(paths, autoPaste), which resolves to whether the
 * host pasted the files.
 */
export function createUploadQueue(showToast, commitDroppedFiles) {
  const jobs = [];
  let lastJobId = 0;
  let runningUploads = 0;
  let collapsed = false;
  let renderPending = false;

  const queuePanel = byId('upload-queue');
  const queueTitle = byId('upload-queue-title');
  const queueList = byId('upload-queue-list');
  const queueToggle = byId('upload-queue-toggle');

  if (queueToggle) {
    queueToggle.onclick = () => {
      collapsed = !collapsed;
      queuePanel.classList.toggle('collapsed', collapsed);
      queueToggle.setAttribute('aria-expanded', String(!collapsed));
      queueToggle.setAttribute('aria-label', collapsed ? t('transfer.expand') : t('transfer.collapse'));
    };
  }

  function destinationBadge(job) {
    if (job.destination === 'folder' && job.targetLabel) return job.targetLabel;
    if (job.destination === 'desktop') return t('drop.desktop.title');
    if (job.destination === 'clipboard') return job.autoPaste?.appLabel || t('drop.clipboard.title');
    return t('drop.downloads.title');
  }

  function destinationDone(job) {
    if (job.destination === 'folder' && job.targetLabel) return t('transfer.savedToFolder', { name: job.targetLabel });
    if (job.destination === 'desktop') return t('transfer.savedToDesktop');
    if (job.destination === 'clipboard') return t('transfer.copiedToClipboard');
    return t('transfer.savedToDownloads');
  }

  function jobSummary(job) {
    const roots = job.topLevelNames;
    if (roots.length === 1) {
      return roots[0].isDir ? `${roots[0].name}/` : roots[0].name;
    }
    return t('transfer.fileCount', { count: job.items.length });
  }

  function jobTitle(job) {
    const roots = job.topLevelNames;
    if (roots.length === 1 && !roots[0].isDir && job.items.length === 1) {
      return roots[0].name;
    }
    if (roots.length === 1 && roots[0].isDir) {
      return t('transfer.folderProgress', {
        name: roots[0].name,
        done: job.completedFiles,
        total: job.items.length,
      });
    }
    return t('transfer.multiProgress', {
      count: roots.length,
      done: job.completedFiles,
      total: job.items.length,
    });
  }

  function doneToastText(job) {
    const summary = jobSummary(job);
    if (job.destination === 'folder' && job.targetLabel) {
      return t('transfer.toastSavedFolder', { name: job.targetLabel, summary });
    }
    if (job.destination === 'desktop') return t('transfer.toastSavedDesktop', { summary });
    if (job.destination === 'clipboard') {
      if (job.autoPaste) {
        if (job.pasted) return t('transfer.toastPastedInto', { name: job.autoPaste.appLabel, summary });
        return t('transfer.toastPasteManual', { shortcut: job.autoPaste.pasteShortcut || 'Ctrl+V' });
      }
      return t('transfer.toastCopiedClipboard', { summary });
    }
    return t('transfer.toastSavedDownloads', { summary });
  }

  function removeJob(job) {
    clearTimeout(job.queueTimer);
    clearTimeout(job.dismissTimer);
    const index = jobs.indexOf(job);
    if (index !== -1) jobs.splice(index, 1);
    requestRender();
  }

  function cancelJob(job) {
    if (job.status === 'committing') return;
    if (job.status !== 'queued' && job.status !== 'running') {
      removeJob(job);
      return;
    }
    clearTimeout(job.queueTimer);
    clearTimeout(job.dismissTimer);
    job.status = 'cancelled';
    for (const item of job.items) {
      if (item.status === 'pending') item.status = 'cancelled';
    }
    for (const xhr of Array.from(job.xhrs)) {
      try {
        xhr.abort();
      } catch {}
    }
    job.xhrs.clear();
    requestRender();
    startUploads();
  }

  function requestRender() {
    if (renderPending) return;
    renderPending = true;
    requestAnimationFrame(() => {
      renderPending = false;
      render();
    });
  }

  function jobPercent(job) {
    if (job.totalBytes > 0) return Math.min(100, Math.round((job.uploadedBytes / job.totalBytes) * 100));
    if (job.status === 'done' || job.status === 'committing') return 100;
    return Math.round((job.completedFiles / Math.max(1, job.items.length)) * 100);
  }

  function renderRow(job) {
    const row = document.createElement('div');
    row.className = `queue-row job-${job.status}`;

    const top = document.createElement('div');
    top.className = 'queue-row-top';

    const badge = document.createElement('span');
    badge.className = `queue-badge to-${job.destination}`;
    badge.textContent = destinationBadge(job);

    const title = document.createElement('span');
    title.className = 'queue-title';
    title.textContent = jobTitle(job);
    title.title = title.textContent;

    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.className = 'queue-cancel';
    cancel.textContent = '×';
    if (job.status === 'committing') {
      cancel.disabled = true;
      cancel.hidden = true;
    } else {
      cancel.setAttribute('aria-label', job.status === 'running' ? t('transfer.cancel') : t('toast.dismiss'));
      cancel.onclick = () => cancelJob(job);
    }

    top.append(badge, title, cancel);

    const percent = jobPercent(job);

    const track = document.createElement('div');
    track.className = 'queue-track';
    const fill = document.createElement('div');
    fill.className = 'queue-fill';
    fill.style.width = `${job.status === 'done' || job.status === 'committing' ? 100 : percent}%`;
    track.append(fill);

    const meta = document.createElement('div');
    meta.className = 'queue-meta';
    const metaStart = document.createElement('span');
    const metaEnd = document.createElement('span');
    metaEnd.className = 'queue-meta-end';

    if (job.status === 'running' || job.status === 'committing') {
      const amount = job.totalBytes > 0
        ? `${formatByteSize(job.uploadedBytes)} / ${formatByteSize(job.totalBytes)}`
        : `${job.completedFiles}/${job.items.length}`;
      metaStart.textContent = `${percent}% · ${amount}`;
      const parts = [];
      const rate = formatRate(job.speedBps);
      const remaining = formatRemaining(job.etaSec);
      if (rate) parts.push(rate);
      if (remaining) parts.push(remaining);
      metaEnd.textContent = parts.join(' · ');
    } else if (job.status === 'done') {
      metaStart.textContent = destinationDone(job);
      metaEnd.textContent = formatByteSize(job.totalBytes);
    } else if (job.status === 'cancelled') {
      metaStart.textContent = t('transfer.cancelled');
    } else {
      metaStart.textContent = job.errorMessage || t('transfer.uploadFailed');
    }

    meta.append(metaStart, metaEnd);
    row.append(top, track, meta);
    return row;
  }

  function render() {
    if (!queuePanel || !queueList) return;
    const shown = jobs.filter((job) => job.showInQueue);
    if (shown.length === 0) {
      queuePanel.hidden = true;
      queueList.textContent = '';
      return;
    }
    queuePanel.hidden = false;
    const activeCount = shown.filter((job) => job.status === 'running' || job.status === 'committing').length;
    queueTitle.textContent = activeCount > 0
      ? t('transfer.queueTitle', { active: activeCount })
      : t('transfer.queueDone');

    const rows = document.createDocumentFragment();
    for (const job of shown) rows.append(renderRow(job));
    queueList.replaceChildren(rows);
  }

  // Sums item progress and updates an exponentially smoothed rate every 250 ms.
  function updateProgress(job) {
    let uploaded = 0;
    for (const item of job.items) uploaded += item.uploadedBytes;
    job.uploadedBytes = Math.min(job.totalBytes, uploaded);

    const now = performance.now();
    const elapsedMs = now - job.lastSampleAt;
    if (elapsedMs >= 250) {
      const delta = Math.max(0, job.uploadedBytes - job.lastSampleBytes);
      const instantRate = (delta * 1000) / elapsedMs;
      job.speedBps = job.speedBps === 0 ? instantRate : (job.speedBps * 0.7 + instantRate * 0.3);
      job.lastSampleAt = now;
      job.lastSampleBytes = job.uploadedBytes;
      const remaining = Math.max(0, job.totalBytes - job.uploadedBytes);
      job.etaSec = job.speedBps > 0 ? remaining / job.speedBps : null;
    }
    if (job.showInQueue) requestRender();
  }

  async function finishJob(job) {
    if (job.status !== 'running') return;
    clearTimeout(job.queueTimer);

    if (job.destination === 'clipboard' && job.failedFiles === 0 && job.clipboardPaths.size > 0) {
      job.status = 'committing';
      if (job.showInQueue) requestRender();
      try {
        job.pasted = await commitDroppedFiles(Array.from(job.clipboardPaths), job.autoPaste);
      } catch (error) {
        job.failedFiles++;
        job.errorMessage = error.message;
      }
    }

    if (job.status !== 'running' && job.status !== 'committing') return;

    if (job.failedFiles > 0) {
      job.status = 'error';
      job.showInQueue = true;
      requestRender();
      return;
    }

    job.status = 'done';
    job.uploadedBytes = job.totalBytes;
    job.etaSec = 0;

    if (!job.showInQueue) {
      removeJob(job);
      showToast(doneToastText(job), { autoHideMs: 2500 });
    } else {
      requestRender();
      job.dismissTimer = setTimeout(() => removeJob(job), DONE_ROW_LINGER_MS);
    }
  }

  // Next pending item across running jobs: small files first, then the smallest.
  function nextPendingItem() {
    let best = null;
    for (const job of jobs) {
      if (job.status !== 'running') continue;
      for (const item of job.items) {
        if (item.status !== 'pending') continue;
        if (!best) {
          best = { job, item };
          continue;
        }
        const itemSmall = item.size < SMALL_FILE_BYTES;
        const bestSmall = best.item.size < SMALL_FILE_BYTES;
        if (itemSmall !== bestSmall) {
          if (itemSmall) best = { job, item };
          continue;
        }
        if (item.size < best.item.size) {
          best = { job, item };
        }
      }
    }
    return best;
  }

  function startUploads() {
    while (runningUploads < MAX_PARALLEL_UPLOADS) {
      const next = nextPendingItem();
      if (!next) break;
      const { job, item } = next;
      item.status = 'uploading';
      runningUploads++;

      let request = null;
      uploadEntry({
        file: item.file,
        isDir: Boolean(item.isDir),
        name: item.name,
        relPath: item.relPath,
        destination: job.destination,
        destPath: job.destPath,
        transferId: job.transferId,
        onRegister: (xhr) => {
          request = xhr;
          job.xhrs.add(xhr);
        },
        onProgress: (loaded) => {
          if (job.status !== 'running') return;
          item.uploadedBytes = item.size > 0 ? Math.min(item.size, loaded) : loaded;
          updateProgress(job);
        },
      })
        .then((stored) => {
          if (job.status !== 'running') return;
          item.status = 'done';
          item.uploadedBytes = item.size;
          job.completedFiles++;
          if (job.destination === 'clipboard') {
            // A dropped folder goes to the clipboard as one entry: its top-level directory.
            if (item.isTopDir) {
              job.clipboardPaths.add(`${job.transferId}/${item.topLevel}`);
            } else {
              job.clipboardPaths.add(stored?.path || `${job.transferId}/${stored?.name || item.file.name}`);
            }
          }
          updateProgress(job);
        })
        .catch((error) => {
          if (error?.aborted || job.status !== 'running') return;
          item.status = 'error';
          job.failedFiles++;
          if (!job.errorMessage) job.errorMessage = error.message;
          updateProgress(job);
        })
        .finally(() => {
          if (request) job.xhrs.delete(request);
          runningUploads = Math.max(0, runningUploads - 1);
          if (job.status === 'running' && job.completedFiles + job.failedFiles >= job.items.length) {
            void finishJob(job);
          }
          startUploads();
        });
    }
  }

  return function enqueue(items, topLevelNames, destination, { destPath = '', targetLabel = '', autoPaste = null } = {}) {
    const totalBytes = items.reduce((sum, item) => sum + item.size, 0);
    const now = performance.now();
    const showNow = totalBytes >= SMALL_JOB_MAX_BYTES || items.length >= SMALL_JOB_MAX_FILES;

    const job = {
      id: ++lastJobId,
      transferId: newTransferId(),
      destination,
      destPath,
      targetLabel,
      autoPaste,
      pasted: false,
      items,
      topLevelNames,
      totalBytes,
      uploadedBytes: 0,
      completedFiles: 0,
      failedFiles: 0,
      status: 'running',
      errorMessage: '',
      startedAt: now,
      lastSampleAt: now,
      lastSampleBytes: 0,
      speedBps: 0,
      etaSec: null,
      xhrs: new Set(),
      clipboardPaths: new Set(),
      showInQueue: showNow,
      queueTimer: null,
      dismissTimer: null,
    };

    jobs.push(job);
    if (showNow) {
      requestRender();
    } else {
      job.queueTimer = setTimeout(() => {
        if (job.status === 'running') {
          job.showInQueue = true;
          requestRender();
        }
      }, SHOW_QUEUE_AFTER_MS);
    }
    startUploads();
  };
}
