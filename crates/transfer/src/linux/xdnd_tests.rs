use super::*;
use std::collections::VecDeque;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use x11rb::protocol::xproto::{PropMode, StackMode};

#[test]
fn messages_pack_their_words() {
    assert_eq!(enter_data(7, 5, &[11]), [7, 5 << 24, 11, 0, 0]);
    assert_eq!(enter_data(7, 4, &[1, 2, 3, 4]), [7, (4 << 24) | 1, 1, 2, 3]);
    assert_eq!(
        position_data(7, 150, 300, 99, 42),
        [7, 0, (150 << 16) | 300, 99, 42]
    );
    assert_eq!(position_data(7, -1, 2, 0, 0)[2], 0xffff_0002);
    assert_eq!(drop_data(7, 99), [7, 0, 99, 0, 0]);
    assert_eq!(leave_data(7), [7, 0, 0, 0, 0]);
}

#[test]
fn replies_and_versions_parse() {
    assert!(status_accepts([1, 0b11, 0, 0, 5]));
    assert!(!status_accepts([1, 0b10, 0, 0, 0]));
    assert!(finished_accepts([1, 1, 0, 0, 0], 5));
    assert!(!finished_accepts([1, 0, 0, 0, 0], 5));
    assert!(finished_accepts([1, 0, 0, 0, 0], 4));
    assert_eq!(agreed_version(2), None);
    assert_eq!(agreed_version(3), Some(3));
    assert_eq!(agreed_version(5), Some(5));
    assert_eq!(agreed_version(9), Some(5));
    assert_eq!(coordinate(149.6), 150);
    assert_eq!(coordinate(1e9), i16::MAX);
    assert_eq!(coordinate(-1e9), i16::MIN);
}

/// What a scripted target does when the source next waits.
enum Step {
    Answer(Reply),
    /// Says nothing until the wait ends.
    Silent,
    /// Cancels the drag, then says nothing.
    Cancel,
}

struct Scripted {
    steps: VecDeque<Step>,
    sent: Vec<Message>,
    broken: Option<Message>,
    cancel: CancelToken,
}

impl Scripted {
    fn new(steps: Vec<Step>, cancel: &CancelToken) -> Self {
        Self {
            steps: steps.into(),
            sent: Vec::new(),
            broken: None,
            cancel: cancel.clone(),
        }
    }
}

impl XdndPeer for Scripted {
    fn send(&mut self, message: Message) -> bool {
        if self.broken == Some(message) {
            return false;
        }
        self.sent.push(message);
        true
    }

    fn wait(&mut self, deadline: Instant) -> Option<Reply> {
        match self.steps.pop_front() {
            Some(Step::Answer(reply)) => Some(reply),
            Some(Step::Cancel) => {
                self.cancel.cancel();
                None
            }
            Some(Step::Silent) | None => {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                None
            }
        }
    }
}

const QUICK: Limits = Limits {
    status: Duration::from_millis(40),
    decide: Duration::from_millis(120),
    finish: Duration::from_millis(40),
};

fn play(steps: Vec<Step>, broken: Option<Message>) -> (SessionEnd, Vec<Message>) {
    let cancel = CancelToken::new();
    let mut peer = Scripted::new(steps, &cancel);
    peer.broken = broken;
    let end = run_session(&mut peer, QUICK, &cancel);
    (end, peer.sent)
}

fn status(accept: bool) -> Step {
    Step::Answer(Reply::Status { accept })
}

fn finished(accepted: bool) -> Step {
    Step::Answer(Reply::Finished { accepted })
}

use Message::{Drop as DropMsg, Enter, Leave, Position};

#[test]
fn accepted_and_finished_drop_is_dropped() {
    let (end, sent) = play(vec![status(true), finished(true)], None);
    assert_eq!(end, SessionEnd::new(DropVerdict::Dropped, true, true));
    assert_eq!(end.verdict(), DropVerdict::Dropped);
    assert_eq!(sent, vec![Enter, Position, DropMsg]);
}

#[test]
fn refusing_target_is_asked_again_then_left() {
    let refusals = (0..20).map(|_| status(false)).collect();
    let started = Instant::now();
    let (end, sent) = play(refusals, None);
    assert_eq!(end.verdict(), DropVerdict::Rejected);
    assert!(!end.dropped);
    assert!(started.elapsed() >= QUICK.decide);
    assert_eq!(sent.first(), Some(&Enter));
    assert_eq!(sent.last(), Some(&Leave));
    let positions = sent.iter().filter(|m| **m == Position).count();
    assert!(positions >= 2 && positions == sent.len() - 2, "{sent:?}");

    let (end, sent) = play(vec![status(false), status(true), finished(true)], None);
    assert_eq!(end.verdict(), DropVerdict::Dropped);
    assert_eq!(sent, vec![Enter, Position, Position, DropMsg]);
}

