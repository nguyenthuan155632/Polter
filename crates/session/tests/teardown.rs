//! Closing a busy session stops its event thread and the
//! engine's I/O thread and frees its socket; a burst of sessions leaks no file descriptors.
//! One test only, so that no other session of this process runs at the same time. It counts
//! threads and descriptors the macOS and Linux way; Windows has no `/dev/fd`.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod common;

#[cfg(target_os = "macos")]
use std::ffi::{c_int, c_void};
use std::time::Duration;

use common::*;
use polter_media::MediaTransportBackend;
use polter_session::{BackendConfig, RtcBackend, EVENT_THREAD_NAME_SUFFIX};

#[cfg(target_os = "macos")]
extern "C" {
    fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        buffersize: c_int,
    ) -> c_int;
}

#[cfg(target_os = "macos")]
const PROC_PIDTHREADINFO: c_int = 5;
#[cfg(target_os = "macos")]
const PROC_PIDLISTTHREADS: c_int = 6;

#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcThreadInfo {
    pth_user_time: u64,
    pth_system_time: u64,
    pth_cpu_usage: i32,
    pth_policy: i32,
    pth_run_state: i32,
    pth_flags: i32,
    pth_sleep_time: i32,
    pth_curpri: i32,
    pth_priority: i32,
    pth_maxpriority: i32,
    pth_name: [u8; 64],
}

/// Names of this process's threads.
#[cfg(target_os = "linux")]
fn thread_names() -> Vec<String> {
    let tasks = std::fs::read_dir("/proc/self/task").expect("thread list");
    tasks
        .filter_map(|t| std::fs::read_to_string(t.ok()?.path().join("comm")).ok())
        .map(|name| name.trim_end().to_string())
        .collect()
}

/// Names of this process's threads.
#[cfg(target_os = "macos")]
fn thread_names() -> Vec<String> {
    let pid = std::process::id() as c_int;
    let mut ids = vec![0u64; 4096];
    // SAFETY: The buffer holds `ids.len()` thread handles.
    let bytes = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADS,
            0,
            ids.as_mut_ptr().cast(),
            (ids.len() * 8) as c_int,
        )
    };
    assert!(bytes > 0);
    ids.truncate(bytes as usize / 8);
    let mut names = Vec::new();
    for id in ids {
        // SAFETY: An all-zero struct of integers and bytes is valid.
        let mut info: ProcThreadInfo = unsafe { std::mem::zeroed() };
        // SAFETY: The buffer is one `proc_threadinfo`.
        let n = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTHREADINFO,
                id,
                (&mut info as *mut ProcThreadInfo).cast(),
                std::mem::size_of::<ProcThreadInfo>() as c_int,
            )
        };
        if n as usize == std::mem::size_of::<ProcThreadInfo>() {
            let end = info.pth_name.iter().position(|b| *b == 0).unwrap_or(64);
            names.push(String::from_utf8_lossy(&info.pth_name[..end]).into_owned());
        }
    }
    names
}

fn event_threads() -> usize {
    let name = format!("{}{}", polter_brand::CLI_NAME, EVENT_THREAD_NAME_SUFFIX);
    // Linux keeps the first 15 bytes of a thread name.
    #[cfg(target_os = "linux")]
    let name: String = name.chars().take(15).collect();
    thread_names().iter().filter(|n| **n == name).count()
}

fn open_fd_count() -> usize {
    std::fs::read_dir("/dev/fd").map(|d| d.count()).unwrap_or(0)
}

#[test]
fn close_tears_everything_down() {
    let backend = RtcBackend::new(false, BackendConfig::default());
    assert_eq!(event_threads(), 0);

    // A busy session: video, audio and data channel all running when it closes.
    let h = connect(&backend, "H264", true);
    assert_eq!(event_threads(), 1);
    let port = answer_candidate(&h.answer).port();
    push_frames(h.session.as_ref(), 640, 360, 30, 6, 0);
    let mut tone = ToneGenerator::new();
    for _ in 0..10 {
        h.session.push_audio_pcm(&tone.chunk_10ms(), 0);
    }
    h.peer.send_text(b"{\"type\":\"key\"}");
    assert!(h
        .peer
        .wait(3000, |s| !s.video.is_empty() && !s.audio.is_empty()));
    assert!(std::net::UdpSocket::bind(("::", port)).is_err());

    h.session.close();
    // `close` joined the event thread; the kernel may list a joined thread for a few more
    // microseconds while it terminates.
    assert!(
        wait_until(200, || event_threads() == 0),
        "event thread still running"
    );
    // The engine's socket is gone, so its I/O thread (which owns a share of it) has ended.
    assert!(std::net::UdpSocket::bind(("::", port)).is_ok());
    assert!(!h.session.has_audio());
    assert!(h.session.stats(true).is_empty());
    // Frames and audio after close are ignored.
    h.session
        .push_video_frame(&synthetic_frame(640, 360, 99), 1, true);
    h.session.push_audio_pcm(&tone.chunk_10ms(), 0);
    let received = h.peer.state().video.len();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.peer.state().video.len(), received);
    assert_eq!(h.rec.disconnected(), 0);
    drop(h);

    // A session dropped without close is torn down too.
    let s = backend.make_session().unwrap();
    assert_eq!(event_threads(), 1);
    drop(s);
    // When the event thread itself held the last share, it finishes on its own right after.
    assert!(wait_until(1000, || event_threads() == 0));

    // A burst of 25 sessions leaks no descriptors.
    let warm = backend.make_session().unwrap();
    warm.close();
    drop(warm);
    std::thread::sleep(Duration::from_millis(100));
    let baseline = open_fd_count();
    for _ in 0..25 {
        let s = backend.make_session().unwrap();
        s.close();
    }
    std::thread::sleep(Duration::from_millis(200));
    let after = open_fd_count();
    assert!(
        after <= baseline + 1,
        "25-session burst leaked descriptors: {baseline} -> {after}"
    );
    assert_eq!(event_threads(), 0);
}
