//! Input and clipboard against real windows of this process: an EDIT control and a window that
//! records the mouse and key messages Windows delivers to it. Run one at a time
//! (`--test-threads=1`): they share the foreground and the cursor.
#![cfg(target_os = "windows")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use polter_win_system::display::{make_dpi_aware, monitors, virtual_screen};
use polter_win_system::input::{Button, Injector, Scroll};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, VK_LSHIFT, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static SERIAL: Mutex<()> = Mutex::new(());
static LOG: Mutex<Vec<(u32, usize, isize)>> = Mutex::new(Vec::new());
static EDIT: AtomicUsize = AtomicUsize::new(0);

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn record_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let interesting = matches!(
        msg,
        WM_MOUSEMOVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_SYSKEYDOWN
            | WM_SYSKEYUP
            | WM_CHAR
    );
    if interesting {
        LOG.lock().unwrap().push((msg, wparam, lparam));
    }
    if msg == WM_SIZE {
        let edit = EDIT.load(Ordering::SeqCst);
        if edit != 0 {
            // SAFETY: our child window, resized to fill the parent.
            unsafe {
                MoveWindow(
                    edit as HWND,
                    0,
                    0,
                    (lparam & 0xFFFF) as i32,
                    ((lparam >> 16) & 0xFFFF) as i32,
                    1,
                )
            };
        }
    }
    // SAFETY: default handling with the arguments we were given.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A full-screen top-level window on its own thread, with an EDIT child when `with_edit`.