#[test]
fn silent_target_is_left_and_rejected() {
    let (end, sent) = play(vec![Step::Silent], None);
    assert_eq!(end, SessionEnd::new(DropVerdict::Rejected, false, false));
    assert_eq!(sent, vec![Enter, Position, Leave]);
}

#[test]
fn stale_finish_before_status_is_ignored() {
    let (end, sent) = play(vec![finished(true), status(true), finished(true)], None);
    assert_eq!(end.verdict(), DropVerdict::Dropped);
    assert_eq!(sent, vec![Enter, Position, DropMsg]);
}

#[test]
fn finish_without_taking_the_files_is_rejected() {
    let (end, _) = play(vec![status(true), status(true), finished(false)], None);
    assert_eq!(end, SessionEnd::new(DropVerdict::Rejected, true, true));
    assert_eq!(end.verdict(), DropVerdict::Rejected);
}

#[test]
fn unfinished_drop_is_indeterminate() {
    let (end, sent) = play(vec![status(true), Step::Silent], None);
    assert_eq!(
        end,
        SessionEnd::new(DropVerdict::Indeterminate, true, false)
    );
    assert_eq!(end.verdict(), DropVerdict::Indeterminate);
    assert_eq!(sent, vec![Enter, Position, DropMsg]);
}

#[test]
fn failed_sends_map_to_their_verdicts() {
    let (end, sent) = play(vec![], Some(Enter));
    assert_eq!(end.verdict(), DropVerdict::Rejected);
    assert!(sent.is_empty());
    let (end, sent) = play(vec![], Some(Position));
    assert_eq!(end.verdict(), DropVerdict::Rejected);
    assert_eq!(sent, vec![Enter, Leave]);
    // The drop may have reached the target, so the caller must not paste a second copy.
    let (end, _) = play(vec![status(true)], Some(DropMsg));
    assert_eq!(end.verdict(), DropVerdict::Indeterminate);
}

#[test]
fn cancels_end_the_drag_as_cancelled() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut peer = Scripted::new(vec![], &cancel);
    let end = run_session(&mut peer, QUICK, &cancel);
    assert_eq!(end.verdict(), DropVerdict::Cancelled);
    assert!(peer.sent.is_empty());

    let cancel = CancelToken::new();
    let mut peer = Scripted::new(vec![Step::Cancel], &cancel);
    let end = run_session(&mut peer, QUICK, &cancel);
    assert_eq!(end.verdict(), DropVerdict::Cancelled);
    assert_eq!(peer.sent, vec![Enter, Position, Leave]);

    // After the drop the target keeps it; the drag still reports the cancel.
    let cancel = CancelToken::new();
    let mut peer = Scripted::new(vec![status(true), Step::Cancel], &cancel);
    let end = run_session(&mut peer, QUICK, &cancel);
    assert_eq!(end, SessionEnd::new(DropVerdict::Cancelled, true, false));
    assert_eq!(end.verdict(), DropVerdict::Cancelled);
    assert_eq!(peer.sent, vec![Enter, Position, DropMsg]);
}

// Live drags on a private Xvfb, against a small XDND target written here.

/// A private Xvfb, killed when dropped.
struct Xvfb {
    name: String,
    server: Child,
}

