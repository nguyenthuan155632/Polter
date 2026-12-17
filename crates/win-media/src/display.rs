//! Display list, per-monitor DPI awareness, mode listing and switching.
//!
//! Positions and pixel sizes are physical pixels of the virtual desktop; that is what the
//! process sees once it is per-monitor DPI aware (call `enable_dpi_awareness` first thing).
//! `width`/`height` are the logical size (pixels divided by the scale).

use std::collections::BTreeSet;

#[cfg(target_os = "windows")]
mod system;
#[cfg(target_os = "windows")]
pub use system::{display, displays, enable_dpi_awareness, modes, restore_mode, set_mode};

/// One active display.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    /// Stable id, the same as the system crate gives the monitor: FNV-1a of the upper-cased
    /// monitor device interface path (the GDI name when there is none), never 0.
    pub id: u32,
    /// Friendly monitor name, for example `DELL U2720Q`; the GDI name when unknown.
    pub name: String,
    /// GDI device name, for example `\\.\DISPLAY1`; used to open and configure it.
    pub gdi_name: String,
    /// Monitor device interface path, the source of `id`; the GDI name when unknown.
    pub device_path: String,
    /// Left edge on the virtual desktop, physical pixels.
    pub x: i32,
    /// Top edge on the virtual desktop, physical pixels.
    pub y: i32,
    /// Logical width (pixels / scale).
    pub width: u32,
    /// Logical height.
    pub height: u32,
    /// Width in pixels, as shown (rotation applied).
    pub pixel_width: u32,
    /// Height in pixels, as shown.
    pub pixel_height: u32,
    /// Scale factor (effective DPI / 96).
    pub scale: f64,
    /// Refresh rate in millihertz, 0 when unknown.
    pub refresh_mhz: u32,
    /// Whether this is the primary display.
    pub primary: bool,
    /// Clockwise rotation in degrees (0, 90, 180, 270).
    pub rotation: u32,
    /// Whether advanced colour (HDR) is enabled on it.
    pub hdr: bool,
    /// SDR white level in nits (80 when unknown or not HDR).
    pub sdr_white_nits: f32,
    /// LUID of the adapter driving it, as `(high << 32) | low`; 0 when unknown.
    pub adapter_luid: i64,
}

/// DPI awareness the process ended up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwareness {
    /// Per-monitor v2 (Windows 10 1703 and later).
    PerMonitorV2,
    /// Per-monitor v1.
    PerMonitor,
    /// Already set before (manifest or an earlier call); left alone.
    Unchanged,
}

/// One display mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    /// Width in pixels, as shown (rotation applied).
    pub width: u32,
    /// Height in pixels, as shown.
    pub height: u32,
    /// Refresh rate in Hz (Windows reports integers here).
    pub hz: u32,
}

/// Modes as `EnumDisplaySettings` lists them: native orientation with an orientation field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMode {
    /// `dmPelsWidth`.
    pub width: u32,
    /// `dmPelsHeight`.
    pub height: u32,
    /// `dmDisplayFrequency`.
    pub hz: u32,
    /// `dmBitsPerPel`.
    pub bits: u32,
    /// `dmDisplayOrientation` (0..=3, quarter turns).
    pub orientation: u32,
}

/// The distinct 32-bit modes shown in the current orientation, largest first.
pub fn normalise_modes(raw: &[RawMode], current_orientation: u32) -> Vec<Mode> {
    let mut set = BTreeSet::new();
    for m in raw {
        if m.bits != 32 || m.width == 0 || m.height == 0 {
            continue;
        }
        // Rotate modes reported in another orientation into the current one.
        let quarter = (m.orientation + current_orientation) % 2 == 1;
        let (w, h) = if quarter {
            (m.height, m.width)
        } else {
            (m.width, m.height)
        };
        set.insert(Mode {
            width: w,
            height: h,
            hz: m.hz.max(1),
        });
    }
    set.into_iter().rev().collect()
}

/// The mode to switch to for a wanted size: an exact size match with the refresh rate
/// closest to `current_hz` (higher wins a tie), else the largest mode that fits inside the
/// wanted size with the same aspect ratio, else `None`.
pub fn pick_mode(modes: &[Mode], want_w: u32, want_h: u32, current_hz: u32) -> Option<Mode> {
    let by_rate = |a: &&Mode, b: &&Mode| {
        let da = a.hz.abs_diff(current_hz);
        let db = b.hz.abs_diff(current_hz);
        db.cmp(&da).then(a.hz.cmp(&b.hz))
    };
    if let Some(m) = modes
        .iter()
        .filter(|m| m.width == want_w && m.height == want_h)
        .max_by(by_rate)
    {
        return Some(*m);
    }
    let same_aspect = |m: &Mode| {
        u64::from(m.width) * u64::from(want_h) == u64::from(m.height) * u64::from(want_w)
    };
    let best_size = modes
        .iter()
        .filter(|m| m.width <= want_w && m.height <= want_h && same_aspect(m))
        .map(|m| (m.width, m.height))
        .max()?;
    modes
        .iter()
        .filter(|m| (m.width, m.height) == best_size)
        .max_by(by_rate)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(width: u32, height: u32, hz: u32) -> RawMode {
        RawMode {
            width,
            height,
            hz,
            bits: 32,
            orientation: 0,
        }
    }

    #[test]
    fn modes_are_deduplicated_and_rotated() {
        let list = [
            raw(1920, 1080, 60),
            raw(1920, 1080, 60),
            raw(1280, 720, 60),
            RawMode {
                bits: 16,
                ..raw(800, 600, 60)
            },
        ];
        let m = normalise_modes(&list, 0);
        assert_eq!(
            m,
            vec![
                Mode {
                    width: 1920,
                    height: 1080,
                    hz: 60
                },
                Mode {
                    width: 1280,
                    height: 720,
                    hz: 60
                }
            ]
        );
        let portrait = normalise_modes(&list, 1);
        assert_eq!(
            portrait[0],
            Mode {
                width: 1080,
                height: 1920,
                hz: 60
            }
        );
    }

    #[test]
    fn pick_prefers_exact_size_and_close_rate() {
        let modes = [
            Mode {
                width: 2560,
                height: 1440,
                hz: 144,
            },
            Mode {
                width: 2560,
                height: 1440,
                hz: 60,
            },
            Mode {
                width: 1920,
                height: 1080,
                hz: 120,
            },
            Mode {
                width: 1920,
                height: 1080,
                hz: 60,
            },
            Mode {
                width: 1280,
                height: 720,
                hz: 60,
            },
            Mode {
                width: 1280,
                height: 1024,
                hz: 75,
            },
        ];
        assert_eq!(
            pick_mode(&modes, 1920, 1080, 60),
            Some(Mode {
                width: 1920,
                height: 1080,
                hz: 60
            })
        );
        assert_eq!(
            pick_mode(&modes, 1920, 1080, 144),
            Some(Mode {
                width: 1920,
                height: 1080,
                hz: 120
            })
        );
        // No exact match: largest same-aspect mode that fits.
        assert_eq!(
            pick_mode(&modes, 2000, 1125, 60),
            Some(Mode {
                width: 1920,
                height: 1080,
                hz: 60
            })
        );
        assert_eq!(pick_mode(&modes, 640, 480, 60), None);
    }
}