struct TestWindow {
    hwnd: usize,
    edit: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestWindow {
    fn open(with_edit: bool) -> TestWindow {
        LOG.lock().unwrap().clear();
        EDIT.store(0, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            make_dpi_aware();
            let class = wide("PolterLiveTest");
            // SAFETY: test window with our procedure; message loop until WM_QUIT.
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(record_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassExW(&wc);
                let v = virtual_screen();
                let primary = &monitors()[0];
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST,
                    class.as_ptr(),
                    wide("live test").as_ptr(),
                    WS_POPUP | WS_VISIBLE,
                    primary.rect.left,
                    primary.rect.top,
                    primary.rect.width(),
                    primary.rect.height(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                let _ = v;
                let mut edit = std::ptr::null_mut();
                if with_edit {
                    edit = CreateWindowExW(
                        0,
                        wide("EDIT").as_ptr(),
                        wide("").as_ptr(),
                        WS_CHILD
                            | WS_VISIBLE
                            | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
                        0,
                        0,
                        primary.rect.width(),
                        primary.rect.height(),
                        hwnd,
                        std::ptr::null_mut(),
                        instance,
                        std::ptr::null(),
                    );
                    SendMessageW(edit, 0x00C5 /* EM_SETLIMITTEXT */, 1 << 20, 0);
                    EDIT.store(edit as usize, Ordering::SeqCst);
                }
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
                if !edit.is_null() {
                    SetFocus(edit);
                } else {
                    SetFocus(hwnd);
                }
                let _ = tx.send((hwnd as usize, edit as usize));
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                DestroyWindow(hwnd);
                UnregisterClassW(class.as_ptr(), instance);
            }
        });
        let (hwnd, edit) = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        TestWindow {
            hwnd,
            edit,
            thread: Some(thread),
        }
    }

    fn text(&self) -> String {
        let mut buf = vec![0u16; 1 << 16];
        // SAFETY: our edit window; buffer length passed.
        let n = unsafe { GetWindowTextW(self.edit as HWND, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn clear(&self) {
        let empty = wide("");
        // SAFETY: our edit window; NUL-terminated text.
        unsafe { SetWindowTextW(self.edit as HWND, empty.as_ptr()) };
    }

    /// Waits until the edit holds `want`, or its text stops changing for a while.
    fn wait_text(&self, want: &str) -> String {
        let mut last = String::new();
        let mut since = Instant::now();
        let start = Instant::now();
        loop {
            let now = self.text();
            if now == want {
                return now;
            }
            if now != last {
                last = now;
                since = Instant::now();
            } else if since.elapsed() > Duration::from_secs(3)
                || start.elapsed() > Duration::from_secs(60)
            {
                return last;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: our window; WM_QUIT ends its thread's loop.
        unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) };
        if let Some(t) = self.thread.take() {
            let tid = unsafe { GetWindowThreadProcessId(self.hwnd as HWND, std::ptr::null_mut()) };
            // SAFETY: posting WM_QUIT to the window's thread.
            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
            let _ = t.join();
        }
    }
}

/// A small deterministic random source.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

const WORDS: &[&str] = &[
    "Tiếng",
    "Việt",
    "người",
    "đường",
    "phở",
    "cảm ơn",
    "xin chào",
    "Hà Nội",
    "thành phố",
    "Hồ Chí Minh",
    "nghiêng",
    "khuỷu",
    "ưỡn",
    "giữa",
    "Đặng",
    "Nguyễn",
    "quyển",
    "thuở",
    "ngoằn ngoèo",
    "trưởng",
    "Ưu tiên",
    "ỷ lại",
    "kỹ thuật",
    "chuyện",
    "bánh mì",
    "cà phê sữa đá",
    "hẹn gặp lại",
    "được",
    "ĐẸP",
    "Ổn",
    "Ằ Ẳ Ẵ Ặ",
    "ữ ự ừ ứ ử",
    "ỡ ợ ờ ớ ở",
    "ẽ ẹ ề ế ể ễ ệ",
    "ỏ ọ ồ ố ổ ỗ ộ",
    "khoẻ",
    "hoà",
    "thuý",
    "e\u{301}",
    "a\u{323}\u{302}",
    "😀",
    "🇻🇳",
    "𝔸",
];
/// Precomposed one-unit letters used for typos that are then deleted with Backspace.
const TYPOS: &[char] = &['ơ', 'ư', 'â', 'ê', 'ô', 'đ', 'ă', 'x', 'q'];

enum Op {
    Text(String),
    Backspace,
}

/// Operations like a phone keyboard sends them (short text bursts, typos fixed with Backspace),
/// and the text they must leave.
fn script(seed: u64, min_chars: usize) -> (Vec<Op>, String) {
    let mut rng = Lcg(seed);
    let mut ops = Vec::new();
    let mut expect = String::new();
    while expect.chars().count() < min_chars {
        let mut chunk = String::new();
        for _ in 0..=rng.below(3) {
            chunk.push_str(WORDS[rng.below(WORDS.len() as u32) as usize]);
            chunk.push(if rng.below(12) == 0 { '\n' } else { ' ' });
        }
        // Phones send text in pieces of a few characters at a time.
        let chars: Vec<char> = chunk.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let n = (1 + rng.below(8) as usize).min(chars.len() - i);
            // Splitting inside a grapheme is fine: only the order of units matters.
            let end = i + n;
            ops.push(Op::Text(chars[i..end].iter().collect()));
            i = end;
        }
        expect.push_str(&chunk);
        if rng.below(4) == 0 {
            let k = 1 + rng.below(3) as usize;
            let typo: String = (0..k)
                .map(|_| TYPOS[rng.below(TYPOS.len() as u32) as usize])
                .collect();
            ops.push(Op::Text(typo));
            for _ in 0..k {
                ops.push(Op::Backspace);
            }
        }
    }
    (ops, expect)
}

fn first_difference(a: &str, b: &str) -> String {
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let at = ac
        .iter()
        .zip(&bc)
        .position(|(x, y)| x != y)
        .unwrap_or(ac.len().min(bc.len()));
    let from = at.saturating_sub(10);
    format!(
        "at char {at}: want {:?}, got {:?} (lengths {} / {})",
        ac[from..(at + 10).min(ac.len())].iter().collect::<String>(),
        bc[from..(at + 10).min(bc.len())].iter().collect::<String>(),
        ac.len(),
        bc.len()
    )
}

#[test]
fn vietnamese_text_arrives_exactly() {
    let _s = serial();
    make_dpi_aware();
    let w = TestWindow::open(true);
    let rounds: u64 = std::env::var("POLTER_TYPING_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    let mut failures = 0;
    let mut total_chars = 0usize;
    let start = Instant::now();
    for round in 0..rounds {
        w.clear();
        let (ops, expect) = script(round + 1, 2000);
        let expect_crlf = expect.replace('\n', "\r\n");
        let mut inj = Injector::new();
        for op in &ops {
            match op {
                Op::Text(t) => inj.text(t).expect("text"),
                Op::Backspace => {
                    inj.key("Backspace", true).expect("key");
                    inj.key("Backspace", false).expect("key");
                }
            }
        }
        drop(inj);
        let got = w.wait_text(&expect_crlf);
        total_chars += expect.chars().count();
        if got != expect_crlf {
            failures += 1;
            eprintln!("round {round}: {}", first_difference(&expect_crlf, &got));
        }
    }
    eprintln!(
        "typing: {rounds} rounds, {total_chars} characters, {failures} failed rounds, {:.1}s",
        start.elapsed().as_secs_f64()
    );
    assert_eq!(failures, 0);
}

#[test]
fn scan_code_keys_with_shift_and_extended_arrows() {
    let _s = serial();
    let w = TestWindow::open(true);
    let mut inj = Injector::new();
    let tap = |inj: &mut Injector, code: &str| {
        assert_eq!(inj.key(code, true), Ok(true));
        assert_eq!(inj.key(code, false), Ok(true));
    };
    // The test prefix keeps a US layout, so scan codes give US letters.
    for c in ["KeyA", "KeyB", "KeyC"] {
        tap(&mut inj, c);
    }
    tap(&mut inj, "ArrowLeft");
    inj.key("ShiftLeft", true).unwrap();
    tap(&mut inj, "KeyX");
    inj.key("ShiftLeft", false).unwrap();
    tap(&mut inj, "End");
    tap(&mut inj, "Digit1");
    tap(&mut inj, "Space");
    // Numpad digits depend on Num Lock; the operator keys do not.
    tap(&mut inj, "NumpadAdd");
    assert_eq!(w.wait_text("abXc1 +"), "abXc1 +");
    drop(w);

    // The recording window sees the scan code and the extended bit Windows reports.
    let _w = TestWindow::open(false);
    LOG.lock().unwrap().clear();
    tap(&mut inj, "ArrowLeft");
    tap(&mut inj, "Numpad4");
    tap(&mut inj, "ControlRight");
    std::thread::sleep(Duration::from_millis(300));
    let downs: Vec<(usize, u32, bool)> = LOG
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.0 == WM_KEYDOWN)
        .map(|m| (m.1, ((m.2 >> 16) & 0xFF) as u32, (m.2 >> 24) & 1 == 1))
        .collect();
    eprintln!("key downs (vk, scan, extended): {downs:x?}");
    assert_eq!(downs.len(), 3, "{downs:x?}");
    assert_eq!((downs[0].1, downs[0].2), (0x4B, true), "ArrowLeft");
    assert_eq!(downs[0].0, 0x25, "VK_LEFT");
    assert_eq!((downs[1].1, downs[1].2), (0x4B, false), "Numpad4");
    assert_eq!((downs[2].1, downs[2].2), (0x1D, true), "ControlRight");

    // A session that ends with keys held releases them.
    inj.key("ShiftLeft", true).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // SAFETY: plain state query.
    let held = unsafe { GetAsyncKeyState(VK_SHIFT as i32) } as u16 & 0x8000 != 0;
    assert!(held, "Shift is down while held");
    drop(inj);
    std::thread::sleep(Duration::from_millis(100));
    // SAFETY: plain state queries.
    let (any, left) = unsafe {
        (
            GetAsyncKeyState(VK_SHIFT as i32),
            GetAsyncKeyState(VK_LSHIFT as i32),
        )
    };
    assert!(
        any as u16 & 0x8000 == 0 && left as u16 & 0x8000 == 0,
        "Shift released on drop"
    );
}

fn cursor() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: valid out pointer.
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

#[test]
fn pointer_lands_on_exact_pixels() {
    let _s = serial();
    make_dpi_aware();
    let mut inj = Injector::new();
    let v = virtual_screen();
    eprintln!("virtual screen {v:?}, monitors {:?}", monitors());
    let mut misses = Vec::new();
    let mut checked = 0;
    for m in monitors() {
        let r = m.rect;
        let xs = [
            r.left,
            r.left + 1,
            r.left + r.width() / 3,
            r.left + r.width() / 2,
            r.right - 2,
            r.right - 1,
        ];
        let ys = [
            r.top,
            r.top + 1,
            r.top + r.height() / 2,
            r.bottom - 2,
            r.bottom - 1,
        ];
        for &x in &xs {
            for &y in &ys {
                inj.move_to_pixel(x, y).unwrap();
                checked += 1;
                let got = cursor();
                if got != (x, y) {
                    misses.push(((x, y), got));
                }
            }
        }
        inj.move_to(&m, 0.0, 0.0).unwrap();
        assert_eq!(cursor(), (r.left, r.top));
        inj.move_to(&m, 1.0, 1.0).unwrap();
        assert_eq!(cursor(), (r.right - 1, r.bottom - 1));
    }
    eprintln!(
        "pointer: {checked} points, {} off: {misses:?}",
        misses.len()
    );
    assert!(misses.is_empty());
}

#[test]
fn clicks_drag_double_click_and_wheel_reach_the_window() {
    let _s = serial();
    make_dpi_aware();
    let _w = TestWindow::open(false);
    let m = monitors().remove(0);
    let mut inj = Injector::new();
    inj.move_to(&m, 0.25, 0.25).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    LOG.lock().unwrap().clear();
    // Drag.
    inj.button(Button::Left, true).unwrap();
    for i in 1..=10 {
        inj.move_to(&m, 0.25 + 0.02 * f64::from(i), 0.25).unwrap();
        std::thread::sleep(Duration::from_millis(16));
    }
    inj.button(Button::Left, false).unwrap();
    // Double click, after the double-click time has passed since the drag.
    std::thread::sleep(Duration::from_millis(700));
    for _ in 0..2 {
        inj.button(Button::Left, true).unwrap();
        inj.button(Button::Left, false).unwrap();
    }
    inj.button(Button::Right, true).unwrap();
    inj.button(Button::Right, false).unwrap();
    inj.button(Button::Back, true).unwrap();
    inj.button(Button::Back, false).unwrap();
    inj.scroll(Scroll::Steps { dx: 0, dy: 1 }).unwrap();
    inj.scroll(Scroll::Smooth { dx: 0.0, dy: -30.5 }).unwrap();
    inj.scroll(Scroll::Smooth { dx: 0.0, dy: -0.5 }).unwrap();
    inj.scroll(Scroll::Steps { dx: 2, dy: 0 }).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let log = LOG.lock().unwrap().clone();
    let kinds: Vec<u32> = log
        .iter()
        .map(|m| m.0)
        .filter(|&k| k != WM_MOUSEMOVE)
        .collect();
    eprintln!("mouse messages: {kinds:x?}");
    // Windows merges pending moves, so only some arrive; each with the button held, and the
    // release lands where the drag ended.
    let dragging_moves = log
        .iter()
        .filter(|m| m.0 == WM_MOUSEMOVE && m.1 & 0x0001 /* MK_LBUTTON */ != 0)
        .count();
    assert!(
        dragging_moves >= 2,
        "moves with the button held: {dragging_moves}"
    );
    let (end_x, end_y) = polter_win_system::input::pixel_in(&m.rect, 0.45, 0.25);
    let up = log.iter().find(|m| m.0 == WM_LBUTTONUP).unwrap();
    let at = (
        (up.2 & 0xFFFF) as i16 as i32 + m.rect.left,
        ((up.2 >> 16) & 0xFFFF) as i16 as i32 + m.rect.top,
    );
    assert_eq!(at, (end_x, end_y), "drag end");
    assert_eq!(
        kinds,
        vec![
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_LBUTTONDBLCLK,
            WM_LBUTTONUP,
            WM_RBUTTONDOWN,
            WM_RBUTTONUP,
            WM_XBUTTONDOWN,
            WM_XBUTTONUP,
            WM_MOUSEWHEEL,
            WM_MOUSEWHEEL,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
        ]
    );
    let wheels: Vec<i16> = log
        .iter()
        .filter(|m| m.0 == WM_MOUSEWHEEL || m.0 == WM_MOUSEHWHEEL)
        .map(|m| (m.1 >> 16) as u16 as i16)
        .collect();
    // Down one notch, then 30.5 + 0.5 pixels up (the half pixels add up), then right two notches.
    assert_eq!(wheels, vec![-120, 30, 1, 240]);
    let xb = log.iter().find(|m| m.0 == WM_XBUTTONDOWN).unwrap();
    assert_eq!((xb.1 >> 16) as u16, XBUTTON1);
    assert!(!inj.holds_anything());
}

#[test]
fn clipboard_round_trips_and_change_notices() {
    use polter_win_system::clipboard::Clipboard;
    use std::sync::Arc;
    let _s = serial();
    let seen_a = Arc::new(Mutex::new(Vec::<u32>::new()));
    let seen_b = Arc::new(Mutex::new(Vec::<u32>::new()));
    let (sa, sb) = (seen_a.clone(), seen_b.clone());
    let a = Clipboard::new(Some(Box::new(move |s| sa.lock().unwrap().push(s)))).unwrap();
    let b = Clipboard::new(Some(Box::new(move |s| sb.lock().unwrap().push(s)))).unwrap();
    let settle = || std::thread::sleep(Duration::from_millis(400));

    let text = "Tiếng Việt\nline 2 😀\n";
    a.set_text(text).unwrap();
    settle();
    assert_eq!(b.text().unwrap().as_deref(), Some(text));
    assert_eq!(a.text().unwrap().as_deref(), Some(text));
    eprintln!(
        "sequence now {}, a saw {:?}, b saw {:?}",
        polter_win_system::clipboard::sequence_number(),
        seen_a.lock().unwrap(),
        seen_b.lock().unwrap()
    );
    assert!(seen_a.lock().unwrap().is_empty(), "own write must not echo");
    assert_eq!(seen_b.lock().unwrap().len(), 1, "the other window hears it");

    b.set_content(Some("<b>đậm</b> <i>nghiêng</i>"), Some("đậm nghiêng"))
        .unwrap();
    settle();
    let c = a.contents().unwrap();
    assert_eq!(c.html.as_deref(), Some("<b>đậm</b> <i>nghiêng</i>"));
    assert_eq!(c.text.as_deref(), Some("đậm nghiêng"));
    assert_eq!(seen_a.lock().unwrap().len(), 1);
    assert_eq!(seen_b.lock().unwrap().len(), 1);

    let dir = std::env::temp_dir().join("polter-clip-files");
    std::fs::create_dir_all(&dir).unwrap();
    let files = vec![dir.join("Ảnh 1.jpg"), dir.join("báo cáo.pdf")];
    for f in &files {
        std::fs::write(f, b"x").unwrap();
    }
    a.set_files(&files).unwrap();
    settle();
    assert_eq!(b.files().unwrap(), files);

    // 5 MB of mixed text, both ways, timed.
    let unit = "Xin chào thế giới 😀 — ";
    let big: String = unit.repeat(5 * 1024 * 1024 / unit.len() + 1);
    assert!(big.len() >= 5 * 1024 * 1024);
    let t = Instant::now();
    a.set_text(&big).unwrap();
    let back = b.text().unwrap().unwrap();
    eprintln!("clipboard: 5 MB round trip in {:?}", t.elapsed());
    assert_eq!(back.len(), big.len());
    assert!(back == big);
    let big_html = format!("<p>{}</p>", "ệ".repeat(2 * 1024 * 1024));
    b.set_content(Some(&big_html), None).unwrap();
    assert_eq!(a.html().unwrap().as_deref(), Some(big_html.as_str()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clipboard_waits_for_another_holder() {
    use polter_win_system::clipboard::{Clipboard, ClipboardError};
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
    let _s = serial();
    let clip = Clipboard::new(None).unwrap();
    let hold = |ms: u64| {
        let (tx, rx) = mpsc::channel();
        let t = std::thread::spawn(move || {
            // SAFETY: open and close on this thread.
            unsafe { assert!(OpenClipboard(std::ptr::null_mut()) != 0) };
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(ms));
            // SAFETY: opened above on this thread.
            unsafe { CloseClipboard() };
        });
        rx.recv().unwrap();
        t
    };
    let holder = hold(300);
    let t = Instant::now();
    clip.set_text("after the wait").unwrap();
    let waited = t.elapsed();
    holder.join().unwrap();
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert_eq!(clip.text().unwrap().as_deref(), Some("after the wait"));
    let holder = hold(3000);
    assert!(matches!(clip.set_text("never"), Err(ClipboardError::Busy)));
    holder.join().unwrap();
    assert_eq!(clip.text().unwrap().as_deref(), Some("after the wait"));
}

/// Needs a real console: under Wine without a terminal `GenerateConsoleCtrlEvent` fails, so this
/// runs only when asked (`--ignored`) on a Windows machine.
#[test]
#[ignore]
fn ctrl_break_stops_a_console_program_cleanly() {
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Console::{
        AllocConsole, GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT,
    };
    use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
    let exe = std::env::current_exe().unwrap();
    let probe = exe
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("stop_probe.exe");
    assert!(probe.is_file(), "{probe:?}");
    // The test runner may have no console; the child shares this one.
    // SAFETY: plain call; fails harmlessly when a console is already attached.
    let alloc = unsafe { AllocConsole() };
    eprintln!("AllocConsole: {alloc}");
    let mut child = std::process::Command::new(&probe)
        .stdout(std::process::Stdio::piped())
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");
    // SAFETY: sends Ctrl+Break to the child's own process group.
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) };
    eprintln!("GenerateConsoleCtrlEvent: {sent}");
    line.clear();
    out.read_line(&mut line).unwrap();
    let status = child.wait().unwrap();
    eprintln!("probe said {:?}, exit {status:?}", line.trim());
    assert_eq!(line.trim(), "stop: Some(Interrupt)");
    assert!(status.success());
}
