//! Virtual displays through Wayfire's IPC socket, against a stand-in socket that answers as
//! Wayfire's `ipc` and `ipc-rules` plugins do (length-prefixed JSON, `HEADLESS-<n>` names it
//! picks itself, only the outputs its IPC made can be destroyed) and keeps its output list.
//! Runs everywhere, Wayfire or not.
//!
//! One test only: it points `XDG_RUNTIME_DIR` and `WAYFIRE_SOCKET` at its socket for the whole
//! process.

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use polter_desktop::{Desktop, VirtualSlot};
use polter_json::{Object, Value};

/// Methods of Wayfire 0.8 (no headless outputs) and of 0.9 and later.
const OLD_METHODS: &[&str] = &[
    "list-methods",
    "window-rules/list-views",
    "window-rules/list-outputs",
    "wayfire/configuration",
];
const NEW_METHODS: &[&str] = &[
    "list-methods",
    "window-rules/list-views",
    "window-rules/list-outputs",
    "wayfire/configuration",
    "wayfire/create-headless-output",
    "wayfire/destroy-headless-output",
    "wayfire/set-config-options",
];

struct Output {
    name: String,
    /// Pixels.
    size: (u64, u64),
    scale: String,
    /// Made through the IPC.
    ours: bool,
}

#[derive(Default)]
struct Fake {
    old: bool,
    outputs: Vec<Output>,
    made: u32,
    requests: Vec<(String, Value)>,
}

fn error(message: &str) -> String {
    format!(r#"{{"error": "{message}"}}"#)
}

impl Fake {
    fn answer(&mut self, method: &str, data: &Object) -> String {
        self.requests
            .push((method.to_string(), Value::Object(data.clone())));
        let methods = if self.old { OLD_METHODS } else { NEW_METHODS };
        if !methods.contains(&method) {
            return format!(r#"{{"error": "No such method found!", "method": "{method}"}}"#);
        }
        match method {
            "list-methods" => {
                let list: Vec<String> = methods.iter().map(|m| format!("\"{m}\"")).collect();
                format!(r#"{{"methods": [{}]}}"#, list.join(","))
            }
            "window-rules/list-outputs" => {
                let list: Vec<String> = self
                    .outputs
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        format!(
                            r#"{{"id": {}, "name": "{}", "geometry": {{"x": 0, "y": 0, "width": {}, "height": {}}}}}"#,
                            i + 1,
                            o.name,
                            o.size.0,
                            o.size.1
                        )
                    })
                    .collect();
                format!("[{}]", list.join(","))
            }
            "wayfire/create-headless-output" => {
                let (Some(w), Some(h)) = (data.int("width"), data.int("height")) else {
                    return error("Missing width or height");
                };
                self.made += 1;
                let name = format!("HEADLESS-{}", self.made + 1);
                self.outputs.push(Output {
                    name: name.clone(),
                    size: (w as u64, h as u64),
                    scale: "1".into(),
                    ours: true,
                });
                format!(r#"{{"result": "ok", "output": {{"id": 9, "name": "{name}"}}}}"#)
            }
            "wayfire/destroy-headless-output" => {
                let Some(name) = data.str("output") else {
                    return error("Missing `output` or `output-id`!");
                };
                let Some(at) = self.outputs.iter().position(|o| o.name == name) else {
                    return error("Output not found!");
                };
                if !self.outputs[at].ours {
                    return error("Output is not a headless output created from an IPC command!");
                }
                self.outputs.remove(at);
                r#"{"result": "ok"}"#.into()
            }
            "wayfire/set-config-options" => {
                for (key, value) in data.iter() {
                    let Some((section, option)) = key.split_once('/') else {
                        return error(&format!("{key}: Option not found!"));
                    };
                    let Some(output) = section
                        .strip_prefix("output:")
                        .and_then(|n| self.outputs.iter_mut().find(|o| o.name == n))
                    else {
                        return error(&format!("{key}: Option not found!"));
                    };
                    let value = value.as_str().unwrap_or_default().to_string();
                    match option {
                        "mode" => {
                            let (w, h) = value.split_once('@').unwrap().0.split_once('x').unwrap();
                            output.size = (w.parse().unwrap(), h.parse().unwrap());
                        }
                        "scale" => output.scale = value,
                        _ => return error(&format!("{key}: Option not found!")),
                    }
                }
                r#"{"result": "ok"}"#.into()
            }
            _ => r#"{"result": "ok"}"#.into(),
        }
    }
}

fn reply(stream: &mut UnixStream, fake: &Mutex<Fake>) -> Option<()> {
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).ok()?;
    let mut body = vec![0u8; u32::from_le_bytes(head) as usize];
    stream.read_exact(&mut body).ok()?;
    let message = polter_json::parse(&body).ok()?;
    let message = message.as_object()?;
    let empty = Object::new();
    let data = message.object("data").unwrap_or(&empty);
    let answer = fake.lock().unwrap().answer(message.str("method")?, data);
    stream
        .write_all(&(answer.len() as u32).to_le_bytes())
        .ok()?;
    stream.write_all(answer.as_bytes()).ok()
}

fn serve(path: &Path, fake: Arc<Mutex<Fake>>) {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            // Several requests may come on one connection, as Wayfire allows.
            while reply(&mut stream, &fake).is_some() {}
        }
    });
}

