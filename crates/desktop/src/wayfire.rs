//! Wayfire's IPC socket (`$WAYFIRE_SOCKET`, from the `ipc` plugin; the methods come from
//! `ipc-rules`): each message is a 4-byte little-endian length and then JSON,
//! `{"method": …, "data": {…}}` one way and the reply the other. What a Wayfire offers is read
//! from `list-methods`, not from its version.
//!
//! Virtual displays are headless outputs made with `wayfire/create-headless-output` (Wayfire
//! 0.9 and later), sized through the output's options (`wayfire/set-config-options` on
//! `output:<name>/mode` and `/scale`) and removed with `wayfire/destroy-headless-output`.
//! Wayfire names them itself (`HEADLESS-<n>`), so the name made for each slot is kept in a file
//! of the runtime directory, with the identity of the socket it was made through: a later run
//! finds and removes what a crashed one left behind, and a restarted Wayfire's own outputs are
//! never taken for it. Wayfire removes only the headless outputs its IPC made.

use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use polter_json::{Object, Value};

use crate::{output_id, VirtualSlot};

/// Largest side of a virtual display in pixels.
const LARGEST_SIDE: u32 = 8192;
/// Largest reply read.
const LARGEST_REPLY: usize = 16 << 20;

/// Methods virtual displays need.
const VIRTUAL_METHODS: [&str; 4] = [
    "wayfire/create-headless-output",
    "wayfire/destroy-headless-output",
    "wayfire/set-config-options",
    "window-rules/list-outputs",
];

fn socket() -> Option<PathBuf> {
    std::env::var_os("WAYFIRE_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// A message: length, then the JSON.
pub(crate) fn encode(method: &str, data: &Object) -> Vec<u8> {
    let message = Object::new()
        .with("method", method)
        .with("data", Value::Object(data.clone()));
    let body = polter_json::to_string(&Value::Object(message)).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body.as_bytes());
    out
}

/// Length of a reply from its header.
pub(crate) fn decode_head(head: [u8; 4]) -> Option<usize> {
    let len = u32::from_le_bytes(head) as usize;
    (len <= LARGEST_REPLY).then_some(len)
}

/// The error a reply reports, if any.
pub(crate) fn reply_error(reply: &Value) -> Option<String> {
    let error = reply.as_object()?.get("error")?;
    Some(format!(
        "Wayfire: {}",
        error.as_str().unwrap_or("the request was refused.")
    ))
}

/// One request and its reply; a reply that reports an error is an error.
pub(crate) fn request(method: &str, data: &Object) -> Result<Value, String> {
    let path =
        socket().ok_or("WAYFIRE_SOCKET is not set: this is not a Wayfire session with IPC.")?;
    let fail = |e: std::io::Error| format!("Wayfire IPC: {e}");
    let mut stream = UnixStream::connect(&path).map_err(fail)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(fail)?;
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(fail)?;
    stream.write_all(&encode(method, data)).map_err(fail)?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).map_err(fail)?;
    let len = decode_head(head).ok_or("Wayfire IPC: unexpected reply")?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).map_err(fail)?;
    let reply = polter_json::parse(&body).map_err(|e| format!("Wayfire IPC: {e}"))?;
    match reply_error(&reply) {
        Some(e) => Err(e),
        None => Ok(reply),
    }
}

/// The methods a `list-methods` reply names.
pub(crate) fn method_names(reply: &Value) -> Vec<String> {
    reply
        .as_object()
        .and_then(|o| o.string_array("methods"))
        .unwrap_or_default()
}

fn methods() -> Option<Vec<String>> {
    Some(method_names(&request("list-methods", &Object::new()).ok()?))
}

/// Whether this process runs under a Wayfire whose IPC answers.
pub(crate) fn running() -> bool {
    socket().is_some() && methods().is_some_and(|m| !m.is_empty())
}

/// Whether the methods include all virtual displays need.
pub(crate) fn makes_outputs(methods: &[String]) -> bool {
    VIRTUAL_METHODS
        .iter()
        .all(|m| methods.iter().any(|n| n == m))
}

/// Whether this Wayfire can make and remove headless outputs.
pub(crate) fn offered() -> bool {
    methods().is_some_and(|m| makes_outputs(&m))
}

