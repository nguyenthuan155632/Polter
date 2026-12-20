//! All-black gamma tables on the outputs of a wlroots compositor (wlr-gamma-control).
//!
//! The tables last only as long as the connection that set them, so the connection is kept
//! open while the displays are dark and closed by [`light_up`]; the compositor then puts every
//! output's gamma back, and it does the same when the host dies. Each [`black_out`] looks again
//! with one round trip, which takes in outputs attached meanwhile.

use std::fs::File;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::Mutex;

use polter_brand::CLI_NAME;
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};

/// The open connection while the displays are dark.
static DARK: Mutex<Option<Gamma>> = Mutex::new(None);

/// Whether the compositor lets this client set the gamma of at least one output.
pub fn offered() -> bool {
    let Ok(mut gamma) = Gamma::open() else {
        return false;
    };
    // Asks for the table sizes without setting any table.
    gamma.look().is_ok() && gamma.state.controls.iter().any(|c| c.usable())
}

/// Turns every output black (again); the number of outputs that took it.
pub fn black_out() -> usize {
    let mut dark = DARK.lock().unwrap_or_else(|e| e.into_inner());
    if dark.is_none() {
        match Gamma::open() {
            Ok(gamma) => *dark = Some(gamma),
            Err(e) => {
                eprintln!("Cannot black out the Wayland outputs: {e}");
                return 0;
            }
        }
    }
    let Some(gamma) = dark.as_mut() else {
        return 0;
    };
    match gamma.look().and_then(|()| gamma.darken()) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("Cannot black out the Wayland outputs: {e}");
            *dark = None;
            0
        }
    }
}

/// Closes the connection, so the compositor puts every output's gamma back.
pub fn light_up() {
    let gamma = DARK.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(gamma) = gamma {
        for control in &gamma.state.controls {
            control.control.destroy();
        }
        let _ = gamma.conn.flush();
    }
}

/// One output's gamma control.
struct Control {
    /// Registry name of the output.
    name: u32,
    output: wl_output::WlOutput,
    control: ZwlrGammaControlV1,
    size: Option<u32>,
    failed: bool,
    set: bool,
}

impl Control {
    fn usable(&self) -> bool {
        self.size.is_some_and(|s| s > 0) && !self.failed
    }
}

#[derive(Default)]
struct State {
    controls: Vec<Control>,
}

struct Gamma {
    conn: Connection,
    queue: EventQueue<State>,
    globals: GlobalList,
    manager: ZwlrGammaControlManagerV1,
    state: State,
}

impl Gamma {
    fn open() -> Result<Gamma, String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let manager = globals
            .bind(&queue.handle(), 1..=1, ())
            .map_err(|_| "the compositor lacks wlr-gamma-control".to_string())?;
        Ok(Gamma {
            conn,
            queue,
            globals,
            manager,
            state: State::default(),
        })
    }

    /// Follows the outputs that came and went, and reads the table size of new ones.
    fn look(&mut self) -> Result<(), String> {
        self.queue
            .roundtrip(&mut self.state)
            .map_err(|e| e.to_string())?;
        let qh = self.queue.handle();
        let outputs: Vec<(u32, u32)> = self.globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| (g.name, g.version))
                .collect()
        });
        self.state.controls.retain(|c| {
            let kept = outputs.iter().any(|&(name, _)| name == c.name);
            if !kept {
                c.control.destroy();
                release(&c.output);
            }
            kept
        });
        let mut added = false;
        for (name, version) in outputs {
            if self.state.controls.iter().any(|c| c.name == name) {
                continue;
            }
            let output: wl_output::WlOutput =
                self.globals.registry().bind(name, version.min(4), &qh, ());
            let control = self.manager.get_gamma_control(&output, &qh, name);
            self.state.controls.push(Control {
                name,
                output,
                control,
                size: None,
                failed: false,
                set: false,
            });
            added = true;
        }
        if added {
            self.queue
                .roundtrip(&mut self.state)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Sets an all-black table on every output that has none yet; how many are black.
    fn darken(&mut self) -> Result<usize, String> {
        for control in self.state.controls.iter_mut() {
            if control.set || !control.usable() {
                continue;
            }
            let table = black_table(control.size.unwrap_or(0)).map_err(|e| e.to_string())?;
            control.control.set_gamma(table.as_fd());
            control.set = true;
        }
        self.conn.flush().map_err(|e| e.to_string())?;
        Ok(self
            .state
            .controls
            .iter()
            .filter(|c| c.set && !c.failed)
            .count())
    }
}

/// Lets go of an output; `wl_output.release` exists from version 3 on.
fn release(output: &wl_output::WlOutput) {
    if output.version() >= 3 {
        output.release();
    }
}

/// An unlinked file of zeros holding the red, green and blue ramps of `size` entries each, read
/// from its start.
fn black_table(size: u32) -> std::io::Result<File> {
    let path = table_path();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    let _ = std::fs::remove_file(&path);
    file.set_len(table_bytes(size))?;
    Ok(file)
}

/// Bytes of a table with three ramps of `size` 16-bit entries.
fn table_bytes(size: u32) -> u64 {
    u64::from(size) * 3 * 2
}

fn table_path() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{CLI_NAME}-gamma-{}-{n}", std::process::id()))
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrGammaControlManagerV1,
        _: <ZwlrGammaControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrGammaControlV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(control) = state.controls.iter_mut().find(|c| c.name == *name) else {
            return;
        };
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => control.size = Some(size),
            zwlr_gamma_control_v1::Event::Failed => control.failed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_black_table_is_zeros_read_from_its_start() {
        let mut file = black_table(256).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len() as u64, table_bytes(256));
        assert_eq!(bytes.len(), 1536);
        assert!(bytes.iter().all(|&b| b == 0));
    }
}
