//! Bounded Tailscale reconnection retries after disconnects, wake or network changes.
//!
//! The controller is thread-based: state lives behind a mutex, each recovery loop runs on
//! its own thread and is cancelled through a [`CancelToken`], and concurrent sync requests
//! share one in-flight sync.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// Default delay after wake before the first sync.
pub const AFTER_WAKE_PAUSE: Duration = Duration::from_secs(2);
/// Default debounce after the network path becomes satisfied.
pub const LINK_SETTLE_PAUSE: Duration = Duration::from_secs(1);
/// Default interval of the fast retries.
pub const QUICK_GAP: Duration = Duration::from_secs(5);
/// Default number of fast retries.
pub const QUICK_TRIES: usize = 6;
/// Default interval once fast retries are used up.
pub const PATIENT_GAP: Duration = Duration::from_secs(30);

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
    pub fn is_set(&self) -> bool {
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

/// Retry timing of a [`TailnetMender`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryTiming {
    /// Delay after wake.
    pub after_wake_pause: Duration,
    /// Delay after the network becomes satisfied.
    pub link_settle_pause: Duration,
    /// Interval of the fast retries.
    pub quick_gap: Duration,
    /// Number of fast retries.
    pub quick_tries: usize,
    /// Interval after the fast retries.
    pub patient_gap: Duration,
}

impl Default for RecoveryTiming {
    fn default() -> Self {
        RecoveryTiming {
            after_wake_pause: AFTER_WAKE_PAUSE,
            link_settle_pause: LINK_SETTLE_PAUSE,
            quick_gap: QUICK_GAP,
            quick_tries: QUICK_TRIES,
            patient_gap: PATIENT_GAP,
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
pub struct TailnetMender {
    inner: Arc<Inner>,
}

impl TailnetMender {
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
        TailnetMender {
            inner: Arc::new(Inner {
                timing,
                sync: Box::new(sync),
                sleep: Box::new(sleep),
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// True while a recovery loop is pending or running.
    pub fn is_retrying(&self) -> bool {
        self.inner.lock().recovery.is_some()
    }

    /// Generation counter, bumped whenever recovery starts or is cancelled.
    pub fn live_epoch(&self) -> u64 {
        self.inner.lock().generation
    }

    /// Runs one sync, sharing an in-flight one; with `require_fresh_generation`, a shared
    /// result only counts if no recovery event happened since that sync started.
    pub fn recover_now(&self, require_fresh_generation: bool) -> bool {
        Inner::recover_now(&self.inner, require_fresh_generation, None)
    }

    /// Reports the connection state seen by a sync started at `generation` (or now if `None`).
    pub fn note_link_state(&self, connected: bool, generation: Option<u64>) {
        let mut st = self.inner.lock();
        Inner::note_link_state(&self.inner, &mut st, connected, generation);
    }

    /// System woke from sleep: sync after the wake delay, then keep retrying.
    pub fn on_system_wake(&self) {
        let mut st = self.inner.lock();
        if st.stopped {
            return;
        }
        let delay = self.inner.timing.after_wake_pause;
        Inner::spawn_retries(&self.inner, &mut st, Some(delay), true);
    }

    /// The network path became satisfied; when not connected, sync after the debounce delay.
    pub fn on_network_back(&self, is_connected: bool) {
        let mut st = self.inner.lock();
        if st.stopped || is_connected {
            return;
        }
        let delay = self.inner.timing.link_settle_pause;
        Inner::spawn_retries(&self.inner, &mut st, Some(delay), true);
    }

    /// Stops for good: cancels the loop and drops the in-flight sync.
    pub fn stop(&self) {
        let mut st = self.inner.lock();
        st.stopped = true;
        st.active_sync = None;
        Inner::abandon_retries(&mut st);
    }
}

impl Drop for TailnetMender {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn recover_now(this: &Arc<Inner>, require_fresh: bool, caller: Option<&CancelToken>) -> bool {
        let caller_cancelled = || caller.is_some_and(CancelToken::is_set);
        let mut st = this.lock();
        while let Some(active) = &st.active_sync {
            let running_epoch = active.generation;
            let slot = active.slot.clone();
            drop(st);
            let result = slot.wait();
            st = this.lock();
            if !require_fresh || running_epoch == st.generation {
                return result;
            }
            if caller_cancelled() || st.stopped {
                return false;
            }
        }
        if st.stopped || caller_cancelled() {
            return false;
        }
        let sync_epoch = st.generation;
        let slot = Arc::new(SyncSlot::default());
        st.active_sync = Some(ActiveSync {
            generation: sync_epoch,
            slot: slot.clone(),
        });
        drop(st);

        let connected = (this.sync)();

        let mut st = this.lock();
        if !st.stopped {
            Inner::note_link_state(this, &mut st, connected, Some(sync_epoch));
        }
        if st
            .active_sync
            .as_ref()
            .is_some_and(|a| a.generation == sync_epoch)
        {
            st.active_sync = None;
        }
        drop(st);
        slot.complete(connected);
        connected
    }

    fn note_link_state(this: &Arc<Inner>, st: &mut State, connected: bool, expected: Option<u64>) {
        if st.stopped {
            return;
        }
        if connected {
            if expected.is_none_or(|g| g == st.generation) {
                Inner::abandon_retries(st);
            }
        } else if st.recovery.is_none() {
            Inner::spawn_retries(this, st, None, false);
        }
    }

    fn abandon_retries(st: &mut State) {
        st.generation = st.generation.wrapping_add(1);
        if let Some(r) = st.recovery.take() {
            r.token.cancel();
        }
    }

    fn spawn_retries(
        this: &Arc<Inner>,
        st: &mut State,
        lead_pause: Option<Duration>,
        sync_right_away: bool,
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
            Inner::retry_until_up(&inner, &token, lead_pause, sync_right_away);
            let mut st = inner.lock();
            if st.generation == gen {
                st.recovery = None;
            }
        });
    }

    fn retry_until_up(
        this: &Arc<Inner>,
        token: &CancelToken,
        lead_pause: Option<Duration>,
        sync_right_away: bool,
    ) {
        let stopped = || this.lock().stopped;
        if let Some(delay) = lead_pause {
            if (this.sleep)(delay, token).is_err() {
                return;
            }
        }
        if token.is_set() || stopped() {
            return;
        }
        if sync_right_away {
            if Inner::recover_now(this, true, Some(token)) {
                return;
            }
            if token.is_set() || stopped() {
                return;
            }
        }
        let timing = this.timing;
        let mut quick_tries_done = 0usize;
        while !token.is_set() && !stopped() {
            let delay = if quick_tries_done < timing.quick_tries {
                timing.quick_gap
            } else {
                timing.patient_gap
            };
            if quick_tries_done < timing.quick_tries {
                quick_tries_done += 1;
            }
            if (this.sleep)(delay, token).is_err() {
                return;
            }
            if token.is_set() || stopped() {
                return;
            }
            if Inner::recover_now(this, true, Some(token)) {
                return;
            }
        }
    }
}
