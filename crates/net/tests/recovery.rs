//! Tailnet recovery controller checks.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use polter_net::{Cancelled, RecoveryTiming, TailnetRecoveryController};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn timing(wake: u64, debounce: u64, fast: u64, count: usize, slow: u64) -> RecoveryTiming {
    RecoveryTiming {
        wake_delay: ms(wake),
        network_debounce_delay: ms(debounce),
        fast_retry_interval: ms(fast),
        fast_retry_count: count,
        slow_retry_interval: ms(slow),
    }
}

fn wait_until(cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < Duration::from_secs(2), "timed out");
        thread::sleep(ms(1));
    }
}

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn wait(&self) {
        let g = self.open.lock().unwrap();
        let _g = self.cv.wait_while(g, |o| !*o).unwrap();
    }
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

#[test]
fn retries_fast_then_slow_and_stops_when_connected() {
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let (done_tx, done_rx) = mpsc::channel();
    let done_tx = Mutex::new(done_tx);
    let (a, s, g) = (attempts.clone(), sleeps.clone(), gate.clone());
    let controller = TailnetRecoveryController::with_sleep(
        timing(2, 1, 5, 3, 30),
        move || {
            let n = a.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 5 {
                let _ = done_tx.lock().unwrap().send(());
                return true;
            }
            false
        },
        move |d, _| {
            g.wait();
            s.lock().unwrap().push(d);
            Ok(())
        },
    );

    controller.update_connection_state(false, None);
    // A duplicate disconnected notification while the loop runs must not start a second loop.
    controller.update_connection_state(false, None);
    assert!(controller.is_recovering());
    gate.open();

    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    wait_until(|| !controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 5);
    assert_eq!(
        *sleeps.lock().unwrap(),
        [ms(5), ms(5), ms(5), ms(30), ms(30)]
    );
}

#[test]
fn wake_delays_then_retries_until_connected() {
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let (done_tx, done_rx) = mpsc::channel();
    let done_tx = Mutex::new(done_tx);
    let (a, s) = (attempts.clone(), sleeps.clone());
    let controller = TailnetRecoveryController::with_sleep(
        timing(2, 1, 5, 2, 30),
        move || {
            let n = a.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 2 {
                let _ = done_tx.lock().unwrap().send(());
                return true;
            }
            false
        },
        move |d, _| {
            s.lock().unwrap().push(d);
            Ok(())
        },
    );

    controller.handle_wake();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    wait_until(|| !controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(*sleeps.lock().unwrap(), [ms(2), ms(5)]);
}

#[test]
fn network_satisfied_respects_connection_state() {
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let (done_tx, done_rx) = mpsc::channel();
    let done_tx = Mutex::new(done_tx);
    let (a, s) = (attempts.clone(), sleeps.clone());
    let controller = TailnetRecoveryController::with_sleep(
        timing(2, 1, 5, 2, 30),
        move || {
            a.fetch_add(1, Ordering::SeqCst);
            let _ = done_tx.lock().unwrap().send(());
            true
        },
        move |d, _| {
            s.lock().unwrap().push(d);
            Ok(())
        },
    );

    controller.handle_network_satisfied(true);
    assert!(!controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 0);

    controller.handle_network_satisfied(false);
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    wait_until(|| !controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(*sleeps.lock().unwrap(), [ms(1)]);
}

#[test]
fn stop_cancels_and_prevents_rearm() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (cancelled_tx, cancelled_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let cancelled_tx = Mutex::new(cancelled_tx);
    let a = attempts.clone();
    let controller = TailnetRecoveryController::with_sleep(
        timing(2, 1, 60_000, 2, 60_000),
        move || {
            a.fetch_add(1, Ordering::SeqCst);
            false
        },
        move |d, token| {
            let _ = entered_tx.lock().unwrap().send(());
            let r = token.sleep(d);
            if r.is_err() {
                let _ = cancelled_tx.lock().unwrap().send(());
            }
            r
        },
    );

    controller.update_connection_state(false, None);
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(controller.is_recovering());

    controller.stop();
    cancelled_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!controller.is_recovering());

    controller.handle_wake();
    controller.update_connection_state(false, None);
    controller.handle_network_satisfied(false);
    assert!(!controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
}

#[test]
fn pre_wake_sync_does_not_cancel_pending_wake_check() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let done_tx = Mutex::new(done_tx);
    let gate = Arc::new(Gate::default());
    let (a, g) = (attempts.clone(), gate.clone());
    let controller = TailnetRecoveryController::with_sleep(
        timing(2000, 1, 1, 2, 5),
        move || {
            a.fetch_add(1, Ordering::SeqCst);
            let _ = done_tx.lock().unwrap().send(());
            true
        },
        move |_, _| -> Result<(), Cancelled> {
            let _ = entered_tx.lock().unwrap().send(());
            g.wait();
            Ok(())
        },
    );

    let pre_wake_generation = controller.current_generation();
    controller.handle_wake();
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(controller.is_recovering());

    // An older sync started before the wake reports connected: the pending wake check stays.
    controller.update_connection_state(true, Some(pre_wake_generation));
    assert!(controller.is_recovering());
    assert_eq!(attempts.load(Ordering::SeqCst), 0);

    gate.open();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn wake_runs_fresh_sync_after_pre_wake_sync_completes() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let first_tx = Mutex::new(first_tx);
    let second_tx = Mutex::new(second_tx);
    let release = Arc::new(Gate::default());
    let (a, r) = (attempts.clone(), release.clone());
    let controller = Arc::new(TailnetRecoveryController::with_sleep(
        timing(1, 1, 1, 2, 5),
        move || {
            let n = a.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                let _ = first_tx.lock().unwrap().send(());
                r.wait();
                return true;
            }
            let _ = second_tx.lock().unwrap().send(());
            true
        },
        |_, _| Ok(()),
    ));

    let c = controller.clone();
    let pre_wake = thread::spawn(move || c.perform_sync(false));
    first_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Wake fires while the pre-wake sync is still in flight.
    controller.handle_wake();
    thread::sleep(ms(20));

    release.open();
    pre_wake.join().unwrap();
    second_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}
