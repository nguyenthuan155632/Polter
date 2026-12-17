use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

fn bounds(w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h))
}

fn pt(x: f64, y: f64) -> CGPoint {
    CGPoint::new(x, y)
}

fn assert_pt(a: CGPoint, b: CGPoint) {
    assert!(points_equal(a, b), "{a:?} != {b:?}");
}

// Port of testComputeDragGeometryClampsEdgesAndCorners.
#[test]
fn compute_drag_geometry_clamps_edges_and_corners() {
    let b = bounds(1440.0, 900.0);
    let tl = compute_drag_geometry_default(-0.25, -0.5, b, 900.0);
    assert_pt(tl.dest_quartz, pt(1.0, 1.0));
    assert!(tl.origin_quartz.x > tl.dest_quartz.x);
    assert!(tl.origin_quartz.y > tl.dest_quartz.y);
    assert!(rect_contains(&b, tl.origin_quartz));
    assert_pt(*tl.glide_points.last().unwrap(), tl.dest_quartz);

    let br = compute_drag_geometry_default(1.5, 1.5, b, 900.0);
    assert_pt(br.dest_quartz, pt(1439.0, 899.0));
    assert!(br.origin_quartz.x < br.dest_quartz.x);
    assert!(br.origin_quartz.y < br.dest_quartz.y);
    assert!(rect_contains(&b, br.origin_quartz));
    assert_pt(*br.glide_points.last().unwrap(), br.dest_quartz);

    let c = plan_drag(0.5, 0.5, b, 900.0, 6, 24.0, 12.0);
    assert_pt(c.dest_quartz, pt(720.0, 450.0));
    assert_pt(c.origin_quartz, pt(696.0, 426.0));
    assert_eq!(c.glide_points.len(), 6);
    assert_pt(*c.glide_points.last().unwrap(), c.dest_quartz);
    assert_eq!(
        c.panel_rect_appkit,
        CGRect::new(pt(690.0, 468.0), CGSize::new(12.0, 12.0))
    );
}

// Port of testComputeDragGeometrySupportsNegativeMultiDisplayOrigins.
#[test]
fn compute_drag_geometry_supports_negative_multi_display_origins() {
    let secondary = CGRect::new(pt(-1920.0, -180.0), CGSize::new(1920.0, 1080.0));
    let g = compute_drag_geometry_default(0.0, 0.0, secondary, 900.0);
    assert_pt(g.dest_quartz, pt(-1919.0, -179.0));
    assert!(g.origin_quartz.x > low_x(&secondary));
    assert!(g.origin_quartz.y > low_y(&secondary));
    assert!(rect_contains(&secondary, g.origin_quartz));
    assert_pt(*g.glide_points.last().unwrap(), g.dest_quartz);
    assert!(centre_x(&g.panel_rect_appkit) < 0.0);
    assert!((centre_y(&g.panel_rect_appkit) - (900.0 - g.origin_quartz.y)).abs() < 0.001);
}

#[test]
fn compute_drag_geometry_degenerate_bounds() {
    let g = compute_drag_geometry_default(0.5, 0.5, bounds(0.0, 900.0), 900.0);
    assert_pt(g.dest_quartz, pt(0.0, 0.0));
    assert_eq!(g.glide_points.len(), 1);
    assert_eq!(g.panel_rect_appkit.size.width, 12.0);
    let tiny = plan_drag(0.9, 0.1, bounds(2.0, 10.0), 10.0, 0, 24.0, 12.0);
    assert_pt(tiny.dest_quartz, pt(1.0, 1.0));
    assert_pt(tiny.origin_quartz, pt(1.0, 5.0));
    assert_eq!(tiny.glide_points.len(), 1);
}

fn drag_with(executor: Box<DragRunner>, access: bool) -> Arc<NativeFileDrag> {
    Arc::new(NativeFileDrag::with_providers(
        Box::new(move || access),
        Box::new(|_| bounds(1440.0, 900.0)),
        Box::new(|| 900.0),
        1.5,
        Some(executor),
    ))
}

fn sample() -> Vec<PathBuf> {
    vec![PathBuf::from("/tmp/sample.txt")]
}

