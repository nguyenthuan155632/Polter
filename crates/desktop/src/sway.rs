//! Virtual displays on Sway: headless outputs made with `create_output` over the IPC socket
//! (`$SWAYSOCK`), sized with `output <name> mode`, and removed with `output <name> unplug`.
//! Sway 1.8 or later is needed: older ones cannot remove a headless output. The name of the
//! output made for each slot is kept in a file of the runtime directory, so a later run finds
//! and removes what a crashed one left behind.
//!
//! On a real session Sway makes headless outputs only when it runs with the headless backend
//! next to the DRM one (`WLR_BACKENDS=drm,headless,libinput`); otherwise `create_output` fails
//! and its message is passed on.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use polter_json::Value;

use crate::{output_id, VirtualSlot};

const MAGIC: &[u8; 6] = b"i3-ipc";
const RUN_COMMAND: u32 = 0;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
const GET_VERSION: u32 = 7;

/// Largest side of a virtual display in pixels.
const LARGEST_SIDE: u32 = 8192;

/// Oldest Sway that can remove a headless output.
const OLDEST: (i64, i64) = (1, 8);

fn socket() -> Option<PathBuf> {
    std::env::var_os("SWAYSOCK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// One IPC message to Sway and its reply.
fn request(kind: u32, payload: &str) -> Result<Value, String> {
    let path = socket().ok_or("SWAYSOCK is not set: this is not a Sway session.")?;
    let fail = |e: std::io::Error| format!("Sway IPC: {e}");
    let mut stream = UnixStream::connect(&path).map_err(fail)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(fail)?;
    stream
        .write_all(&encode(kind, payload.as_bytes()))
        .map_err(fail)?;
    let mut head = [0u8; 14];
    stream.read_exact(&mut head).map_err(fail)?;
    let len = decode_head(&head).ok_or("Sway IPC: unexpected reply")?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).map_err(fail)?;
    polter_json::parse(&body).map_err(|e| format!("Sway IPC: {e}"))
}

/// An IPC message: magic, payload length, message type, payload.
pub(crate) fn encode(kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(payload);
    out
}

/// Payload length of a reply header.
pub(crate) fn decode_head(head: &[u8; 14]) -> Option<usize> {
    if &head[..6] != MAGIC {
        return None;
    }
    let len = u32::from_ne_bytes(head[6..10].try_into().ok()?);
    (len <= 16 << 20).then_some(len as usize)
}

/// The first error of a command reply, if any.
pub(crate) fn command_error(reply: &Value) -> Option<String> {
    let Some(list) = reply.as_array() else {
        return Some("Sway sent an unexpected reply.".into());
    };
    list.iter().find_map(|r| {
        let r = r.as_object()?;
        if r.bool("success") == Some(true) {
            return None;
        }
        Some(
            r.str("error")
                .unwrap_or("Sway refused the command.")
                .to_string(),
        )
    })
}

/// Runs a Sway command (criteria and several commands separated by commas allowed).
pub(crate) fn run(command: &str) -> Result<(), String> {
    match command_error(&request(RUN_COMMAND, command)?) {
        None => Ok(()),
        Some(e) => Err(format!("Sway: {e}")),
    }
}

/// Names of every output Sway knows, with whether it is active.
pub(crate) fn output_names(reply: &Value) -> Vec<(String, bool)> {
    reply
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|o| {
                    let o = o.as_object()?;
                    Some((
                        o.str("name")?.to_string(),
                        o.bool("active").unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn outputs() -> Result<Vec<(String, bool)>, String> {
    Ok(output_names(&request(GET_OUTPUTS, "")?))
}

/// Sway's layout tree (`get_tree`).
pub(crate) fn tree() -> Result<Value, String> {
    request(GET_TREE, "")
}

pub(crate) fn version() -> Option<(i64, i64)> {
    let reply = request(GET_VERSION, "").ok()?;
    let o = reply.as_object()?;
    Some((o.int("major")?, o.int("minor")?))
}

/// Whether this Sway can make and remove headless outputs.
pub(crate) fn offered() -> bool {
    version().is_some_and(|v| v >= OLDEST)
}

/// File that keeps the output name of `slot` for this Sway instance.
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

fn recorded(slot: VirtualSlot) -> Option<String> {
    let text = std::fs::read_to_string(record(slot)?).ok()?;
    let name = text.trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn forget(slot: VirtualSlot) {
    if let Some(path) = record(slot) {
        let _ = std::fs::remove_file(path);
    }
}

/// The `output` command that gives a headless output its size: twice the pixels and scale 2
/// for HiDPI.
pub(crate) fn mode_command(name: &str, width: u32, height: u32, hidpi: bool) -> String {
    let scale = if hidpi { 2 } else { 1 };
    format!(
        "output {name} enable mode {}x{}@60Hz scale {scale}",
        width * scale,
        height * scale
    )
}

pub(crate) fn find(slot: VirtualSlot) -> Option<u32> {
    let name = recorded(slot)?;
    outputs()
        .ok()?
        .iter()
        .any(|(n, active)| *n == name && *active)
        .then(|| output_id(&name))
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
            "This Sway is too old to remove a virtual display again (Sway 1.8 or later is needed)."
                .into(),
        );
    }
    let before = outputs()?;
    let name = match recorded(slot) {
        Some(n) if before.iter().any(|(o, _)| *o == n) => n,
        _ => {
            run("create_output")?;
            let after = outputs()?;
            let made = after
                .into_iter()
                .map(|(n, _)| n)
                .find(|n| !before.iter().any(|(o, _)| o == n))
                .ok_or("Sway made no new output.")?;
            if let Some(path) = record(slot) {
                std::fs::write(&path, &made)
                    .map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
            }
            made
        }
    };
    if let Err(e) = run(&mode_command(&name, width, height, hidpi)) {
        let _ = remove(slot);
        return Err(e);
    }
    Ok(output_id(&name))
}

pub(crate) fn remove(slot: VirtualSlot) -> Result<(), String> {
    let Some(name) = recorded(slot) else {
        return Ok(());
    };
    if outputs()?.iter().any(|(n, _)| *n == name) {
        run(&format!("output {name} unplug"))?;
    }
    forget(slot);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_framed() {
        let msg = encode(RUN_COMMAND, b"create_output");
        assert_eq!(&msg[..6], b"i3-ipc");
        assert_eq!(msg.len(), 14 + 13);
        let head: [u8; 14] = msg[..14].try_into().unwrap();
        assert_eq!(decode_head(&head), Some(13));
        let mut bad = head;
        bad[0] = b'x';
        assert_eq!(decode_head(&bad), None);
    }

    #[test]
    fn command_replies_report_the_first_error() {
        let ok = polter_json::parse(br#"[{"success": true}]"#).unwrap();
        assert_eq!(command_error(&ok), None);
        let bad = polter_json::parse(
            br#"[{"success": true}, {"success": false, "error": "Invalid output subcommand: unplug."}]"#,
        )
        .unwrap();
        assert_eq!(
            command_error(&bad).as_deref(),
            Some("Invalid output subcommand: unplug.")
        );
        assert!(command_error(&polter_json::parse(b"{}").unwrap()).is_some());
    }

    #[test]
    fn output_lists_give_names_and_state() {
        let reply = polter_json::parse(
            br#"[{"name": "HEADLESS-1", "active": true}, {"name": "HEADLESS-2", "active": false}, {}]"#,
        )
        .unwrap();
        assert_eq!(
            output_names(&reply),
            vec![("HEADLESS-1".into(), true), ("HEADLESS-2".into(), false)]
        );
    }

    #[test]
    fn hidpi_outputs_have_twice_the_pixels() {
        assert_eq!(
            mode_command("HEADLESS-2", 400, 800, true),
            "output HEADLESS-2 enable mode 800x1600@60Hz scale 2"
        );
        assert_eq!(
            mode_command("HEADLESS-2", 1280, 720, false),
            "output HEADLESS-2 enable mode 1280x720@60Hz scale 1"
        );
    }
}
