//! Blacks out the physical displays while the picture sent to viewers stays as it is.
//!
//! - X11: every CRTC with a gamma table gets all-zero RandR gamma ramps; the ramps it had are
//!   saved first and put back by [`light_up`]. Screen capture reads the frame buffer, before
//!   the CRTC applies its gamma table, so the stream is unchanged. The X server keeps the
//!   ramps after a client exits, so a host that dies while the displays are dark would leave
//!   them black: the saved ramps are also written to a record in the runtime directory while
//!   dark, and the next start ([`blackout_offered`], which the host asks once when it starts)
//!   puts them back. The packaged user service restarts the host five seconds after a crash.
//! - wlroots: the outputs get all-zero tables through wlr-gamma-control (see [`super::wl_gamma`]);
//!   the compositor puts the gamma back itself when the connection closes, even after a crash.
//! - GNOME and KDE Plasma on Wayland offer no way to change the gamma from outside: not offered.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use polter_brand::CLI_NAME;
use polter_desktop::Desktop;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::Window;
use x11rb::rust_connection::RustConnection;

use super::wl_gamma;

/// Ramps saved before the X11 CRTCs were darkened.
static SAVED: Mutex<Saved> = Mutex::new(Saved(BTreeMap::new()));

/// The desktop of this session, looked at once.
fn desktop() -> &'static Desktop {
    static DESKTOP: OnceLock<Desktop> = OnceLock::new();
    DESKTOP.get_or_init(polter_desktop::detect)
}

/// Whether this session can black out its displays: X11 with RandR gamma tables, or a wlroots
/// compositor with gamma control. On X11 it first lights up displays an earlier run left dark.
pub fn blackout_offered() -> bool {
    match desktop() {
        Desktop::X11 => {
            recover_x11();
            XPanel::connect().is_ok_and(|panel| panel.crtcs().is_ok_and(|c| !c.is_empty()))
        }
        Desktop::Wlroots => wl_gamma::offered(),
        Desktop::Portal | Desktop::Unsupported(_) => false,
    }
}

/// Turns every physical display black; the number of displays that took it.
pub fn black_out() -> usize {
    match desktop() {
        Desktop::X11 => {
            let Ok(panel) = XPanel::connect() else {
                return 0;
            };
            let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
            saved.darken(&panel, &|saved| write_record(saved))
        }
        Desktop::Wlroots => wl_gamma::black_out(),
        Desktop::Portal | Desktop::Unsupported(_) => 0,
    }
}

/// Puts every display's colours back.
pub fn light_up() {
    match desktop() {
        Desktop::X11 => {
            let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
            if saved.0.is_empty() {
                return;
            }
            match XPanel::connect() {
                Ok(panel) => saved.restore(&panel),
                // The X server is gone, and its gamma with it.
                Err(_) => saved.0.clear(),
            }
            remove_record();
        }
        Desktop::Wlroots => wl_gamma::light_up(),
        Desktop::Portal | Desktop::Unsupported(_) => {}
    }
}

/// The three gamma ramps of one CRTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ramps {
    pub red: Vec<u16>,
    pub green: Vec<u16>,
    pub blue: Vec<u16>,
}

impl Ramps {
    /// All-black ramps of `size` entries.
    pub fn black(size: usize) -> Ramps {
        Ramps {
            red: vec![0; size],
            green: vec![0; size],
            blue: vec![0; size],
        }
    }

    /// Straight ramps from black to full, as X sets them by default.
    pub fn identity(size: usize) -> Ramps {
        let step = |i: usize| (i * 0xffff / size.saturating_sub(1).max(1)) as u16;
        let ramp: Vec<u16> = (0..size).map(step).collect();
        Ramps {
            red: ramp.clone(),
            green: ramp.clone(),
            blue: ramp,
        }
    }

    /// Whether every entry is zero, so the CRTC shows black.
    pub fn is_black(&self) -> bool {
        [&self.red, &self.green, &self.blue]
            .iter()
            .all(|ramp| ramp.iter().all(|&v| v == 0))
    }

    fn len(&self) -> usize {
        self.red.len()
    }
}

/// CRTC gamma tables: the X server, or a double in tests.
pub(crate) trait GammaPanel {
    /// The CRTCs that have a gamma table, with its size.
    fn crtcs(&self) -> Result<Vec<(u32, usize)>, String>;
    /// A CRTC's current ramps.
    fn ramps(&self, crtc: u32) -> Result<Ramps, String>;
    /// Sets a CRTC's ramps.
    fn set_ramps(&self, crtc: u32, ramps: &Ramps) -> Result<(), String>;
}

/// The ramps each darkened CRTC had before.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Saved(pub BTreeMap<u32, Ramps>);

