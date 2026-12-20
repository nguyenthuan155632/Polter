//! Virtual displays through Hyprland's IPC socket, against a stand-in socket that answers as
//! Hyprland does (one request per connection, the reply up to the close) and keeps its monitor
//! list: with the dispatcher configuration (`keyword monitor`) and with the Lua one of 0.55
//! and later (`eval hl.monitor`). Runs everywhere, Hyprland or not.
//!
//! One test only: it points `XDG_RUNTIME_DIR` and `HYPRLAND_INSTANCE_SIGNATURE` at its socket
//! for the whole process.

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use polter_desktop::{Desktop, VirtualSlot};

#[derive(Default)]
struct Fake {
    lua: bool,
    /// Name, mode, scale, enabled.
    monitors: Vec<(String, String, String, bool)>,
    /// Monitor rules: name, mode, scale.
    rules: Vec<(String, String, String)>,
    requests: Vec<String>,
}

impl Fake {
    fn rule(&mut self, name: &str, mode: &str, scale: &str) {
        self.rules.retain(|r| r.0 != name);
        self.rules.push((name.into(), mode.into(), scale.into()));
        if let Some(m) = self.monitors.iter_mut().find(|m| m.0 == name) {
            m.1 = mode.into();
            m.2 = scale.into();
        }
    }

    fn answer(&mut self, request: &str) -> String {
        self.requests.push(request.to_string());
        let words: Vec<&str> = request.split_whitespace().collect();
        match words[..] {
            ["j/version"] => r#"{"branch": "", "tag": "v0.57.2"}"#.into(),
            ["eval", "return", "true"] if self.lua => "ok".into(),
            ["j/monitors", "all"] => {
                let list: Vec<String> = self
                    .monitors
                    .iter()
                    .map(|(name, mode, scale, enabled)| {
                        let (w, h) = mode.split_once('@').unwrap().0.split_once('x').unwrap();
                        format!(
                            r#"{{"id": 1, "name": "{name}", "width": {w}, "height": {h}, "scale": {scale}, "disabled": {}}}"#,
                            !enabled
                        )
                    })
                    .collect();
                format!("[{}]", list.join(","))
            }
            ["output", "create", "headless", name] => {
                let (mode, scale) = self
                    .rules
                    .iter()
                    .find(|r| r.0 == name)
                    .map(|r| (r.1.clone(), r.2.clone()))
                    .unwrap_or(("1920x1080@60".into(), "1".into()));
                self.monitors.push((name.into(), mode, scale, true));
                "ok".into()
            }
            ["output", "remove", name] => {
                self.monitors.retain(|m| m.0 != name);
                "ok".into()
            }
            ["keyword", "monitor", rule] if !self.lua => {
                let parts: Vec<&str> = rule.split(',').collect();
                self.rule(parts[0], parts[1], parts[3]);
                "ok".into()
            }
            _ if self.lua && request.starts_with("eval hl.monitor(") => {
                let field = |key: &str| {
                    let start = request.find(&format!("{key} = \"")).unwrap() + key.len() + 4;
                    request[start..].split('"').next().unwrap().to_string()
                };
                let (name, mode, scale) = (field("output"), field("mode"), field("scale"));
                self.rule(&name, &mode, &scale);
                "ok".into()
            }
            _ => "unknown request".into(),
        }
    }
}

fn serve(listener: UnixListener, fake: Arc<Mutex<Fake>>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let mut buf = [0u8; 4096];
        let Ok(n) = stream.read(&mut buf) else {
            continue;
        };
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let reply = fake.lock().unwrap().answer(&request);
        let _ = stream.write_all(reply.as_bytes());
    }
}

/// Makes, finds, resizes and removes both slots; the requests sent.
fn round(desktop: &Desktop, fake: &Arc<Mutex<Fake>>) {
    let room =
        polter_desktop::add_virtual(desktop, VirtualSlot::Room, 400, 800, true).expect("made");
    assert_eq!(room, polter_desktop::output_id("POLTER-ROOM"));
    {
        let f = fake.lock().unwrap();
        let m = f.monitors.iter().find(|m| m.0 == "POLTER-ROOM").unwrap();
        assert_eq!((m.1.as_str(), m.2.as_str()), ("800x1600@60", "2"), "HiDPI");
    }
    assert_eq!(
        polter_desktop::virtual_output(desktop, VirtualSlot::Room),
        Some(room)
    );
    assert_eq!(
        polter_desktop::virtual_output(desktop, VirtualSlot::Display),
        None
    );
    // Resized in place: no second output.
    assert_eq!(
        polter_desktop::add_virtual(desktop, VirtualSlot::Room, 600, 500, false),
        Ok(room)
    );
    {
        let f = fake.lock().unwrap();
        let made: Vec<_> = f.monitors.iter().filter(|m| m.0 == "POLTER-ROOM").collect();
        assert_eq!(made.len(), 1);
        assert_eq!(
            (made[0].1.as_str(), made[0].2.as_str()),
            ("600x500@60", "1")
        );
    }
    // Too large is refused before anything is made.
    assert!(polter_desktop::add_virtual(desktop, VirtualSlot::Display, 5000, 10, true).is_err());
    assert!(!fake
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| r.contains("POLTER-DISPLAY")));
    polter_desktop::remove_virtual(desktop, VirtualSlot::Room).expect("removed");
    assert_eq!(
        polter_desktop::virtual_output(desktop, VirtualSlot::Room),
        None
    );
    // Nothing to remove is not an error, and asks for no removal.
    polter_desktop::remove_virtual(desktop, VirtualSlot::Room).expect("nothing to do");
    assert!(!fake
        .lock()
        .unwrap()
        .requests
        .iter()
        .rev()
        .take(2)
        .any(|r| r.starts_with("output remove")));
}

#[test]
fn virtual_displays_go_through_the_ipc_socket_in_either_configuration() {
    let runtime = std::env::temp_dir().join(format!("polter-hypr-ipc-{}", std::process::id()));
    let instance = runtime.join("hypr").join("fake_1_2");
    std::fs::create_dir_all(&instance).unwrap();
    let listener = UnixListener::bind(instance.join(".socket.sock")).unwrap();
    let fake = Arc::new(Mutex::new(Fake {
        monitors: vec![("HEADLESS-1".into(), "1280x800@60".into(), "1".into(), true)],
        ..Fake::default()
    }));
    let served = fake.clone();
    std::thread::spawn(move || serve(listener, served));
    // The only test in this process, so changing the environment races with nothing.
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", "fake_1_2");
    std::env::remove_var("SWAYSOCK");

    assert!(polter_desktop::hypr_ipc::running());
    let desktop = Desktop::Wlroots;
    assert!(polter_desktop::virtual_offered(&desktop));

    assert!(!polter_desktop::hypr_ipc::lua());
    round(&desktop, &fake);
    assert!(fake
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| r == "keyword monitor POLTER-ROOM,800x1600@60,auto,2"));

    fake.lock().unwrap().lua = true;
    assert!(polter_desktop::hypr_ipc::lua());
    round(&desktop, &fake);
    assert!(fake.lock().unwrap().requests.iter().any(|r| r
        == r#"eval hl.monitor({output = "POLTER-ROOM", mode = "800x1600@60", position = "auto", scale = "2"})"#));
    let _ = std::fs::remove_dir_all(&runtime);
}
