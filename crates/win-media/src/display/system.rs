//! Display facts and modes from the display configuration, monitor and GDI settings APIs.

use windows::core::BOOL;
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_ROTATION_ROTATE180, DISPLAYCONFIG_ROTATION_ROTATE270,
    DISPLAYCONFIG_ROTATION_ROTATE90, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsExW,
    GetMonitorInfoW, CDS_TEST, CDS_TYPE, DEVMODEW, DISPLAY_DEVICEW, DISP_CHANGE_SUCCESSFUL,
    DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};

use polter_win_system::display::display_id_for_path;

use super::{normalise_modes, Display, DpiAwareness, Mode, RawMode};
use crate::wide::{from_wide, to_wide};

/// Makes the process per-monitor DPI aware so coordinates and capture sizes are physical
/// pixels. Call once, before any window or display call.
pub fn enable_dpi_awareness() -> DpiAwareness {
    // SAFETY: plain call with a predefined context.
    if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.is_ok()
    {
        return DpiAwareness::PerMonitorV2;
    }
    // SAFETY: as above.
    if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) }.is_ok() {
        return DpiAwareness::PerMonitor;
    }
    DpiAwareness::Unchanged
}

/// Facts from the display configuration API, keyed by GDI name.
#[derive(Debug, Default, Clone)]
struct PathFacts {
    gdi_name: String,
    friendly: String,
    refresh_mhz: u32,
    rotation: u32,
    hdr: bool,
    sdr_white_nits: f32,
    adapter_luid: i64,
}

fn header<T>(
    kind: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_TYPE,
    luid: windows::Win32::Foundation::LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: std::mem::size_of::<T>() as u32,
        adapterId: luid,
        id,
    }
}

fn path_facts() -> Vec<PathFacts> {
    let mut paths_len = 0u32;
    let mut modes_len = 0u32;
    // SAFETY: valid out pointers.
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len) }
        .is_err()
    {
        return Vec::new();
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
    // SAFETY: buffers sized as the API asked; counts updated in place.
    let ok = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_len,
            paths.as_mut_ptr(),
            &mut modes_len,
            modes.as_mut_ptr(),
            None,
        )
    };
    if ok.is_err() {
        return Vec::new();
    }
    paths.truncate(paths_len as usize);
    let mut out = Vec::new();
    for p in &paths {
        let mut facts = PathFacts {
            sdr_white_nits: 80.0,
            ..PathFacts::default()
        };
        let src = p.sourceInfo;
        let tgt = p.targetInfo;
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                src.adapterId,
                src.id,
            ),
            ..Default::default()
        };
        // SAFETY: the header names the struct and its size.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }
        facts.gdi_name = from_wide(&source.viewGdiDeviceName);
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                tgt.adapterId,
                tgt.id,
            ),
            ..Default::default()
        };
        // SAFETY: as above.
        if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0 {
            facts.friendly = from_wide(&target.monitorFriendlyDeviceName);
        }
        let rate = tgt.refreshRate;
        if rate.Denominator != 0 {
            facts.refresh_mhz =
                (u64::from(rate.Numerator) * 1000 / u64::from(rate.Denominator)) as u32;
        }
        facts.rotation = match tgt.rotation {
            r if r == DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
            r if r == DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
            r if r == DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
            _ => 0,
        };
        let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                tgt.adapterId,
                tgt.id,
            ),
            ..Default::default()
        };
        // SAFETY: as above.
        if unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0 {
            // SAFETY: plain bitfield union read.
            let bits = unsafe { color.Anonymous.value };
            // Bit 0: supported, bit 1: enabled.
            facts.hdr = bits & 0b11 == 0b11;
        }
        if facts.hdr {
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    tgt.adapterId,
                    tgt.id,
                ),
                ..Default::default()
            };
            // SAFETY: as above.
            if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0
                && white.SDRWhiteLevel > 0
            {
                facts.sdr_white_nits = white.SDRWhiteLevel as f32 / 1000.0 * 80.0;
            }
        }
        facts.adapter_luid =
            (i64::from(src.adapterId.HighPart) << 32) | i64::from(src.adapterId.LowPart);
        out.push(facts);
    }
    out
}

