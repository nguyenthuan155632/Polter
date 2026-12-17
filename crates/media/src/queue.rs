//! Serial task queues with one-shot timers: libdispatch on macOS, a worker thread on Linux and
//! Windows.
//! Tasks run one at a time in submission order; timer handlers run on the same queue.

pub(crate) use imp::{QueueTimer, SerialQueue};

#[cfg(target_os = "macos")]
mod imp {
    use block2::RcBlock;
    use dispatch2::{
        DispatchObject, DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained,
        DispatchSource, DispatchTime,
    };

    /// A serial dispatch queue.
    #[derive(Clone)]
    pub(crate) struct SerialQueue(DispatchRetained<DispatchQueue>);

    impl SerialQueue {
        /// A serial queue with the default quality of service.
        pub(crate) fn new(label: &str) -> SerialQueue {
            SerialQueue(DispatchQueue::new(label, DispatchQueueAttr::SERIAL))
        }

        /// A serial queue for latency-critical work (capture callbacks).
        pub(crate) fn interactive(label: &str) -> SerialQueue {
            let attr = DispatchQueueAttr::with_qos_class(
                DispatchQueueAttr::SERIAL,
                DispatchQoS::UserInteractive,
                0,
            );
            SerialQueue(DispatchQueue::new(label, Some(&attr)))
        }

        /// The underlying dispatch queue.
        pub(crate) fn dispatch(&self) -> &DispatchQueue {
            &self.0
        }

        pub(crate) fn exec_async(&self, work: impl FnOnce() + Send + 'static) {
            self.0.exec_async(work);
        }

        pub(crate) fn exec_sync(&self, work: impl FnOnce() + Send) {
            self.0.exec_sync(work);
        }

        /// Runs `handler` on the queue after `pause_ms`; cancelled when the timer is dropped.
        pub(crate) fn after(
            &self,
            pause_ms: i64,
            leeway_ms: u64,
            handler: impl Fn() + Send + 'static,
        ) -> QueueTimer {
            // SAFETY: The timer source type is a valid libdispatch constant and the queue is live.
            let source = unsafe {
                DispatchSource::new(
                    std::ptr::addr_of!(dispatch2::_dispatch_source_type_timer).cast_mut(),
                    0,
                    0,
                    Some(&self.0),
                )
            };
            let block = RcBlock::new(handler);
            // SAFETY: libdispatch copies the block; it runs on this queue only.
            unsafe {
                source.set_event_handler_with_block(RcBlock::as_ptr(&block));
            }
            let start = DispatchTime::NOW.time(pause_ms.max(0) * 1_000_000);
            source.set_timer(start, DispatchTime::FOREVER.0, leeway_ms * 1_000_000);
            source.resume();
            QueueTimer(source)
        }
    }

    /// One-shot timer on a queue; cancelled when dropped.
    pub(crate) struct QueueTimer(DispatchRetained<DispatchSource>);

