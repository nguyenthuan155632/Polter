//! Monitors in virtual-desktop pixels and their stable display ids.
//!
//! The process is per-monitor DPI aware (the manifest says so; [`make_dpi_aware`] does the same
//! at run time), so every rectangle here is in physical pixels of the virtual desktop. Monitors
//! left of or above the primary one have negative coordinates.

use std::mem::size_of;

use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR,
    MONITORINFOEXW,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::wide::from_wide;

/// A rectangle in virtual-desktop pixels; `right` and `bottom` are exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge (exclusive).
    pub right: i32,
    /// Bottom edge (exclusive).
    pub bottom: i32,
}

impl Rect {
    /// Width in pixels (0 when empty).
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    /// Height in pixels (0 when empty).
    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    fn from_win(r: &RECT) -> Rect {
        Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// One monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// Display id: derived from the monitor's device interface path, stable across restarts
    /// and reconnects, never 0. See [`display_id_for_path`].
    pub id: u32,
    /// GDI device name, for example `\\.\DISPLAY1` (may change between boots).
    pub device: String,
    /// Device interface path of the monitor, the stable part of its identity.
    pub path: String,
    /// Monitor rectangle in virtual-desktop pixels.
    pub rect: Rect,
    /// Work area (without the taskbar).
    pub work: Rect,
    /// Effective DPI (96 = 100 %).
    pub dpi: u32,
    /// Whether this is the primary monitor (its top-left corner is 0,0).
    pub primary: bool,
}

/// The display id for a monitor path: FNV-1a over the upper-cased UTF-8 bytes, 0 mapped to 1.
pub fn display_id_for_path(path: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for b in path.to_uppercase().bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Makes the process per-monitor DPI aware (v2) when the manifest did not already. Errors are
/// ignored: the call fails when the awareness was set before, which is the wanted state.
pub fn make_dpi_aware() {
    // SAFETY: plain call with a predefined context value.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The bounding rectangle of all monitors.
pub fn virtual_screen() -> Rect {
    // SAFETY: GetSystemMetrics takes an index and touches no memory.
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        Rect {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

unsafe extern "system" fn collect(
    monitor: HMONITOR,
    _dc: HDC,
    _clip: *mut RECT,
    data: LPARAM,
) -> i32 {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed by `monitors` for this enumeration.
    let list = unsafe { &mut *(data as *mut Vec<HMONITOR>) };
    list.push(monitor);
    1
}

fn interface_path(device: &[u16]) -> Option<String> {
    let mut dd: DISPLAY_DEVICEW = unsafe_zeroed();
    dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
    // SAFETY: `device` is NUL-terminated (it comes from MONITORINFOEXW) and `dd` is a sized,
    // writable DISPLAY_DEVICEW.
    let ok =
        unsafe { EnumDisplayDevicesW(device.as_ptr(), 0, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME) };
    if ok == 0 {
        return None;
    }
    let path = from_wide(&dd.DeviceID);
    (!path.is_empty()).then_some(path)
}

fn unsafe_zeroed<T>() -> T {
    // SAFETY: only used for plain C structures of integers and arrays, for which all-zero is valid.
    unsafe { std::mem::zeroed() }
}

/// Every attached monitor, primary first.
pub fn monitors() -> Vec<Monitor> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut handles as *mut Vec<HMONITOR> as LPARAM,
        )
    };
    let mut out = Vec::new();
    for handle in handles {
        let mut info: MONITORINFOEXW = unsafe_zeroed();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a sized MONITORINFOEXW; the handle comes from the enumeration.
        if unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut _) } == 0 {
            continue;
        }
        let device = from_wide(&info.szDevice);
        let path = interface_path(&info.szDevice).unwrap_or_else(|| device.clone());
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: valid monitor handle and two writable out values.
        if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } != 0 {
            dx = 96;
        }
        out.push(Monitor {
            id: display_id_for_path(&path),
            device,
            path,
            rect: Rect::from_win(&info.monitorInfo.rcMonitor),
            work: Rect::from_win(&info.monitorInfo.rcWork),
            dpi: dx,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    out.sort_by_key(|m| !m.primary);
    out
}

/// The monitor with display id `id`.
pub fn monitor(id: u32) -> Option<Monitor> {
    monitors().into_iter().find(|m| m.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_case_insensitive_and_never_zero() {
        let a = display_id_for_path(
            r"\\?\DISPLAY#GSM5B09#5&1a2b3c&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
        );
        let b = display_id_for_path(
            r"\\?\display#gsm5b09#5&1A2B3C&0&uid4352#{E6F07B5F-EE97-4A90-B076-33F57BF4EAA7}",
        );
        assert_eq!(a, b);
        assert_ne!(a, 0);
        assert_ne!(a, display_id_for_path(r"\\.\DISPLAY2"));
    }

    #[test]
    fn lists_at_least_one_monitor_inside_the_virtual_screen() {
        make_dpi_aware();
        let all = monitors();
        assert!(!all.is_empty());
        assert!(all[0].primary);
        assert_eq!((all[0].rect.left, all[0].rect.top), (0, 0));
        let v = virtual_screen();
        for m in &all {
            assert!(m.id != 0 && m.rect.width() > 0 && m.dpi >= 96, "{m:?}");
            assert!(
                m.rect.left >= v.left && m.rect.right <= v.right,
                "{m:?} {v:?}"
            );
            assert_eq!(monitor(m.id).as_ref(), Some(m));
        }
    }
}
