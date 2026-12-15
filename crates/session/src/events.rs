//! Per-session event thread: runs engine events one at a time in arrival order (connection
//! state changes and data-channel deliveries) and the periodic liveness check.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;

use crate::session::SessionInner;

/// Work item run on the event thread with the live session.
pub(crate) type Job = Box<dyn FnOnce(&SessionInner) + Send>;

enum Event {
    Run(Job),
    Wake,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Handle of a session's event thread.
pub(crate) struct EventThread {
    tx: Mutex<Option<Sender<Event>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl EventThread {
    /// Handle without a thread yet.
    pub(crate) fn new() -> EventThread {
        EventThread {
            tx: Mutex::new(None),
            handle: Mutex::new(None),
        }
    }

    /// Starts the thread for `session`; it ends when the handle shuts down or the session is
    /// gone.
    pub(crate) fn start(&self, name: String, session: Weak<SessionInner>) -> std::io::Result<()> {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name(name)
            .spawn(move || run(session, rx))?;
        *lock(&self.handle) = Some(handle);
        *lock(&self.tx) = Some(tx);
        Ok(())
    }

    /// Queues a job; false once the thread was shut down.
    pub(crate) fn post(&self, job: Job) -> bool {
        match lock(&self.tx).as_ref() {
            Some(tx) => tx.send(Event::Run(job)).is_ok(),
            None => false,
        }
    }

    /// Makes the thread re-read its liveness deadline.
    pub(crate) fn wake(&self) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _ = tx.send(Event::Wake);
        }
    }

    /// Stops accepting jobs and waits for the thread to finish the queued ones (which see the
    /// session closed). Called on the event thread itself, the thread is left to finish alone.
    pub(crate) fn shutdown(&self) {
        drop(lock(&self.tx).take());
        let handle = lock(&self.handle).take();
        if let Some(handle) = handle {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

fn run(session: Weak<SessionInner>, rx: Receiver<Event>) {
    loop {
        // The session is only borrowed while working, never while waiting.
        let wait = match session.upgrade() {
            Some(inner) => inner.liveness_wait(),
            None => return,
        };
        let event = match wait {
            Some(timeout) => rx.recv_timeout(timeout),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Event::Run(job)) => {
                let Some(inner) = session.upgrade() else {
                    return;
                };
                job(&inner);
            }
            Ok(Event::Wake) => {}
            Err(RecvTimeoutError::Timeout) => {
                let Some(inner) = session.upgrade() else {
                    return;
                };
                inner.liveness_tick();
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
