//! Test support: a private virtual X server (Xvfb) per test and a small client that makes
//! plain coloured windows on it. Tests skip themselves when Xvfb is not installed.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// A running Xvfb and the programs started on it; all are killed when this is dropped.
pub(crate) struct VirtualDisplay {
    pub(crate) name: String,
    children: Vec<Child>,
}

impl VirtualDisplay {
    /// Starts Xvfb with one 640x480 screen on a free display number; `None` when Xvfb is not
    /// installed or does not start.
    pub(crate) fn start() -> Option<VirtualDisplay> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = 200 + (std::process::id() % 400) * 16;
        for _ in 0..16 {
            let number = base + NEXT.fetch_add(1, Ordering::SeqCst) % 16;
            if Path::new(&format!("/tmp/.X{number}-lock")).exists() {
                continue;
            }
            let name = format!(":{number}");
            let server = Command::new("Xvfb")
                .args([&name, "-screen", "0", "640x480x24", "-nolisten", "tcp"])
                .arg("-noreset")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            let Ok(server) = server else {
                eprintln!("Xvfb is not installed: test skipped");
                return None;
            };
            let mut display = VirtualDisplay {
                name,
                children: vec![server],
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = display.children[0].try_wait() {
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

    /// Starts `program` on this display; false when it is not installed.
    pub(crate) fn spawn(&mut self, program: &str) -> bool {
        let child = Command::new(program)
            .env("DISPLAY", &self.name)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => {
                self.children.push(child);
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// An X client that makes plain windows.
pub(crate) struct Client {
    pub(crate) conn: RustConnection,
    pub(crate) root: Window,
}

impl Client {
    pub(crate) fn connect(display: &VirtualDisplay) -> Client {
        let (conn, screen) = x11rb::connect(Some(&display.name)).expect("connect");
        let root = conn.setup().roots[screen].root;
        Client { conn, root }
    }

    /// Waits until the server handled everything sent so far.
    pub(crate) fn sync(&self) {
        self.conn
            .get_input_focus()
            .expect("request")
            .reply()
            .expect("reply");
    }

    /// A mapped top-level window filled with `pixel` (0xRRGGBB on a 24-bit screen).
    pub(crate) fn window(&self, x: i16, y: i16, width: u16, height: u16, pixel: u32) -> Window {
        let id = self.conn.generate_id().expect("id");
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                id,
                self.root,
                x,
                y,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().background_pixel(pixel),
            )
            .expect("create");
        self.conn.map_window(id).expect("map");
        self.sync();
        id
    }

    pub(crate) fn configure(&self, window: Window, changes: &ConfigureWindowAux) {
        self.conn
            .configure_window(window, changes)
            .expect("configure");
        self.sync();
    }

    pub(crate) fn unmap(&self, window: Window) {
        self.conn.unmap_window(window).expect("unmap");
        self.sync();
    }

    pub(crate) fn map(&self, window: Window) {
        self.conn.map_window(window).expect("map");
        self.sync();
    }

    pub(crate) fn destroy(&self, window: Window) {
        self.conn.destroy_window(window).expect("destroy");
        self.sync();
    }

    /// The windows in the root's `_NET_CLIENT_LIST`.
    pub(crate) fn client_list(&self) -> Vec<Window> {
        let Ok(atom) = self
            .conn
            .intern_atom(false, b"_NET_CLIENT_LIST")
            .expect("request")
            .reply()
        else {
            return Vec::new();
        };
        self.conn
            .get_property(false, self.root, atom.atom, AtomEnum::WINDOW, 0, 1024)
            .expect("request")
            .reply()
            .ok()
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    /// The parent of `window`.
    pub(crate) fn parent(&self, window: Window) -> Window {
        self.conn
            .query_tree(window)
            .expect("request")
            .reply()
            .expect("reply")
            .parent
    }
}

/// Polls `check` until it gives a value or `timeout` passes.
pub(crate) fn wait_for<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