// Port of testPerformDropReturnsFalseWithoutPostEventAccessAndInvokesFallback.
#[test]
fn perform_drop_without_post_event_access_invokes_fallback() {
    let runner_used = Arc::new(AtomicBool::new(false));
    let e = runner_used.clone();
    let drag = drag_with(
        Box::new(move |_, _, _, _| {
            e.store(true, Ordering::SeqCst);
            RunReport::new(DropVerdict::Dropped)
        }),
        false,
    );
    let mut fallback_used = false;
    let res = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &CancelToken::new(), || {
        fallback_used = true;
        true
    });
    assert!(!res.dropped);
    assert!(res.pasted);
    assert!(!res.cancelled);
    assert!(!runner_used.load(Ordering::SeqCst));
    assert!(fallback_used);
}

// Port of testPerformDropOutcomesAndFallbackSemantics.
#[test]
fn perform_drop_outcomes_and_fallback_semantics() {
    let tok = CancelToken::new();
    for (outcome, dropped, pasted, cancelled, fallback_expected) in [
        (DropVerdict::Dropped, true, true, false, false),
        (DropVerdict::Rejected, false, true, false, true),
        (DropVerdict::Cancelled, false, false, true, false),
    ] {
        let drag = drag_with(Box::new(move |_, _, _, _| RunReport::new(outcome)), true);
        let mut fb = false;
        let res = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || {
            fb = true;
            true
        });
        assert_eq!(res.dropped, dropped, "{outcome:?}");
        assert_eq!(res.pasted, pasted, "{outcome:?}");
        assert_eq!(res.cancelled, cancelled, "{outcome:?}");
        assert_eq!(fb, fallback_expected, "{outcome:?}");
    }

    // Indeterminate: no fallback, pending, and the slot is held until the session settles.
    let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
    let next_started = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let (l, s, c) = (late.clone(), next_started.clone(), calls.clone());
    let drag = drag_with(
        Box::new(move |_, _, _, _| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                let l = l.clone();
                return RunReport::with_settle(
                    DropVerdict::Indeterminate,
                    Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                );
            }
            s.store(true, Ordering::SeqCst);
            RunReport::new(DropVerdict::Dropped)
        }),
        true,
    );
    let mut fb = false;
    let res = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || {
        fb = true;
        true
    });
    assert!(!res.dropped && !res.pasted && res.pending);
    assert!(!fb);
    assert!(late.lock().unwrap().is_some());

    let d = drag.clone();
    let second =
        std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !next_started.load(Ordering::SeqCst),
        "Queued drag must wait until indeterminate live OS drag session settles"
    );
    let cb = late.lock().unwrap().take().unwrap();
    cb();
    assert!(second.join().unwrap());
    assert!(next_started.load(Ordering::SeqCst));
}

// Port of testPerformDropSerializesConcurrentCallsAndFallbackUnderSameSlot.
#[test]
fn perform_drop_serializes_concurrent_calls_and_fallback_under_same_slot() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let ev = events.clone();
    let drag = drag_with(
        Box::new(move |files, _, _, _| {
            let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
            ev.lock().unwrap().push(format!("exec:{name}"));
            if name == "first.txt" {
                entered_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
                return RunReport::new(DropVerdict::Rejected);
            }
            RunReport::new(DropVerdict::Dropped)
        }),
        true,
    );

    let (d, ev) = (drag.clone(), events.clone());
    let t1 = std::thread::spawn(move || {
        d.perform_drop_with_fallback(
            &[PathBuf::from("/tmp/first.txt")],
            0.2,
            0.2,
            1,
            &CancelToken::new(),
            || {
                ev.lock().unwrap().push("fallback-start:first.txt".into());
                std::thread::sleep(Duration::from_millis(15));
                ev.lock().unwrap().push("fallback-end:first.txt".into());
                true
            },
        )
    });
    entered_rx.recv().unwrap();

    let d = drag.clone();
    let t2 = std::thread::spawn(move || {
        d.perform_drop(
            &[PathBuf::from("/tmp/second.txt")],
            0.5,
            0.5,
            1,
            &CancelToken::new(),
        )
    });
    std::thread::sleep(Duration::from_millis(30));
    let d = drag.clone();
    let t3 = std::thread::spawn(move || {
        d.perform_drop(
            &[PathBuf::from("/tmp/third.txt")],
            0.8,
            0.8,
            1,
            &CancelToken::new(),
        )
    });
    std::thread::sleep(Duration::from_millis(30));

    release_tx.send(()).unwrap();
    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    let r3 = t3.join().unwrap();
    assert!(!r1.dropped);
    assert!(r1.pasted);
    assert!(r2);
    assert!(r3);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "exec:first.txt",
            "fallback-start:first.txt",
            "fallback-end:first.txt",
            "exec:second.txt",
            "exec:third.txt"
        ]
    );
}