impl Xvfb {
    fn start() -> Option<Xvfb> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = 900 + (std::process::id() % 100) * 8;
        for _ in 0..8 {
            let number = base + NEXT.fetch_add(1, Ordering::SeqCst) % 8;
            if Path::new(&format!("/tmp/.X{number}-lock")).exists() {
                continue;
            }
            let name = format!(":{number}");
            let Ok(server) = Command::new("Xvfb")
                .args([
                    &name,
                    "-screen",
                    "0",
                    "640x480x24",
                    "-nolisten",
                    "tcp",
                    "-noreset",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                eprintln!("Xvfb is not installed: test skipped");
                return None;
            };
            let mut display = Xvfb { name, server };
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = display.server.try_wait() {
                    break;
                }
                if x11rb::connect(Some(&display.name)).is_ok() {
                    return Some(display);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        eprintln!("Xvfb did not start: test skipped");
        None
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// How the test target behaves.
#[derive(Clone, Copy, PartialEq)]
enum Manner {
    /// Accepts, reads the files and finishes.
    Take,
    /// Refuses every position.
    Refuse,
    /// Accepts and reads the files, but finishes only after this long.
    FinishLate(Duration),
}

/// What the test target saw.
#[derive(Debug, Default)]
struct Seen {
    messages: Vec<&'static str>,
    point: Option<(i16, i16)>,
    named: Option<Window>,
    types: Vec<String>,
    data: Option<Vec<u8>>,
}

fn atom(conn: &RustConnection, name: &str) -> Atom {
    conn.intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

fn atom_name(conn: &RustConnection, atom: Atom) -> String {
    let reply = conn.get_atom_name(atom).unwrap().reply().unwrap();
    String::from_utf8_lossy(&reply.name).into_owned()
}

/// Maps a 200x200 window at (100, 100) that takes drops, on its own connection and thread;
/// with `proxied` the window only names a hidden proxy that takes the messages. The thread
/// ends after a leave or a finished drop and returns what it saw.
fn spawn_target(
    display: &str,
    manner: Manner,
    proxied: bool,
) -> (Window, std::thread::JoinHandle<Seen>) {
    let (conn, screen_num) = x11rb::connect(Some(display)).unwrap();
    let root = conn.setup().roots[screen_num].root;
    let window = conn.generate_id().unwrap();
    conn.create_window(
        0,
        window,
        root,
        100,
        100,
        200,
        200,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    let aware = atom(&conn, "XdndAware");
    let proxy_atom = atom(&conn, "XdndProxy");
    let listener = if proxied {
        let proxy = conn.generate_id().unwrap();
        conn.create_window(
            0,
            proxy,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap();
        for on in [window, proxy] {
            conn.change_property32(
                PropMode::REPLACE,
                on,
                proxy_atom,
                AtomEnum::WINDOW,
                &[proxy],
            )
            .unwrap();
        }
        proxy
    } else {
        window
    };
    conn.change_property32(PropMode::REPLACE, listener, aware, AtomEnum::ATOM, &[5])
        .unwrap();
    conn.map_window(window).unwrap();
    conn.configure_window(
        window,
        &x11rb::protocol::xproto::ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
    )
    .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();

    let thread = std::thread::spawn(move || {
        let names = [
            "XdndEnter",
            "XdndPosition",
            "XdndLeave",
            "XdndDrop",
            "XdndStatus",
            "XdndFinished",
            "XdndSelection",
            "XdndActionCopy",
            "text/uri-list",
            "POLTER_TEST_DROP",
        ];
        let a: Vec<Atom> = names.iter().map(|n| atom(&conn, n)).collect();
        let (enter, position, leave, drop, status, finished, selection, copy, uris, prop) =
            (a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9]);
        let mut seen = Seen::default();
        let mut source = NONE;
        let reply = |source: Window, kind: Atom, data: [u32; 5]| {
            let event = ClientMessageEvent::new(32, source, kind, data);
            conn.send_event(false, source, EventMask::NO_EVENT, event)
                .unwrap();
            conn.flush().unwrap();
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let Some(event) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let Event::ClientMessage(message) = event else {
                continue;
            };
            let data = message.data.as_data32();
            seen.named = Some(message.window);
            if message.type_ == enter {
                seen.messages.push("enter");
                source = data[0];
                seen.types = data[2..]
                    .iter()
                    .filter(|t| **t != NONE)
                    .map(|t| atom_name(&conn, *t))
                    .collect();
            } else if message.type_ == position {
                seen.messages.push("position");
                seen.point = Some(((data[2] >> 16) as i16, (data[2] & 0xffff) as i16));
                let take = manner != Manner::Refuse;
                let action = if take { copy } else { NONE };
                reply(source, status, [window, u32::from(take), 0, 0, action]);
            } else if message.type_ == leave {
                seen.messages.push("leave");
                break;
            } else if message.type_ == drop {
                seen.messages.push("drop");
                conn.convert_selection(listener, selection, uris, prop, data[2])
                    .unwrap();
                conn.flush().unwrap();
                let until = Instant::now() + Duration::from_secs(5);
                while Instant::now() < until {
                    match conn.poll_for_event().unwrap() {
                        Some(Event::SelectionNotify(n)) if n.property != NONE => {
                            let value = conn
                                .get_property(true, listener, prop, AtomEnum::ANY, 0, 1 << 20)
                                .unwrap()
                                .reply()
                                .unwrap()
                                .value;
                            seen.data = Some(value);
                            break;
                        }
                        Some(Event::SelectionNotify(_)) => break,
                        _ => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
                if let Manner::FinishLate(after) = manner {
                    std::thread::sleep(after);
                }
                reply(source, finished, [window, 1, copy, 0, 0]);
                // A round trip, so closing the connection cannot lose the message.
                conn.get_input_focus().unwrap().reply().unwrap();
                break;
            }
        }
        seen
    });
    (window, thread)
}

fn files() -> Vec<PathBuf> {
    vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/Tải về")]
}

fn at(x: f64, y: f64) -> DragLayout {
    let point = CGPoint::new(x, y);
    DragLayout {
        dest_quartz: point,
        origin_quartz: point,
        glide_points: vec![point],
        panel_rect_appkit: CGRect::ZERO,
    }
}

/// Whether anything still owns `XdndSelection` on the display.
fn selection_owned(display: &str) -> bool {
    let (conn, _) = x11rb::connect(Some(display)).unwrap();
    let selection = atom(&conn, "XdndSelection");
    conn.get_selection_owner(selection)
        .unwrap()
        .reply()
        .unwrap()
        .owner
        != NONE
}

#[test]
fn live_drag_reaches_xdnd_targets() {
    let Some(x) = Xvfb::start() else {
        return;
    };
    let cancel = CancelToken::new();
    let wanted = uri_list(&files()).into_bytes();

    // A target that takes the files; nothing takes them outside it.
    let (window, target) = spawn_target(&x.name, Manner::Take, false);
    let report = drag_files_on(Some(&x.name), &files(), &at(20.0, 20.0), 0.5, &cancel);
    assert_eq!(report.outcome, DropVerdict::Rejected);
    let report = drag_files_on(Some(&x.name), &files(), &at(150.4, 220.0), 2.0, &cancel);
    assert_eq!(report.outcome, DropVerdict::Dropped);
    assert!(report.when_drag_settles.is_none());
    let seen = target.join().unwrap();
    assert_eq!(seen.messages, vec!["enter", "position", "drop"]);
    assert_eq!(seen.point, Some((150, 220)));
    assert_eq!(seen.named, Some(window));
    assert_eq!(seen.types, vec!["text/uri-list".to_string()]);
    assert_eq!(seen.data.as_deref(), Some(&wanted[..]));
    assert!(!selection_owned(&x.name));

    // A target that refuses gets a leave.
    let (_, target) = spawn_target(&x.name, Manner::Refuse, false);
    let report = drag_files_on(Some(&x.name), &files(), &at(150.0, 150.0), 2.0, &cancel);
    assert_eq!(report.outcome, DropVerdict::Rejected);
    let seen = target.join().unwrap();
    assert_eq!(seen.messages.first(), Some(&"enter"));
    assert_eq!(seen.messages.last(), Some(&"leave"));
    assert!(seen.messages.iter().filter(|m| **m == "position").count() >= 2);
    assert!(!seen.messages.contains(&"drop"));
    assert_eq!(seen.data, None);

    // A window that hands its drops to a proxy is still the one named.
    let (window, target) = spawn_target(&x.name, Manner::Take, true);
    let report = drag_files_on(Some(&x.name), &files(), &at(120.0, 130.0), 2.0, &cancel);
    assert_eq!(report.outcome, DropVerdict::Dropped);
    let seen = target.join().unwrap();
    assert_eq!(seen.messages, vec!["enter", "position", "drop"]);
    assert_eq!(seen.named, Some(window));
    assert_eq!(seen.data.as_deref(), Some(&wanted[..]));
}

#[test]
fn live_drop_not_finished_in_time_is_indeterminate_and_settles_later() {
    let Some(x) = Xvfb::start() else {
        return;
    };
    let cancel = CancelToken::new();
    let (_, target) = spawn_target(
        &x.name,
        Manner::FinishLate(Duration::from_millis(1500)),
        false,
    );
    let report = drag_files_on(Some(&x.name), &files(), &at(200.0, 200.0), 0.3, &cancel);
    assert_eq!(report.outcome, DropVerdict::Indeterminate);
    let register = report.when_drag_settles.expect("a live drop settles later");
    let (tx, rx) = mpsc::channel();
    register(Box::new(move || {
        let _ = tx.send(());
    }));
    assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok());
    let seen = target.join().unwrap();
    assert_eq!(seen.messages, vec!["enter", "position", "drop"]);
    assert_eq!(seen.data.as_deref(), Some(uri_list(&files()).as_bytes()));
    assert!(!selection_owned(&x.name));
}