struct MonitorEntry {
    gdi_name: String,
    rect: RECT,
    primary: bool,
    dpi: u32,
}

unsafe extern "system" fn monitor_proc(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` is the Vec passed by `monitors` and outlives the enumeration.
    let list = unsafe { &mut *(data.0 as *mut Vec<MonitorEntry>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: cbSize tells the API this is the extended struct.
    if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut MONITORINFO) }.as_bool() {
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: valid monitor and out pointers.
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
            dx = 96;
        }
        list.push(MonitorEntry {
            gdi_name: from_wide(&info.szDevice),
            rect: info.monitorInfo.rcMonitor,
            primary: info.monitorInfo.dwFlags & 1 != 0,
            dpi: dx.max(1),
        });
    }
    BOOL(1)
}

fn monitors() -> Vec<MonitorEntry> {
    let mut list: Vec<MonitorEntry> = Vec::new();
    // SAFETY: the callback only touches `list`, which lives across the call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_proc),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    list
}

/// Device interface path of the first monitor on a GDI output (`EnumDisplayDevicesW` with
/// `EDD_GET_DEVICE_INTERFACE_NAME`), the same source the system crate uses for display ids.
fn legacy_monitor_path(gdi_name: &str) -> Option<String> {
    let wide = to_wide(gdi_name);
    let mut dev = DISPLAY_DEVICEW {
        cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // EDD_GET_DEVICE_INTERFACE_NAME = 1.
    // SAFETY: NUL-terminated name and a sized struct.
    if unsafe { EnumDisplayDevicesW(PCWSTR(wide.as_ptr()), 0, &mut dev, 1) }.as_bool() {
        let id = from_wide(&dev.DeviceID);
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

fn current_mode(gdi_name: &str) -> Option<DEVMODEW> {
    let wide = to_wide(gdi_name);
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: NUL-terminated name and a sized struct.
    unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    }
    .as_bool()
    .then_some(mode)
}

/// Lists the active displays, primary first.
pub fn displays() -> Result<Vec<Display>, String> {
    let facts = path_facts();
    let mut list = Vec::new();
    for m in monitors() {
        let f = facts
            .iter()
            .find(|f| f.gdi_name.eq_ignore_ascii_case(&m.gdi_name))
            .cloned()
            .unwrap_or_else(|| PathFacts {
                gdi_name: m.gdi_name.clone(),
                sdr_white_nits: 80.0,
                ..PathFacts::default()
            });
        // Same path and id as the system crate, so both name a display alike.
        let device_path = legacy_monitor_path(&m.gdi_name).unwrap_or_else(|| m.gdi_name.clone());
        let pw = (m.rect.right - m.rect.left).max(0) as u32;
        let ph = (m.rect.bottom - m.rect.top).max(0) as u32;
        let scale = f64::from(m.dpi) / 96.0;
        let mut refresh_mhz = f.refresh_mhz;
        if refresh_mhz == 0 {
            if let Some(mode) = current_mode(&m.gdi_name) {
                if mode.dmDisplayFrequency > 1 {
                    refresh_mhz = mode.dmDisplayFrequency * 1000;
                }
            }
        }
        list.push(Display {
            id: display_id_for_path(&device_path),
            name: if f.friendly.is_empty() {
                m.gdi_name.clone()
            } else {
                f.friendly.clone()
            },
            gdi_name: m.gdi_name.clone(),
            device_path,
            x: m.rect.left,
            y: m.rect.top,
            width: (f64::from(pw) / scale).round() as u32,
            height: (f64::from(ph) / scale).round() as u32,
            pixel_width: pw,
            pixel_height: ph,
            scale,
            refresh_mhz,
            primary: m.primary,
            rotation: f.rotation,
            hdr: f.hdr,
            sdr_white_nits: f.sdr_white_nits,
            adapter_luid: f.adapter_luid,
        });
    }
    if list.is_empty() {
        return Err("no active display".into());
    }
    list.sort_by_key(|d| (!d.primary, d.x, d.y));
    Ok(list)
}

/// Finds a display by id.
pub fn display(id: u32) -> Option<Display> {
    displays().ok()?.into_iter().find(|d| d.id == id)
}

/// Lists the modes of a display in its current orientation.
pub fn modes(id: u32) -> Result<Vec<Mode>, String> {
    let d = display(id).ok_or("unknown display")?;
    let wide = to_wide(&d.gdi_name);
    let current = current_mode(&d.gdi_name).ok_or("cannot read the current mode")?;
    // SAFETY: reading the display-orientation member of the anonymous union, which is the
    // display variant for display devices.
    let orientation = unsafe { current.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
    let mut raw = Vec::new();
    for index in 0..4096u32 {
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: NUL-terminated name and a sized struct.
        if !unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(wide.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(index),
                &mut mode,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        }
        .as_bool()
        {
            break;
        }
        // SAFETY: as above.
        let o = unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
        raw.push(RawMode {
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            hz: mode.dmDisplayFrequency,
            bits: mode.dmBitsPerPel,
            orientation: o,
        });
    }
    Ok(normalise_modes(&raw, orientation))
}

/// Switches a display to `mode` for this session only (not saved to the registry), after
/// the driver accepted it in a test call. Undo with [`restore_mode`].
pub fn set_mode(id: u32, mode: Mode) -> Result<(), String> {
    let d = display(id).ok_or("unknown display")?;
    let wide = to_wide(&d.gdi_name);
    let mut dm = current_mode(&d.gdi_name).ok_or("cannot read the current mode")?;
    // DEVMODE sizes are as shown (rotation applied), like `Mode`; the orientation is kept.
    dm.dmPelsWidth = mode.width;
    dm.dmPelsHeight = mode.height;
    dm.dmDisplayFrequency = mode.hz;
    dm.dmBitsPerPel = 32;
    dm.dmFields =
        DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_BITSPERPEL | DM_DISPLAYORIENTATION;
    // SAFETY: NUL-terminated name and a filled DEVMODE.
    let test =
        unsafe { ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&dm), None, CDS_TEST, None) };
    if test != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "the display does not accept {}x{}@{} (code {})",
            mode.width, mode.height, mode.hz, test.0
        ));
    }
    // SAFETY: as above; flags 0 means a dynamic, unsaved change.
    let applied = unsafe {
        ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&dm), None, CDS_TYPE(0), None)
    };
    if applied != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "switching to {}x{}@{} failed (code {})",
            mode.width, mode.height, mode.hz, applied.0
        ));
    }
    Ok(())
}

/// Returns a display to the mode saved in the registry (what it had before [`set_mode`]).
pub fn restore_mode(id: u32) -> Result<(), String> {
    let d = display(id).ok_or("unknown display")?;
    let wide = to_wide(&d.gdi_name);
    // SAFETY: a NULL mode restores the registry settings.
    let r =
        unsafe { ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), None, None, CDS_TYPE(0), None) };
    if r == DISP_CHANGE_SUCCESSFUL {
        Ok(())
    } else {
        Err(format!("restoring the display mode failed (code {})", r.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_the_system_crate() {
        let path = r"\\?\DISPLAY#DEL40F7#5&1&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        assert_eq!(
            display_id_for_path(path),
            display_id_for_path(&path.to_lowercase())
        );
        assert_ne!(display_id_for_path(path), 0);
    }

    /// Lists the real displays with their modes.
    #[test]
    fn lists_displays_on_this_machine() {
        enable_dpi_awareness();
        let list = displays().expect("display list");
        eprintln!("{list:#?}");
        assert!(list.iter().any(|d| d.primary));
        for d in &list {
            assert_ne!(d.id, 0);
            assert!(d.pixel_width > 0 && d.pixel_height > 0);
            let m = modes(d.id).expect("modes");
            eprintln!("{} modes, first {:?}", m.len(), m.first());
        }
    }
}