impl Saved {
    /// Darkens every CRTC, saving each one's ramps the first time it is seen and calling
    /// `keep` with what is saved before any CRTC turns black; how many CRTCs took it.
    ///
    /// Ramps that are black already (an earlier run died while dark and left no record) or
    /// that do not fit the table are saved as straight ramps, so lighting up never stays dark.
    pub fn darken(&mut self, panel: &dyn GammaPanel, keep: &dyn Fn(&Saved)) -> usize {
        let Ok(crtcs) = panel.crtcs() else {
            return 0;
        };
        let mut added = false;
        for &(crtc, size) in &crtcs {
            if self.0.contains_key(&crtc) {
                continue;
            }
            let ramps = match panel.ramps(crtc) {
                Ok(r) if r.len() == size && !r.is_black() => r,
                _ => Ramps::identity(size),
            };
            self.0.insert(crtc, ramps);
            added = true;
        }
        if added {
            keep(self);
        }
        crtcs
            .into_iter()
            .filter(|&(crtc, size)| panel.set_ramps(crtc, &Ramps::black(size)).is_ok())
            .count()
    }

    /// Puts every saved ramp back and forgets them.
    pub fn restore(&mut self, panel: &dyn GammaPanel) {
        for (crtc, ramps) in std::mem::take(&mut self.0) {
            if let Err(e) = panel.set_ramps(crtc, &ramps) {
                eprintln!("Cannot put the gamma of CRTC {crtc} back: {e}");
            }
        }
    }

    /// The record written while dark: one line per CRTC, `crtc red green blue`, each ramp as
    /// comma-separated numbers.
    pub fn encode(&self) -> String {
        let list = |ramp: &[u16]| {
            ramp.iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
        self.0
            .iter()
            .map(|(crtc, r)| {
                format!(
                    "{crtc} {} {} {}\n",
                    list(&r.red),
                    list(&r.green),
                    list(&r.blue)
                )
            })
            .collect()
    }

    /// Reads a record back; lines that do not parse are left out.
    pub fn decode(text: &str) -> Saved {
        let ramp = |s: &str| -> Option<Vec<u16>> { s.split(',').map(|v| v.parse().ok()).collect() };
        let line = |l: &str| -> Option<(u32, Ramps)> {
            let mut parts = l.split_whitespace();
            let crtc = parts.next()?.parse().ok()?;
            let ramps = Ramps {
                red: ramp(parts.next()?)?,
                green: ramp(parts.next()?)?,
                blue: ramp(parts.next()?)?,
            };
            let even = ramps.green.len() == ramps.len() && ramps.blue.len() == ramps.len();
            (parts.next().is_none() && even && ramps.len() > 0).then_some((crtc, ramps))
        };
        Saved(text.lines().filter_map(line).collect())
    }
}

/// Where the saved ramps of an X display are kept while it is dark.
fn record_path() -> Option<PathBuf> {
    let display = std::env::var("DISPLAY").ok()?;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    Some(dir.join(record_name(&display)))
}

/// File name of the record of `display`, for example `polter-gamma-_0` for `:0`.
fn record_name(display: &str) -> String {
    let safe: String = display
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{CLI_NAME}-gamma-{safe}")
}

fn write_record(saved: &Saved) {
    let Some(path) = record_path() else {
        return;
    };
    if let Err(e) = std::fs::write(&path, saved.encode()) {
        eprintln!("Cannot keep the display gamma in {}: {e}", path.display());
    }
}

fn remove_record() {
    if let Some(path) = record_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// Puts back the ramps an earlier run saved and could not restore.
fn recover_x11() {
    let Some(path) = record_path() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut saved = Saved::decode(&text);
    if !saved.0.is_empty() {
        match XPanel::connect() {
            Ok(panel) => {
                eprintln!("Lighting up the displays an earlier run left dark");
                saved.restore(&panel);
            }
            Err(_) => return,
        }
    }
    let _ = std::fs::remove_file(path);
}

/// The CRTCs of the X screen.
struct XPanel {
    conn: RustConnection,
    root: Window,
}

impl XPanel {
    fn connect() -> Result<XPanel, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let root = conn.setup().roots[screen].root;
        conn.extension_information(randr::X11_EXTENSION_NAME)
            .map_err(|e| e.to_string())?
            .ok_or("the X server lacks RandR")?;
        let version = conn
            .randr_query_version(1, 2)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        if (version.major_version, version.minor_version) < (1, 2) {
            return Err("RandR 1.2 or later is needed".into());
        }
        Ok(XPanel { conn, root })
    }
}

impl GammaPanel for XPanel {
    fn crtcs(&self) -> Result<Vec<(u32, usize)>, String> {
        let resources = self
            .conn
            .randr_get_screen_resources_current(self.root)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        Ok(resources
            .crtcs
            .into_iter()
            .filter_map(|crtc| {
                let size = self
                    .conn
                    .randr_get_crtc_gamma_size(crtc)
                    .ok()?
                    .reply()
                    .ok()?;
                (size.size > 0).then_some((crtc, usize::from(size.size)))
            })
            .collect())
    }

    fn ramps(&self, crtc: u32) -> Result<Ramps, String> {
        let r = self
            .conn
            .randr_get_crtc_gamma(crtc)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        Ok(Ramps {
            red: r.red,
            green: r.green,
            blue: r.blue,
        })
    }

