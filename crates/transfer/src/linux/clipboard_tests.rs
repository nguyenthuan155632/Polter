use super::*;
use crate::linux::backend::Listener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A clipboard in memory; `set_by_other` plays another program.
#[derive(Default)]
struct Memory {
    offer: Mutex<Offer>,
    listener: Mutex<Option<Listener>>,
}

impl Memory {
    fn set_by_other(&self, offer: Offer) {
        *lock(&self.offer) = offer;
        let listener = lock(&self.listener).clone();
        if let Some(l) = listener {
            l();
        }
    }
}

impl ClipboardBackend for Memory {
    fn types(&self) -> Result<Vec<String>, String> {
        Ok(lock(&self.offer).iter().map(|(t, _)| t.clone()).collect())
    }
    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        match lock(&self.offer).iter().find(|(t, _)| t == name) {
            Some((_, d)) if d.len() > limit => Err(ReadError::TooLarge),
            Some((_, d)) => Ok(Some(d.as_ref().clone())),
            None => Ok(None),
        }
    }
    fn write(&self, offer: Offer) -> Result<(), String> {
        *lock(&self.offer) = offer;
        Ok(())
    }
    fn set_listener(&self, listener: Option<Listener>) {
        *lock(&self.listener) = listener;
    }
}

fn entry(name: &str, data: &[u8]) -> (String, Arc<Vec<u8>>) {
    (name.to_string(), Arc::new(data.to_vec()))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("polter-clip-{tag}-{}", paths::new_uuid_string()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sync_with_memory() -> (ClipboardSync, Arc<Memory>, mpsc::Receiver<String>) {
    let memory = Arc::new(Memory::default());
    let transfer = PlatformTransfer::with_clipboard_dir(temp_dir("staging"));
    let sync = ClipboardSync::with_parts(transfer, Some(memory.clone()), None);
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    sync.set_on_clipboard_event(Some(Box::new(move |json: &str| {
        let _ = lock(&tx).send(json.to_string());
    })));
    sync.set_watching(true);
    (sync, memory, rx)
}

fn next(rx: &mpsc::Receiver<String>) -> Option<String> {
    rx.recv_timeout(Duration::from_secs(2)).ok()
}

#[test]
fn foreign_text_is_announced_and_own_writes_are_not() {
    let (sync, memory, rx) = sync_with_memory();
    sync.put_text("from the viewer").unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_millis(200)).ok(), None);
    assert_eq!(sync.clipboard_text(), "from the viewer");
    memory.set_by_other(vec![entry(
        "UTF8_STRING",
        "Xin chào, tiếng Việt".as_bytes(),
    )]);
    assert_eq!(
        next(&rx).as_deref(),
        Some("{\"type\":\"clipboard-text\",\"text\":\"Xin chào, tiếng Việt\"}")
    );
    sync.set_watching(false);
    memory.set_by_other(vec![entry("UTF8_STRING", b"unseen")]);
    assert_eq!(rx.recv_timeout(Duration::from_millis(200)).ok(), None);
    assert!(!sync.is_watching());
}

