//! Developer frame traces: timestamps and counters written as CSV, batched on a writer queue.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};

/// Rows buffered before a batch is handed to the writer queue.
const BATCH_ROWS: usize = 64;

struct Pending {
    text: String,
    count: usize,
}

/// CSV trace file fed with one row per event.
pub struct FrameJournal {
    writer: DispatchRetained<DispatchQueue>,
    file: Arc<Mutex<Option<File>>>,
    pending: Mutex<Pending>,
}

impl FrameJournal {
    /// Current host time in milliseconds, the time base of every trace column.
    pub fn host_ms() -> f64 {
        crate::clock::host_ms()
    }

    /// Creates (or truncates) `directory/file` and buffers the `columns` header; `None` when the
    /// file cannot be created.
    pub fn new(directory: &Path, file: &str, columns: &str) -> Option<FrameJournal> {
        let handle = File::create(directory.join(file)).ok()?;
        Some(FrameJournal {
            writer: DispatchQueue::new("media.frameTrace", DispatchQueueAttr::SERIAL),
            file: Arc::new(Mutex::new(Some(handle))),
            pending: Mutex::new(Pending {
                text: format!("{columns}\n"),
                count: 0,
            }),
        })
    }

    /// Appends one row; every 64 rows the batch goes to the writer queue.
    pub fn append(&self, line: &str) {
        let mut pending = lock(&self.pending);
        pending.text.push_str(line);
        pending.text.push('\n');
        pending.count += 1;
        if pending.count == BATCH_ROWS {
            self.enqueue(&mut pending);
        }
    }

    fn enqueue(&self, pending: &mut Pending) {
        let data = std::mem::take(&mut pending.text).into_bytes();
        pending.count = 0;
        let file = Arc::clone(&self.file);
        self.writer.exec_async(move || {
            if let Some(handle) = lock(&file).as_mut() {
                // Trace writes are best effort.
                let _ = handle.write_all(&data);
            }
        });
    }

    /// Hands the buffered rows to the writer queue and waits until everything is written.
    pub fn flush(&self) {
        {
            let mut pending = lock(&self.pending);
            if !pending.text.is_empty() {
                self.enqueue(&mut pending);
            }
        }
        self.writer.exec_sync(|| {});
    }
}

impl Drop for FrameJournal {
    fn drop(&mut self) {
        {
            let mut pending = lock(&self.pending);
            if !pending.text.is_empty() {
                self.enqueue(&mut pending);
            }
        }
        let file = Arc::clone(&self.file);
        self.writer.exec_sync(move || {
            lock(&file).take();
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_header_rows_and_batches() {
        let dir = std::env::temp_dir().join(format!("media-trace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let trace = FrameJournal::new(&dir, "t.csv", "a,b").unwrap();
        for i in 0..70 {
            trace.append(&format!("{i},x"));
        }
        trace.flush();
        let text = std::fs::read_to_string(dir.join("t.csv")).unwrap();
        assert!(text.starts_with("a,b\n0,x\n"));
        assert_eq!(text.lines().count(), 71);
        drop(trace);
        assert!(FrameJournal::new(&dir.join("missing"), "t.csv", "a").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