fn output<'a>(f: &'a Fake, name: &str) -> Option<&'a Output> {
    f.outputs.iter().find(|o| o.name == name)
}

#[test]
fn virtual_displays_go_through_the_ipc_socket() {
    let runtime = std::env::temp_dir().join(format!("polter-wayfire-ipc-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    let socket = runtime.join("wayfire-wayland-1-.socket");
    let fake = Arc::new(Mutex::new(Fake {
        old: true,
        outputs: vec![Output {
            name: "HEADLESS-1".into(),
            size: (1280, 800),
            scale: "1".into(),
            ours: false,
        }],
        ..Fake::default()
    }));
    serve(&socket, fake.clone());
    // The only test in this process, so changing the environment races with nothing.
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::set_var("WAYFIRE_SOCKET", &socket);
    std::env::remove_var("SWAYSOCK");
    std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
    let desktop = Desktop::Wlroots;

    // Wayfire 0.8: the IPC answers but makes no outputs.
    assert!(!polter_desktop::virtual_offered(&desktop));
    assert!(polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 400, 800, true).is_err());
    fake.lock().unwrap().old = false;
    assert!(polter_desktop::virtual_offered(&desktop));

    // Made HiDPI: twice the pixels at creation, then mode and scale through the options.
    let room =
        polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 400, 800, true).expect("made");
    assert_eq!(room, polter_desktop::output_id("HEADLESS-2"));
    {
        let f = fake.lock().unwrap();
        let o = output(&f, "HEADLESS-2").unwrap();
        assert_eq!((o.size, o.scale.as_str()), ((800, 1600), "2"));
        let create = f
            .requests
            .iter()
            .find(|r| r.0 == "wayfire/create-headless-output")
            .unwrap();
        let size = create.1.as_object().unwrap();
        assert_eq!(
            (size.int("width"), size.int("height")),
            (Some(800), Some(1600))
        );
        let options = f
            .requests
            .iter()
            .rev()
            .find(|r| r.0 == "wayfire/set-config-options")
            .unwrap();
        let options = options.1.as_object().unwrap();
        assert_eq!(
            options.str("output:HEADLESS-2/mode"),
            Some("800x1600@60000")
        );
        assert_eq!(options.str("output:HEADLESS-2/scale"), Some("2"));
    }
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        Some(room)
    );
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Display),
        None
    );

    // Resized in place: no second output.
    assert_eq!(
        polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 600, 500, false),
        Ok(room)
    );
    {
        let f = fake.lock().unwrap();
        assert_eq!(f.outputs.len(), 2);
        let o = output(&f, "HEADLESS-2").unwrap();
        assert_eq!((o.size, o.scale.as_str()), ((600, 500), "1"));
    }

    // Too large is refused before anything is made.
    let made = fake.lock().unwrap().made;
    assert!(polter_desktop::add_virtual(&desktop, VirtualSlot::Display, 5000, 10, true).is_err());
    assert_eq!(fake.lock().unwrap().made, made);

    // The second slot is an output of its own.
    let display = polter_desktop::add_virtual(&desktop, VirtualSlot::Display, 1280, 720, false)
        .expect("made");
    assert_eq!(display, polter_desktop::output_id("HEADLESS-3"));
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Display).expect("removed");

    polter_desktop::remove_virtual(&desktop, VirtualSlot::Room).expect("removed");
    assert!(output(&fake.lock().unwrap(), "HEADLESS-2").is_none());
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        None
    );
    // Nothing to remove is not an error, and asks for no removal.
    let before = fake.lock().unwrap().requests.len();
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Room).expect("nothing to do");
    assert!(!fake.lock().unwrap().requests[before..]
        .iter()
        .any(|r| r.0 == "wayfire/destroy-headless-output"));

    // A Wayfire started again at the same socket path: what the record names is not ours.
    polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 400, 400, false).expect("made");
    let restarted = Arc::new(Mutex::new(Fake {
        outputs: vec![Output {
            name: "HEADLESS-4".into(),
            size: (1280, 800),
            scale: "1".into(),
            ours: false,
        }],
        ..Fake::default()
    }));
    std::thread::sleep(std::time::Duration::from_millis(20));
    serve(&socket, restarted.clone());
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        None
    );
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Room).expect("nothing to do");
    assert!(!restarted
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| r.0 == "wayfire/destroy-headless-output"));
    let _ = std::fs::remove_dir_all(&runtime);
}