// Port of testPerformDropCancellationWhileQueuedNeverStartsDragOrFallback.
#[test]
fn perform_drop_cancellation_while_queued_never_starts_drag_or_fallback() {
    let executed = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let ex = executed.clone();
    let drag = drag_with(
        Box::new(move |files, _, _, _| {
            let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
            ex.lock().unwrap().push(name.clone());
            if name == "active.txt" {
                entered_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
            RunReport::new(DropVerdict::Dropped)
        }),
        true,
    );

    let d = drag.clone();
    let t1 = std::thread::spawn(move || {
        d.perform_drop(
            &[PathBuf::from("/tmp/active.txt")],
            0.3,
            0.3,
            1,
            &CancelToken::new(),
        )
    });
    entered_rx.recv().unwrap();

    let tok = CancelToken::new();
    let fallback_used = Arc::new(AtomicBool::new(false));
    let (d, t, fc) = (drag.clone(), tok.clone(), fallback_used.clone());
    let t2 = std::thread::spawn(move || {
        d.perform_drop_with_fallback(
            &[PathBuf::from("/tmp/cancelled.txt")],
            0.5,
            0.5,
            1,
            &t,
            || {
                fc.store(true, Ordering::SeqCst);
                true
            },
        )
    });
    std::thread::sleep(Duration::from_millis(30));
    tok.cancel();
    let r2 = t2.join().unwrap();
    assert!(!r2.dropped);
    assert!(!r2.pasted);
    assert!(r2.cancelled);
    assert!(!fallback_used.load(Ordering::SeqCst));
    assert_eq!(*executed.lock().unwrap(), ["active.txt"]);

    release_tx.send(()).unwrap();
    assert!(t1.join().unwrap());
    assert!(drag.perform_drop(
        &[PathBuf::from("/tmp/after.txt")],
        0.7,
        0.7,
        1,
        &CancelToken::new()
    ));
    assert_eq!(*executed.lock().unwrap(), ["active.txt", "after.txt"]);
}

struct RecordingSink {
    posted: Vec<(MouseEventKind, CGPoint)>,
    timeline: Vec<&'static str>,
    start: bool,
    end: Option<usize>,
    cancel_on_drag: Option<CancelToken>,
    fail_up_unless: Option<CGPoint>,
}

impl RecordingSink {
    fn new(start: bool, end: Option<usize>) -> Self {
        Self {
            posted: Vec::new(),
            timeline: Vec::new(),
            start,
            end,
            cancel_on_drag: None,
            fail_up_unless: None,
        }
    }
    fn kinds(&self) -> Vec<MouseEventKind> {
        self.posted.iter().map(|p| p.0).collect()
    }
}

impl DragEventSink for RecordingSink {
    fn send_mouse(
        &mut self,
        kind: MouseEventKind,
        point: CGPoint,
        _previous: Option<CGPoint>,
    ) -> bool {
        self.posted.push((kind, point));
        match kind {
            MouseEventKind::LeftMouseDown => self.timeline.push("mouseDown"),
            MouseEventKind::LeftMouseUp => self.timeline.push("mouseUp"),
            MouseEventKind::LeftMouseDragged => {
                if let Some(t) = self.cancel_on_drag.take() {
                    t.cancel();
                }
            }
            MouseEventKind::MouseMoved => {}
        }
        if kind == MouseEventKind::LeftMouseUp {
            if let Some(ok_at) = self.fail_up_unless {
                return points_equal(point, ok_at);
            }
        }
        true
    }
    fn send_escape(&mut self) {
        self.timeline.push("escape");
    }
    fn await_drag_start(&mut self) -> bool {
        self.start
    }
    fn await_drag_end(&mut self) -> Option<usize> {
        self.end
    }
}

const COPY: usize = 1;

fn geom(steps: i64) -> DragLayout {
    plan_drag(0.5, 0.5, bounds(1000.0, 800.0), 800.0, steps, 24.0, 12.0)
}

// Port of testRunEventSequenceAlwaysPostsMouseUpWhenSessionFailsToStart.
#[test]
fn run_event_sequence_always_posts_mouse_up_when_session_fails_to_start() {
    let mut sink = RecordingSink::new(false, Some(COPY));
    let outcome = play_events(&geom(3), &mut sink, EventTimings::ZERO, &CancelToken::new());
    assert_eq!(outcome, DropVerdict::Rejected);
    assert_eq!(
        sink.kinds(),
        [
            MouseEventKind::MouseMoved,
            MouseEventKind::LeftMouseDown,
            MouseEventKind::LeftMouseUp
        ]
    );
}

// Port of testRunEventSequenceCancellationAfterMouseDownPostsMouseUpAndAborts.
#[test]
fn run_event_sequence_cancellation_after_mouse_down_posts_mouse_up_and_aborts() {
    let g = geom(4);
    let tok = CancelToken::new();
    let mut sink = RecordingSink::new(true, Some(COPY));
    sink.cancel_on_drag = Some(tok.clone());
    let timings = EventTimings {
        glide_pause_ms: 60,
        rest_ms: 0,
        hover_ms: 60,
    };
    let outcome = play_events(&g, &mut sink, timings, &tok);
    assert_eq!(outcome, DropVerdict::Cancelled);
    assert!(sink.kinds().contains(&MouseEventKind::LeftMouseDown));
    let ups: Vec<CGPoint> = sink
        .posted
        .iter()
        .filter(|p| p.0 == MouseEventKind::LeftMouseUp)
        .map(|p| p.1)
        .collect();
    assert_eq!(ups.len(), 1, "Must post exactly one leftMouseUp");
    assert_pt(ups[0], g.origin_quartz);
    assert_eq!(sink.timeline, ["mouseDown", "escape", "mouseUp"]);
}

// Port of testRunEventSequenceTimeoutAfterMouseUpReturnsIndeterminate.
#[test]
fn run_event_sequence_timeout_after_mouse_up_returns_indeterminate() {
    let mut sink = RecordingSink::new(true, None);
    let outcome = play_events(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new());
    assert_eq!(outcome, DropVerdict::Indeterminate);
}

// Port of testRunEventSequenceFailedMouseUpAtTargetRetriesReleaseAtStartCG.
#[test]
fn run_event_sequence_failed_mouse_up_at_target_retries_release_at_start() {
    let g = geom(2);
    let mut sink = RecordingSink::new(true, Some(COPY));
    sink.fail_up_unless = Some(g.origin_quartz);
    let outcome = play_events(&g, &mut sink, EventTimings::ZERO, &CancelToken::new());
    assert_eq!(outcome, DropVerdict::Indeterminate);
    let ups: Vec<CGPoint> = sink
        .posted
        .iter()
        .filter(|p| p.0 == MouseEventKind::LeftMouseUp)
        .map(|p| p.1)
        .collect();
    assert_eq!(ups.len(), 2);
    assert_pt(ups[0], g.dest_quartz);
    assert_pt(ups[1], g.origin_quartz);
}

#[test]
fn run_event_sequence_outcomes_from_session_end() {
    let mut sink = RecordingSink::new(true, Some(0));
    assert_eq!(
        play_events(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new()),
        DropVerdict::Rejected
    );
    let mut sink = RecordingSink::new(true, Some(COPY));
    assert_eq!(
        play_events(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new()),
        DropVerdict::Dropped
    );
    assert_eq!(
        sink.kinds(),
        [
            MouseEventKind::MouseMoved,
            MouseEventKind::LeftMouseDown,
            MouseEventKind::LeftMouseDragged,
            MouseEventKind::LeftMouseDragged,
            MouseEventKind::LeftMouseUp
        ]
    );
    let tok = CancelToken::new();
    tok.cancel();
    let mut sink = RecordingSink::new(true, Some(COPY));
    assert_eq!(
        play_events(&geom(2), &mut sink, EventTimings::ZERO, &tok),
        DropVerdict::Cancelled
    );
    assert!(sink.posted.is_empty());
}

// Port of testCancelledStartedSessionHoldsSlotUntilEndedCallbackFires.
#[test]
fn cancelled_started_session_holds_slot_until_ended_callback_fires() {
    let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
    let next_started = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let (l, s, c) = (late.clone(), next_started.clone(), calls.clone());
    let drag = drag_with(
        Box::new(move |_, _, _, _| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                entered_tx.lock().unwrap().send(()).unwrap();
                std::thread::sleep(Duration::from_millis(40));
                let l = l.clone();
                return RunReport::with_settle(
                    DropVerdict::Cancelled,
                    Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                );
            }
            s.store(true, Ordering::SeqCst);
            RunReport::new(DropVerdict::Dropped)
        }),
        true,
    );
    let tok = CancelToken::new();
    let fallback_used = Arc::new(AtomicBool::new(false));
    let (d, t, fc) = (drag.clone(), tok.clone(), fallback_used.clone());
    let t1 = std::thread::spawn(move || {
        d.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &t, || {
            fc.store(true, Ordering::SeqCst);
            true
        })
    });
    entered_rx.recv().unwrap();
    tok.cancel();
    let r1 = t1.join().unwrap();
    assert!(r1.cancelled && !r1.dropped && !r1.pasted);
    assert!(!fallback_used.load(Ordering::SeqCst));
    assert!(late.lock().unwrap().is_some());

    let d = drag.clone();
    let t2 =
        std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!next_started.load(Ordering::SeqCst));
    let cb = late.lock().unwrap().take().unwrap();
    cb();
    assert!(t2.join().unwrap());
    assert!(next_started.load(Ordering::SeqCst));
}