/// Names of the outputs in a `window-rules/list-outputs` reply (the enabled ones).
pub(crate) fn output_names(reply: &Value) -> Vec<String> {
    reply
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|o| Some(o.as_object()?.str("name")?.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn outputs() -> Result<Vec<String>, String> {
    Ok(output_names(&request(
        "window-rules/list-outputs",
        &Object::new(),
    )?))
}

/// Which socket this is: a Wayfire started again makes it anew, at the same path.
fn socket_identity() -> Option<String> {
    let meta = std::fs::metadata(socket()?).ok()?;
    Some(format!(
        "{}:{}.{}",
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec()
    ))
}

/// File that keeps the output name of `slot` for this Wayfire's socket.
fn record(slot: VirtualSlot) -> Option<PathBuf> {
    let sock = socket()?;
    let instance = sock.file_name()?.to_string_lossy().into_owned();
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    Some(dir.join(format!(
        "{}-{instance}-{}.output",
        polter_brand::CONFIG_DIR_NAME,
        slot.key()
    )))
}

/// A record's contents: the output name, then the socket identity.
pub(crate) fn record_text(name: &str, identity: &str) -> String {
    format!("{name}\n{identity}\n")
}

/// The output name of a record made through the socket `identity`.
pub(crate) fn recorded_name(text: &str, identity: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim);
    let name = lines.next().filter(|n| !n.is_empty())?;
    (lines.next() == Some(identity)).then(|| name.to_string())
}

fn recorded(slot: VirtualSlot) -> Option<String> {
    let text = std::fs::read_to_string(record(slot)?).ok()?;
    recorded_name(&text, &socket_identity()?)
}

fn forget(slot: VirtualSlot) {
    if let Some(path) = record(slot) {
        let _ = std::fs::remove_file(path);
    }
}

/// The options that give an output its size: twice the pixels and scale 2 for HiDPI.
pub(crate) fn mode_options(name: &str, width: u32, height: u32, hidpi: bool) -> Object {
    let scale = if hidpi { 2 } else { 1 };
    Object::new()
        .with(
            format!("output:{name}/mode"),
            format!("{}x{}@60000", width * scale, height * scale),
        )
        .with(format!("output:{name}/scale"), scale.to_string())
}

/// The name of the output a `wayfire/create-headless-output` reply says was made.
pub(crate) fn made_output(reply: &Value) -> Option<String> {
    let name = reply.as_object()?.object("output")?.str("name")?;
    (!name.is_empty()).then(|| name.to_string())
}

pub(crate) fn find(slot: VirtualSlot) -> Option<u32> {
    let name = recorded(slot)?;
    outputs().ok()?.contains(&name).then(|| output_id(&name))
}

pub(crate) fn add(slot: VirtualSlot, width: u32, height: u32, hidpi: bool) -> Result<u32, String> {
    let factor = if hidpi { 2 } else { 1 };
    if !(1..=LARGEST_SIDE / factor).contains(&width)
        || !(1..=LARGEST_SIDE / factor).contains(&height)
    {
        return Err(format!(
            "Display dimensions must be between 1 and {} points per side.",
            LARGEST_SIDE / factor
        ));
    }
    if !offered() {
        return Err(
            "This Wayfire cannot make virtual displays: Wayfire 0.9 or later with the ipc and \
             ipc-rules plugins is needed."
                .into(),
        );
    }
    let name = match recorded(slot) {
        Some(n) if outputs()?.contains(&n) => n,
        _ => {
            let size = Object::new()
                .with("width", width * factor)
                .with("height", height * factor);
            let reply = request("wayfire/create-headless-output", &size)?;
            let made = made_output(&reply).ok_or("Wayfire made no new output.")?;
            let identity = socket_identity().ok_or("Wayfire's socket is gone.")?;
            if let Some(path) = record(slot) {
                std::fs::write(&path, record_text(&made, &identity))
                    .map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
            }
            made
        }
    };
    let options = mode_options(&name, width, height, hidpi);
    if let Err(e) = request("wayfire/set-config-options", &options) {
        let _ = remove(slot);
        return Err(e);
    }
    Ok(output_id(&name))
}

pub(crate) fn remove(slot: VirtualSlot) -> Result<(), String> {
    let Some(name) = recorded(slot) else {
        forget(slot);
        return Ok(());
    };
    if outputs()?.contains(&name) {
        request(
            "wayfire/destroy-headless-output",
            &Object::new().with("output", name.as_str()),
        )?;
    }
    forget(slot);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_framed_little_endian() {
        let msg = encode(
            "wayfire/create-headless-output",
            &Object::new().with("width", 800u32).with("height", 600u32),
        );
        assert_eq!(&msg[..4], &((msg.len() - 4) as u32).to_le_bytes());
        let body = polter_json::parse(&msg[4..]).unwrap();
        let body = body.as_object().unwrap();
        assert_eq!(body.str("method"), Some("wayfire/create-headless-output"));
        let data = body.object("data").unwrap();
        assert_eq!(
            (data.int("width"), data.int("height")),
            (Some(800), Some(600))
        );
        assert_eq!(decode_head([5, 0, 0, 0]), Some(5));
        assert_eq!(decode_head([0, 0, 0, 0x7f]), None, "too long");
    }

    #[test]
    fn errors_are_read_from_replies() {
        // As `json_ok`, `json_error` and an unknown method answer.
        let ok = polter_json::parse(br#"{"result": "ok"}"#).unwrap();
        assert_eq!(reply_error(&ok), None);
        let refused = polter_json::parse(
            br#"{"error": "Output is not a headless output created from an IPC command!"}"#,
        )
        .unwrap();
        assert_eq!(
            reply_error(&refused).as_deref(),
            Some("Wayfire: Output is not a headless output created from an IPC command!")
        );
        let unknown = polter_json::parse(
            br#"{"error": "No such method found!", "method": "wayfire/create-headless-output"}"#,
        )
        .unwrap();
        assert!(reply_error(&unknown).is_some());
        assert_eq!(reply_error(&polter_json::parse(b"[]").unwrap()), None);
    }

    #[test]
    fn the_method_list_tells_what_this_wayfire_offers() {
        // 0.8 has the window rules but no headless outputs; 0.9 and later have both.
        let old = polter_json::parse(
            br#"{"methods": ["list-methods", "window-rules/list-outputs", "window-rules/list-views", "wayfire/configuration"]}"#,
        )
        .unwrap();
        assert!(!makes_outputs(&method_names(&old)));
        let new = polter_json::parse(
            br#"{"methods": ["list-methods", "wayfire/create-headless-output", "wayfire/destroy-headless-output", "wayfire/set-config-options", "window-rules/list-outputs"]}"#,
        )
        .unwrap();
        assert!(makes_outputs(&method_names(&new)));
        assert!(method_names(&polter_json::parse(b"{}").unwrap()).is_empty());
    }

    #[test]
    fn outputs_are_read_as_ipc_rules_writes_them() {
        // `output_to_json`, as Wayfire 0.10 writes it.
        let reply = polter_json::parse(
            br#"[{"id": 1, "name": "HEADLESS-1",
                 "geometry": {"x": 0, "y": 0, "width": 1280, "height": 720},
                 "workarea": {"x": 0, "y": 0, "width": 1280, "height": 720},
                 "wset-index": 1, "workspace": {"x": 0, "y": 0, "grid_width": 3, "grid_height": 3}},
                {"id": 2, "name": "HEADLESS-2"}, {"id": 3}]"#,
        )
        .unwrap();
        assert_eq!(output_names(&reply), ["HEADLESS-1", "HEADLESS-2"]);
        let made =
            polter_json::parse(br#"{"result": "ok", "output": {"id": 4, "name": "HEADLESS-3"}}"#)
                .unwrap();
        assert_eq!(made_output(&made).as_deref(), Some("HEADLESS-3"));
        assert_eq!(
            made_output(&polter_json::parse(br#"{"result": "ok"}"#).unwrap()),
            None
        );
    }

    #[test]
    fn hidpi_outputs_have_twice_the_pixels() {
        let options = mode_options("HEADLESS-2", 400, 800, true);
        assert_eq!(
            options.str("output:HEADLESS-2/mode"),
            Some("800x1600@60000")
        );
        assert_eq!(options.str("output:HEADLESS-2/scale"), Some("2"));
        let options = mode_options("HEADLESS-2", 1280, 720, false);
        assert_eq!(
            options.str("output:HEADLESS-2/mode"),
            Some("1280x720@60000")
        );
        assert_eq!(options.str("output:HEADLESS-2/scale"), Some("1"));
    }

    #[test]
    fn a_record_holds_only_for_the_socket_it_was_made_through() {
        let text = record_text("HEADLESS-3", "41:17.5");
        assert_eq!(
            recorded_name(&text, "41:17.5").as_deref(),
            Some("HEADLESS-3")
        );
        assert_eq!(
            recorded_name(&text, "41:99.0"),
            None,
            "Wayfire started again"
        );
        assert_eq!(
            recorded_name("HEADLESS-3\n", "41:17.5"),
            None,
            "no identity"
        );
        assert_eq!(recorded_name("", "41:17.5"), None);
    }
}