    impl Drop for QueueTimer {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashMap, VecDeque};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant};

    type Handler = Arc<dyn Fn() + Send + Sync>;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Hand-over point of `exec_sync`: the worker parks while the caller runs its closure.
    #[derive(Default)]
    struct Barrier {
        phase: Mutex<u8>,
        turn: Condvar,
    }

    enum Task {
        Run(Box<dyn FnOnce() + Send>),
        Park(Arc<Barrier>),
    }

    #[derive(Default)]
    struct State {
        tasks: VecDeque<Task>,
        deadlines: BinaryHeap<Reverse<(Instant, u64)>>,
        timers: HashMap<u64, Handler>,
        next_timer: u64,
        closed: bool,
    }

    struct Shared {
        state: Mutex<State>,
        wake: Condvar,
        worker: Mutex<Option<ThreadId>>,
    }

    /// Closes the worker when the last queue handle goes away.
    struct Owner(Arc<Shared>);

    impl Drop for Owner {
        fn drop(&mut self) {
            lock(&self.0.state).closed = true;
            self.0.wake.notify_all();
        }
    }

    /// A serial queue served by its own thread.
    #[derive(Clone)]
    pub(crate) struct SerialQueue(Arc<Owner>);

    impl SerialQueue {
        /// A serial queue; `label` names its thread.
        pub(crate) fn new(label: &str) -> SerialQueue {
            let shared = Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
                worker: Mutex::new(None),
            });
            let worker = Arc::clone(&shared);
            let spawned = std::thread::Builder::new()
                .name(label.chars().take(15).collect())
                .spawn(move || run(&worker));
            match spawned {
                Ok(handle) => *lock(&shared.worker) = Some(handle.thread().id()),
                Err(e) => eprintln!("Cannot start the {label} thread: {e}"),
            }
            SerialQueue(Arc::new(Owner(shared)))
        }

        /// Same as [`SerialQueue::new`]; Linux threads have no quality-of-service class.
        pub(crate) fn interactive(label: &str) -> SerialQueue {
            SerialQueue::new(label)
        }

        fn shared(&self) -> &Arc<Shared> {
            &self.0 .0
        }

        fn on_worker(&self) -> bool {
            *lock(&self.shared().worker) == Some(std::thread::current().id())
        }

        pub(crate) fn exec_async(&self, work: impl FnOnce() + Send + 'static) {
            let shared = self.shared();
            lock(&shared.state)
                .tasks
                .push_back(Task::Run(Box::new(work)));
            shared.wake.notify_all();
        }

        /// Runs `work` on the calling thread once every earlier task has finished, with the
        /// queue held so nothing else runs meanwhile. Called from the queue itself, it runs
        /// inline instead of deadlocking.
        pub(crate) fn exec_sync(&self, work: impl FnOnce() + Send) {
            if self.on_worker() || lock(&self.shared().worker).is_none() {
                work();
                return;
            }
            let barrier = Arc::new(Barrier::default());
            {
                let shared = self.shared();
                lock(&shared.state)
                    .tasks
                    .push_back(Task::Park(Arc::clone(&barrier)));
                shared.wake.notify_all();
            }
            {
                let mut phase = lock(&barrier.phase);
                while *phase == 0 {
                    phase = barrier
                        .turn
                        .wait(phase)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
            struct Release<'a>(&'a Barrier);
            impl Drop for Release<'_> {
                fn drop(&mut self) {
                    *lock(&self.0.phase) = 2;
                    self.0.turn.notify_all();
                }
            }
            let _release = Release(&barrier);
            work();
        }

        /// Runs `handler` on the queue after `pause_ms`; cancelled when the timer is dropped.
        pub(crate) fn after(
            &self,
            pause_ms: i64,
            _leeway_ms: u64,
            handler: impl Fn() + Send + Sync + 'static,
        ) -> QueueTimer {
            let shared = self.shared();
            let due = Instant::now() + Duration::from_millis(pause_ms.max(0) as u64);
            let id = {
                let mut state = lock(&shared.state);
                state.next_timer += 1;
                let id = state.next_timer;
                state.timers.insert(id, Arc::new(handler));
                state.deadlines.push(Reverse((due, id)));
                id
            };
            shared.wake.notify_all();
            QueueTimer {
                id,
                shared: Arc::downgrade(shared),
            }
        }
    }

    fn run(shared: &Shared) {
        let mut state = lock(&shared.state);
        loop {
            if let Some(task) = state.tasks.pop_front() {
                drop(state);
                match task {
                    Task::Run(work) => work(),
                    Task::Park(barrier) => {
                        let mut phase = lock(&barrier.phase);
                        *phase = 1;
                        barrier.turn.notify_all();
                        while *phase != 2 {
                            phase = barrier
                                .turn
                                .wait(phase)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                    }
                }
                state = lock(&shared.state);
                continue;
            }
            if state.closed {
                return;
            }
            let now = Instant::now();
            match state.deadlines.peek().copied() {
                Some(Reverse((due, id))) if due <= now => {
                    state.deadlines.pop();
                    if let Some(handler) = state.timers.remove(&id) {
                        drop(state);
                        handler();
                        drop(handler);
                        state = lock(&shared.state);
                    }
                }
                Some(Reverse((due, _))) => {
                    state = shared
                        .wake
                        .wait_timeout(state, due - now)
                        .map(|(guard, _)| guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner().0);
                }
                None => {
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
        }
    }

    /// One-shot timer on a queue; cancelled when dropped.
    pub(crate) struct QueueTimer {
        id: u64,
        shared: Weak<Shared>,
    }

    impl Drop for QueueTimer {
        fn drop(&mut self) {
            if let Some(shared) = self.shared.upgrade() {
                let removed = lock(&shared.state).timers.remove(&self.id);
                // The handler may own the last reference to this timer's owner; drop it
                // outside the lock.
                drop(removed);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[test]
        fn tasks_run_in_order_and_sync_waits() {
            let queue = SerialQueue::new("test");
            let log = Arc::new(Mutex::new(Vec::new()));
            for i in 0..5 {
                let log = Arc::clone(&log);
                queue.exec_async(move || {
                    std::thread::sleep(Duration::from_millis(2));
                    lock(&log).push(i);
                });
            }
            queue.exec_sync(|| lock(&log).push(99));
            assert_eq!(*lock(&log), vec![0, 1, 2, 3, 4, 99]);
        }

        #[test]
        fn timers_fire_once_and_cancel_on_drop() {
            let queue = SerialQueue::new("test");
            let hits = Arc::new(AtomicUsize::new(0));
            let h = Arc::clone(&hits);
            let kept = queue.after(5, 1, move || {
                h.fetch_add(1, Ordering::SeqCst);
            });
            let h = Arc::clone(&hits);
            let cancelled = queue.after(5, 1, move || {
                h.fetch_add(10, Ordering::SeqCst);
            });
            drop(cancelled);
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(hits.load(Ordering::SeqCst), 1);
            drop(kept);
        }
    }
}