    fn set_ramps(&self, crtc: u32, ramps: &Ramps) -> Result<(), String> {
        self.conn
            .randr_set_crtc_gamma(crtc, &ramps.red, &ramps.green, &ramps.blue)
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// CRTCs in memory; `broken` ones refuse new ramps.
    struct FakePanel {
        tables: RefCell<BTreeMap<u32, Ramps>>,
        broken: Vec<u32>,
    }

    impl FakePanel {
        fn new(tables: &[(u32, Ramps)]) -> FakePanel {
            FakePanel {
                tables: RefCell::new(tables.iter().cloned().collect()),
                broken: Vec::new(),
            }
        }

        fn table(&self, crtc: u32) -> Ramps {
            self.tables.borrow()[&crtc].clone()
        }
    }

    impl GammaPanel for FakePanel {
        fn crtcs(&self) -> Result<Vec<(u32, usize)>, String> {
            Ok(self
                .tables
                .borrow()
                .iter()
                .map(|(&c, r)| (c, r.len()))
                .collect())
        }
        fn ramps(&self, crtc: u32) -> Result<Ramps, String> {
            self.tables
                .borrow()
                .get(&crtc)
                .cloned()
                .ok_or("no CRTC".into())
        }
        fn set_ramps(&self, crtc: u32, ramps: &Ramps) -> Result<(), String> {
            if self.broken.contains(&crtc) {
                return Err("BadMatch".into());
            }
            self.tables.borrow_mut().insert(crtc, ramps.clone());
            Ok(())
        }
    }

    fn warm(size: usize) -> Ramps {
        Ramps {
            red: vec![9; size],
            green: vec![7; size],
            blue: vec![5; size],
        }
    }

    #[test]
    fn identity_ramps_run_from_black_to_full() {
        let r = Ramps::identity(256);
        assert_eq!((r.red[0], r.red[255]), (0, 0xffff));
        assert_eq!(u32::from(r.red[128]), 128 * 0xffff / 255);
        assert_eq!(r.red, r.blue);
        assert!(Ramps::black(4).is_black());
        assert!(!r.is_black());
        assert_eq!(Ramps::identity(1).red, [0]);
    }

    #[test]
    fn darkening_saves_the_ramps_once_and_lighting_up_puts_them_back() {
        let panel = FakePanel::new(&[(63, warm(256)), (64, Ramps::identity(1024))]);
        let mut saved = Saved::default();
        let kept = RefCell::new(Vec::new());
        let keep = |s: &Saved| kept.borrow_mut().push(s.clone());
        assert_eq!(saved.darken(&panel, &keep), 2);
        assert!(panel.table(63).is_black() && panel.table(64).is_black());
        // The record is written before anything turns black, and only when something new is saved.
        assert_eq!(kept.borrow().len(), 1);
        assert_eq!(kept.borrow()[0].0[&63], warm(256));
        // Darkening again (a reset table) keeps the ramps from before.
        panel.set_ramps(63, &Ramps::identity(256)).unwrap();
        assert_eq!(saved.darken(&panel, &keep), 2);
        assert_eq!(kept.borrow().len(), 1);
        saved.restore(&panel);
        assert_eq!(panel.table(63), warm(256));
        assert_eq!(panel.table(64), Ramps::identity(1024));
        assert!(saved.0.is_empty());
    }

    #[test]
    fn black_or_odd_ramps_are_saved_as_straight_ones() {
        let panel = FakePanel::new(&[(1, Ramps::black(256))]);
        let mut saved = Saved::default();
        saved.darken(&panel, &|_| {});
        saved.restore(&panel);
        assert_eq!(panel.table(1), Ramps::identity(256));
    }

    #[test]
    fn a_crtc_that_refuses_is_not_counted() {
        let mut panel = FakePanel::new(&[(1, warm(8)), (2, warm(8))]);
        panel.broken.push(2);
        assert_eq!(Saved::default().darken(&panel, &|_| {}), 1);
    }

    #[test]
    fn the_record_reads_back_and_skips_garbage() {
        let mut saved = Saved::default();
        saved.0.insert(63, warm(3));
        saved.0.insert(70, Ramps::identity(4));
        let text = saved.encode();
        assert_eq!(text.lines().next(), Some("63 9,9,9 7,7,7 5,5,5"));
        assert_eq!(Saved::decode(&text), saved);
        let bad = "x 1 2 3\n5 1,2 1 1\n6 1 1\n7 1 1 1 1\n8 1,x 1,1 1,1\n9 4 5 6\n";
        let read = Saved::decode(bad);
        assert_eq!(read.0.keys().copied().collect::<Vec<_>>(), [9]);
        assert!(Saved::decode("").0.is_empty());
    }

    #[test]
    fn record_names_are_plain_file_names() {
        assert_eq!(record_name(":0"), format!("{CLI_NAME}-gamma-_0"));
        assert_eq!(
            record_name("host/x:1.0"),
            format!("{CLI_NAME}-gamma-host_x_1_0")
        );
    }
}