#[test]
fn copied_files_images_markup_and_sizes() {
    let (sync, memory, rx) = sync_with_memory();
    let dir = temp_dir("files");
    let file = dir.join("bản báo cáo.pdf");
    std::fs::write(&file, b"%PDF-1.4").unwrap();
    memory.set_by_other(vec![
        entry(
            "x-special/gnome-copied-files",
            files::gnome_files(std::slice::from_ref(&file)).as_bytes(),
        ),
        entry("UTF8_STRING", file.to_string_lossy().as_bytes()),
    ]);
    let json = next(&rx).unwrap();
    assert!(
        json.starts_with(
            "{\"type\":\"clipboard-file\",\"name\":\"bản báo cáo.pdf\",\"size\":8,\"token\":\""
        ),
        "{json}"
    );
    let token = json
        .rsplit("\"token\":\"")
        .next()
        .unwrap()
        .trim_end_matches("\"}");
    assert_eq!(sync.download(token).unwrap().path, file);

    memory.set_by_other(vec![entry("image/png", b"\x89PNG"), entry("TARGETS", b"")]);
    assert_eq!(next(&rx).as_deref(), Some("{\"type\":\"clipboard-rich\"}"));
    memory.set_by_other(vec![
        entry("text/html", b"<p>a<img src=x></p>"),
        entry("UTF8_STRING", b"a"),
    ]);
    assert_eq!(next(&rx).as_deref(), Some("{\"type\":\"clipboard-rich\"}"));
    memory.set_by_other(vec![
        entry("text/html", b"<b>bold</b>"),
        entry("UTF8_STRING", b"bold"),
    ]);
    assert_eq!(
        next(&rx).as_deref(),
        Some("{\"type\":\"clipboard-text\",\"text\":\"bold\"}")
    );
    let big = "x".repeat(MAX_INLINE_EVENT_TEXT_BYTES + 1);
    memory.set_by_other(vec![entry("text/plain;charset=utf-8", big.as_bytes())]);
    assert_eq!(
        next(&rx).as_deref(),
        Some("{\"type\":\"clipboard-text\",\"fetch\":true}")
    );
    let huge = "y".repeat(CLIPBOARD_TEXT_LIMIT + 1);
    memory.set_by_other(vec![entry("UTF8_STRING", huge.as_bytes())]);
    memory.set_by_other(vec![entry("STRING", b"caf\xe9")]);
    assert_eq!(
        next(&rx).as_deref(),
        Some("{\"type\":\"clipboard-text\",\"text\":\"café\"}")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn writes_offer_text_html_and_file_lists() {
    let (sync, memory, _rx) = sync_with_memory();
    sync.set_clipboard_content(Some("plain"), Some("<i>rich</i>"))
        .unwrap();
    let types = memory.types().unwrap();
    for t in [
        "text/html",
        "UTF8_STRING",
        "text/plain;charset=utf-8",
        "STRING",
        "TEXT",
    ] {
        assert!(types.iter().any(|x| x == t), "{t} missing from {types:?}");
    }
    let too_big = "z".repeat(CLIPBOARD_TEXT_LIMIT + 1);
    assert_eq!(sync.put_text(&too_big).unwrap_err().status, 413);

    let staging = sync.inner.transfer.clipboard_dir().to_path_buf();
    std::fs::write(staging.join("photo.PNG"), b"\x89PNG data").unwrap();
    std::fs::write(staging.join("notes.txt"), b"n").unwrap();
    sync.set_clipboard_files(&["photo.PNG".into()]).unwrap();
    assert_eq!(
        memory.read("image/png", 100).unwrap().unwrap(),
        b"\x89PNG data".to_vec()
    );
    let uris = memory.read("text/uri-list", 4096).unwrap().unwrap();
    assert_eq!(
        String::from_utf8(uris).unwrap(),
        files::uri_list(&[staging.join("photo.PNG")])
    );
    sync.set_clipboard_files(&["photo.PNG".into(), "notes.txt".into()])
        .unwrap();
    assert!(memory.read("image/png", 100).unwrap().is_none());
    let gnome = String::from_utf8(
        memory
            .read("x-special/gnome-copied-files", 4096)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(
        gnome.starts_with("copy\nfile://") && gnome.lines().count() == 3,
        "{gnome}"
    );
    assert_eq!(
        sync.set_clipboard_files(&["../etc/passwd".into()])
            .unwrap_err()
            .status,
        400
    );
    let _ = std::fs::remove_dir_all(staging);
}

#[test]
fn without_a_clipboard_calls_fail_softly() {
    let transfer = PlatformTransfer::with_clipboard_dir(temp_dir("none"));
    let sync = ClipboardSync::with_parts(transfer, None, Some("no display".into()));
    assert_eq!(sync.problem(), Some("no display"));
    assert_eq!(sync.clipboard_text(), "");
    let e = sync.put_text("x").unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (503, "no display"));
    sync.set_watching(true);
    sync.check_pasteboard();
    sync.set_watching(false);
}

// ----- against a real display server: run with `--ignored` inside an X11 or wlroots session

fn live_backend() -> Arc<dyn ClipboardBackend> {
    backend::open(&polter_desktop::detect()).expect("a clipboard")
}

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn shell(cmd: &str) -> Vec<u8> {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .expect("sh")
        .stdout
}

fn paste_cmd(kind: &str) -> String {
    if wayland() {
        format!("wl-paste --no-newline --type '{kind}'")
    } else {
        format!("xclip -o -selection clipboard -t '{kind}'")
    }
}

fn copy_cmd(file: &str) -> String {
    if wayland() {
        format!("wl-copy --type 'text/plain;charset=utf-8' < {file} >/dev/null 2>&1")
    } else {
        format!("xclip -i -selection clipboard -t UTF8_STRING < {file} >/dev/null 2>&1 &")
    }
}

fn five_megabytes() -> String {
    let unit = "Xin chào, tiếng Việt: ữ ợ ẫ Ỵ đ Đ 😀\n";
    let mut text = String::new();
    while text.len() < 5 * 1024 * 1024 {
        text.push_str(unit);
    }
    text
}

#[test]
#[ignore]
fn live_large_text_both_ways() {
    let backend = live_backend();
    let text = five_megabytes();
    let limit = 8 * 1024 * 1024;
    let start = Instant::now();
    let bytes = Arc::new(text.clone().into_bytes());
    backend
        .write(
            TEXT_OFFER
                .iter()
                .map(|t| (t.to_string(), bytes.clone()))
                .collect(),
        )
        .unwrap();
    let pasted = shell(&paste_cmd("UTF8_STRING"));
    assert!(
        pasted == text.as_bytes(),
        "host to tool: {} of {} bytes",
        pasted.len(),
        text.len()
    );
    eprintln!("5 MB host -> tool in {} ms", start.elapsed().as_millis());

    let file = std::env::temp_dir().join("polter-5mb.txt");
    std::fs::write(&file, text.as_bytes()).unwrap();
    shell(&copy_cmd(&file.to_string_lossy()));
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    let types = backend.types().unwrap();
    let name = if wayland() {
        "text/plain;charset=utf-8"
    } else {
        "UTF8_STRING"
    };
    assert!(types.iter().any(|t| t == name), "{types:?}");
    let read = backend.read(name, limit).unwrap().unwrap();
    assert!(
        read == text.as_bytes(),
        "tool to host: {} of {} bytes",
        read.len(),
        text.len()
    );
    assert_eq!(backend.read(name, 1024 * 1024), Err(ReadError::TooLarge));
    eprintln!("5 MB tool -> host in {} ms", start.elapsed().as_millis());
}

#[test]
#[ignore]
fn live_change_notice_without_echo() {
    let backend = live_backend();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    backend.set_listener(Some(Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    })));
    let text = Arc::new(b"own write".to_vec());
    backend
        .write(vec![
            ("UTF8_STRING".into(), text.clone()),
            ("text/plain;charset=utf-8".into(), text),
        ])
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(count.load(Ordering::SeqCst), 0, "own write echoed");
    assert_eq!(shell(&paste_cmd("UTF8_STRING")), b"own write");
    let file = std::env::temp_dir().join("polter-small.txt");
    std::fs::write(&file, "đổi rồi").unwrap();
    shell(&copy_cmd(&file.to_string_lossy()));
    let deadline = Instant::now() + Duration::from_secs(3);
    while count.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        count.load(Ordering::SeqCst) >= 1,
        "foreign change not heard"
    );
    let name = if wayland() {
        "text/plain;charset=utf-8"
    } else {
        "UTF8_STRING"
    };
    assert_eq!(
        backend.read(name, 1024).unwrap().unwrap(),
        "đổi rồi".as_bytes()
    );
    // Our next write is again silent.
    let before = count.load(Ordering::SeqCst);
    backend
        .write(vec![("UTF8_STRING".into(), Arc::new(b"again".to_vec()))])
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(count.load(Ordering::SeqCst), before);
}

