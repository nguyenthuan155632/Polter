//! Bounded Tailscale reconnection retries after disconnects, wake or network changes.
//!
//! The controller is thread-based: state lives behind a mutex, each recovery loop runs on
//! its own thread and is cancelled through a [`CancelToken`], and concurrent sync requests
//! share one in-flight sync.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// Default delay after wake before the first sync.
pub const DEFAULT_WAKE_DELAY: Duration = Duration::from_secs(2);
/// Default debounce after the network path becomes satisfied.
pub const DEFAULT_NETWORK_DEBOUNCE_DELAY: Duration = Duration::from_secs(1);
/// Default interval of the fast retries.
pub const DEFAULT_FAST_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Default number of fast retries.
pub const DEFAULT_FAST_RETRY_COUNT: usize = 6;
/// Default interval once fast retries are used up.
pub const DEFAULT_SLOW_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Returned by a sleep that was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

/// Cooperative cancellation flag that wakes sleepers.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl CancelToken {
    /// New, not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels and wakes every waiter.
    pub fn cancel(&self) {
        let (m, cv) = &*self.inner;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// True once cancelled.
    pub fn is_cancelled(&self) -> bool {
        *self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sleeps for `duration` unless cancelled first (like `Task.sleep`).
    pub fn sleep(&self, duration: Duration) -> Result<(), Cancelled> {
        let (m, cv) = &*self.inner;
        let guard = m.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cv
            .wait_timeout_while(guard, duration, |cancelled| !*cancelled)
            .unwrap_or_else(|e| e.into_inner());
        if *guard {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Sync callback: returns true when Tailscale is connected.
pub type SyncFn = dyn Fn() -> bool + Send + Sync;
/// Sleep callback: waits for the duration, or fails once the token is cancelled.
pub type SleepFn = dyn Fn(Duration, &CancelToken) -> Result<(), Cancelled> + Send + Sync;

/// Retry timing of a [`TailnetRecoveryController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryTiming {
    /// Delay after wake.
    pub wake_delay: Duration,
    /// Delay after the network becomes satisfied.
    pub network_debounce_delay: Duration,
    /// Interval of the fast retries.
    pub fast_retry_interval: Duration,
    /// Number of fast retries.
    pub fast_retry_count: usize,
    /// Interval after the fast retries.
    pub slow_retry_interval: Duration,
}

impl Default for RecoveryTiming {
    fn default() -> Self {
        RecoveryTiming {
            wake_delay: DEFAULT_WAKE_DELAY,
            network_debounce_delay: DEFAULT_NETWORK_DEBOUNCE_DELAY,
            fast_retry_interval: DEFAULT_FAST_RETRY_INTERVAL,
            fast_retry_count: DEFAULT_FAST_RETRY_COUNT,
            slow_retry_interval: DEFAULT_SLOW_RETRY_INTERVAL,
        }
    }
}

#[derive(Default)]
struct SyncSlot {
    result: Mutex<Option<bool>>,
    done: Condvar,
}

impl SyncSlot {
    fn wait(&self) -> bool {
        let guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let guard = self
            .done
            .wait_while(guard, |r| r.is_none())
            .unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(false)
    }

    fn complete(&self, value: bool) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        self.done.notify_all();
    }
}

struct ActiveSync {
    generation: u64,
    slot: Arc<SyncSlot>,
}

struct Recovery {
    token: CancelToken,
}

#[derive(Default)]
struct State {
    recovery: Option<Recovery>,
    active_sync: Option<ActiveSync>,
    generation: u64,
    stopped: bool,
}

struct Inner {
    timing: RecoveryTiming,
    sync: Box<SyncFn>,
    sleep: Box<SleepFn>,
    state: Mutex<State>,
}

/// Retries Tailscale sync after a disconnect: fast retries first, then slow ones, until connected.
pub struct TailnetRecoveryController {
    inner: Arc<Inner>,
}

impl TailnetRecoveryController {
    /// Controller with `timing`, the `sync` probe and the default cancellable sleep.
    pub fn new(timing: RecoveryTiming, sync: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self::with_sleep(timing, sync, |d, token| token.sleep(d))
    }

    /// Controller with an injected sleep.
    pub fn with_sleep(
        timing: RecoveryTiming,
        sync: impl Fn() -> bool + Send + Sync + 'static,
        sleep: impl Fn(Duration, &CancelToken) -> Result<(), Cancelled> + Send + Sync + 'static,
    ) -> Self {
        TailnetRecoveryController {
            inner: Arc::new(Inner {
                timing,
                sync: Box::new(sync),
                sleep: Box::new(sleep),
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// True while a recovery loop is pending or running.
    pub fn is_recovering(&self) -> bool {
        self.inner.lock().recovery.is_some()
    }

    /// Generation counter, bumped whenever recovery starts or is cancelled.
    pub fn current_generation(&self) -> u64 {
        self.inner.lock().generation
    }

    /// Runs one sync, sharing an in-flight one; with `require_fresh_generation`, a shared
    /// result only counts if no recovery event happened since that sync started.
    pub fn perform_sync(&self, require_fresh_generation: bool) -> bool {
        Inner::perform_sync(&self.inner, require_fresh_generation, None)
    }

    /// Reports the connection state seen by a sync started at `generation` (or now if `None`).
    pub fn update_connection_state(&self, connected: bool, generation: Option<u64>) {
        let mut st = self.inner.lock();
        Inner::update_connection_state(&self.inner, &mut st, connected, generation);
    }

    /// System woke from sleep: sync after the wake delay, then keep retrying.
    pub fn handle_wake(&self) {
        let mut st = self.inner.lock();
        if st.stopped {
            return;
        }
        let delay = self.inner.timing.wake_delay;
        Inner::start_loop(&self.inner, &mut st, Some(delay), true);
    }

    /// The network path became satisfied; when not connected, sync after the debounce delay.
    pub fn handle_network_satisfied(&self, is_connected: bool) {
        let mut st = self.inner.lock();
        if st.stopped || is_connected {
            return;
        }
        let delay = self.inner.timing.network_debounce_delay;
        Inner::start_loop(&self.inner, &mut st, Some(delay), true);
    }

    /// Stops for good: cancels the loop and drops the in-flight sync.
    pub fn stop(&self) {
        let mut st = self.inner.lock();
        st.stopped = true;
        st.active_sync = None;
        Inner::cancel_recovery(&mut st);
    }
}

impl Drop for TailnetRecoveryController {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn perform_sync(this: &Arc<Inner>, require_fresh: bool, caller: Option<&CancelToken>) -> bool {
        let caller_cancelled = || caller.is_some_and(CancelToken::is_cancelled);
        let mut st = this.lock();
        while let Some(active) = &st.active_sync {
            let existing_gen = active.generation;
            let slot = active.slot.clone();
            drop(st);
            let result = slot.wait();
            st = this.lock();
            if !require_fresh || existing_gen == st.generation {
                return result;
            }
            if caller_cancelled() || st.stopped {
                return false;
            }
        }
        if st.stopped || caller_cancelled() {
            return false;
        }
        let sync_gen = st.generation;
        let slot = Arc::new(SyncSlot::default());
        st.active_sync = Some(ActiveSync {
            generation: sync_gen,
            slot: slot.clone(),
        });
        drop(st);

        let connected = (this.sync)();

        let mut st = this.lock();
        if !st.stopped {
            Inner::update_connection_state(this, &mut st, connected, Some(sync_gen));
        }
        if st
            .active_sync
            .as_ref()
            .is_some_and(|a| a.generation == sync_gen)
        {
            st.active_sync = None;
        }
        drop(st);
        slot.complete(connected);
        connected
    }

    fn update_connection_state(
        this: &Arc<Inner>,
        st: &mut State,
        connected: bool,
        expected: Option<u64>,
    ) {
        if st.stopped {
            return;
        }
        if connected {
            if expected.is_none_or(|g| g == st.generation) {
                Inner::cancel_recovery(st);
            }
        } else if st.recovery.is_none() {
            Inner::start_loop(this, st, None, false);
        }
    }

    fn cancel_recovery(st: &mut State) {
        st.generation = st.generation.wrapping_add(1);
        if let Some(r) = st.recovery.take() {
            r.token.cancel();
        }
    }

    fn start_loop(
        this: &Arc<Inner>,
        st: &mut State,
        initial_delay: Option<Duration>,
        sync_immediately: bool,
    ) {
        st.generation = st.generation.wrapping_add(1);
        let gen = st.generation;
        if let Some(r) = st.recovery.take() {
            r.token.cancel();
        }
        let token = CancelToken::new();
        st.recovery = Some(Recovery {
            token: token.clone(),
        });
        let inner = this.clone();
        thread::spawn(move || {
            Inner::run_loop(&inner, &token, initial_delay, sync_immediately);
            let mut st = inner.lock();
            if st.generation == gen {
                st.recovery = None;
            }
        });
    }

    fn run_loop(
        this: &Arc<Inner>,
        token: &CancelToken,
        initial_delay: Option<Duration>,
        sync_immediately: bool,
    ) {
        let stopped = || this.lock().stopped;
        if let Some(delay) = initial_delay {
            if (this.sleep)(delay, token).is_err() {
                return;
            }
        }
        if token.is_cancelled() || stopped() {
            return;
        }
        if sync_immediately {
            if Inner::perform_sync(this, true, Some(token)) {
                return;
            }
            if token.is_cancelled() || stopped() {
                return;
            }
        }
        let timing = this.timing;
        let mut fast_attempts = 0usize;
        while !token.is_cancelled() && !stopped() {
            let delay = if fast_attempts < timing.fast_retry_count {
                timing.fast_retry_interval
            } else {
                timing.slow_retry_interval
            };
            if fast_attempts < timing.fast_retry_count {
                fast_attempts += 1;
            }
            if (this.sleep)(delay, token).is_err() {
                return;
            }
            if token.is_cancelled() || stopped() {
                return;
            }
            if Inner::perform_sync(this, true, Some(token)) {
                return;
            }
        }
    }
}