// Port of testLateStartedSessionAfterStartTimeoutPromotesToIndeterminateAndHoldsSlot.
#[test]
fn late_started_session_after_start_timeout_promotes_to_indeterminate() {
    assert_eq!(
        judge_live_drag(DropVerdict::Rejected, true, false),
        DropVerdict::Indeterminate
    );
    assert_eq!(
        judge_live_drag(DropVerdict::Cancelled, true, false),
        DropVerdict::Cancelled
    );
    assert_eq!(
        judge_live_drag(DropVerdict::Rejected, false, false),
        DropVerdict::Rejected
    );

    let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
    let next_started = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let (l, s, c) = (late.clone(), next_started.clone(), calls.clone());
    let drag = drag_with(
        Box::new(move |_, g, _, cancel| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                let mut sink = RecordingSink::new(false, None);
                let seq = play_events(g, &mut sink, EventTimings::ZERO, cancel);
                assert_eq!(seq, DropVerdict::Rejected);
                let effective = judge_live_drag(seq, true, false);
                let l = l.clone();
                return RunReport::with_settle(
                    effective,
                    Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                );
            }
            s.store(true, Ordering::SeqCst);
            RunReport::new(DropVerdict::Dropped)
        }),
        true,
    );
    let mut fallback_used = false;
    let r1 = drag.perform_drop_with_fallback(
        &[PathBuf::from("/tmp/late-start.txt")],
        0.5,
        0.5,
        1,
        &CancelToken::new(),
        || {
            fallback_used = true;
            true
        },
    );
    assert!(!r1.dropped && !r1.pasted && !r1.cancelled && r1.pending);
    assert!(!fallback_used);
    assert!(late.lock().unwrap().is_some());

    let d = drag.clone();
    let t2 =
        std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!next_started.load(Ordering::SeqCst));
    let cb = late.lock().unwrap().take().unwrap();
    cb();
    assert!(t2.join().unwrap());
    assert!(next_started.load(Ordering::SeqCst));
}

#[test]
fn invalid_input_and_zero_bounds() {
    let drag = drag_with(
        Box::new(|_, _, _, _| RunReport::new(DropVerdict::Dropped)),
        true,
    );
    let tok = CancelToken::new();
    assert_eq!(
        drag.perform_drop_with_fallback(&[], 0.5, 0.5, 1, &tok, || true),
        DropResult::default()
    );
    assert_eq!(
        drag.perform_drop_with_fallback(&sample(), f64::NAN, 0.5, 1, &tok, || true),
        DropResult::default()
    );
    let zero = NativeFileDrag::with_providers(
        Box::new(|| true),
        Box::new(|_| bounds(0.0, 0.0)),
        Box::new(|| 900.0),
        1.5,
        Some(Box::new(|_, _, _, _| RunReport::new(DropVerdict::Dropped))),
    );
    let r = zero.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || true);
    assert_eq!(r, DropResult::new(false, true, false, false));
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let r = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &cancelled, || true);
    assert_eq!(r, DropResult::new(false, false, true, false));
}