#[test]
#[ignore]
fn live_files_and_html_reach_other_programs() {
    let backend = live_backend();
    let dir = temp_dir("live");
    let a = dir.join("tệp một.txt");
    std::fs::write(&a, b"1").unwrap();
    let items = [PastedFile {
        path: a.clone(),
        is_plain_file: true,
    }];
    backend.write(file_offer(&items)).unwrap();
    let uris = String::from_utf8(shell(&paste_cmd("text/uri-list"))).unwrap();
    assert_eq!(files::parse_uri_list(&uris), vec![a.clone()]);
    let gnome = String::from_utf8(shell(&paste_cmd("x-special/gnome-copied-files"))).unwrap();
    assert_eq!(files::parse_gnome_files(&gnome), vec![a]);
    backend
        .write(vec![(
            "text/html".into(),
            Arc::new("<b>đậm</b>".as_bytes().to_vec()),
        )])
        .unwrap();
    assert_eq!(shell(&paste_cmd("text/html")), "<b>đậm</b>".as_bytes());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore]
fn live_dead_owner_times_out() {
    let backend = live_backend();
    // An owner that takes the clipboard and then stops answering.
    let file = std::env::temp_dir().join("polter-stuck.txt");
    std::fs::write(&file, "stuck").unwrap();
    let cmd = if wayland() {
        format!(
            "wl-copy --foreground --type text/plain < {} >/dev/null 2>&1 & echo $!",
            file.display()
        )
    } else {
        format!(
            "xclip -quiet -i -selection clipboard -t text/plain < {} >/dev/null 2>&1 & echo $!",
            file.display()
        )
    };
    let pid = String::from_utf8(shell(&cmd)).unwrap().trim().to_string();
    std::thread::sleep(Duration::from_millis(500));
    shell(&format!("kill -STOP {pid}"));
    let start = Instant::now();
    let result = backend.read("text/plain", 1024);
    let took = start.elapsed();
    shell(&format!("kill -CONT {pid}; kill {pid}"));
    assert!(matches!(result, Err(ReadError::Failed(_))), "{result:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    eprintln!("stopped owner: gave up after {} ms", took.as_millis());
}
