//! Key code tables and the pure coordinate, button, wheel and modifier mappings.

#[cfg(target_os = "macos")]
use objc2_core_foundation::{CGFloat, CGPoint, CGRect};
#[cfg(target_os = "macos")]
use objc2_core_graphics::CGEventFlags;

/// A virtual hardware key code of HIToolbox (`CGKeyCode`).
pub type CGKeyCode = u16;

/// DOM physical key codes mapped to the virtual hardware key codes of HIToolbox (`Events.h`).
pub const VIRTUAL_KEYS: &[(&str, CGKeyCode)] = &[
    ("KeyA", 0x00),
    ("KeyS", 0x01),
    ("KeyD", 0x02),
    ("KeyF", 0x03),
    ("KeyH", 0x04),
    ("KeyG", 0x05),
    ("KeyZ", 0x06),
    ("KeyX", 0x07),
    ("KeyC", 0x08),
    ("KeyV", 0x09),
    ("IntlBackslash", 0x0A),
    ("KeyB", 0x0B),
    ("KeyQ", 0x0C),
    ("KeyW", 0x0D),
    ("KeyE", 0x0E),
    ("KeyR", 0x0F),
    ("KeyY", 0x10),
    ("KeyT", 0x11),
    ("Digit1", 0x12),
    ("Digit2", 0x13),
    ("Digit3", 0x14),
    ("Digit4", 0x15),
    ("Digit6", 0x16),
    ("Digit5", 0x17),
    ("Equal", 0x18),
    ("Digit9", 0x19),
    ("Digit7", 0x1A),
    ("Minus", 0x1B),
    ("Digit8", 0x1C),
    ("Digit0", 0x1D),
    ("BracketRight", 0x1E),
    ("KeyO", 0x1F),
    ("KeyU", 0x20),
    ("BracketLeft", 0x21),
    ("KeyI", 0x22),
    ("KeyP", 0x23),
    ("Enter", 0x24),
    ("KeyL", 0x25),
    ("KeyJ", 0x26),
    ("Quote", 0x27),
    ("KeyK", 0x28),
    ("Semicolon", 0x29),
    ("Backslash", 0x2A),
    ("Comma", 0x2B),
    ("Slash", 0x2C),
    ("KeyN", 0x2D),
    ("KeyM", 0x2E),
    ("Period", 0x2F),
    ("Tab", 0x30),
    ("Space", 0x31),
    ("Backquote", 0x32),
    ("Backspace", 0x33),
    ("Escape", 0x35),
    ("MetaRight", 0x36),
    ("MetaLeft", 0x37),
    ("ShiftLeft", 0x38),
    ("CapsLock", 0x39),
    ("AltLeft", 0x3A),
    ("ControlLeft", 0x3B),
    ("ShiftRight", 0x3C),
    ("AltRight", 0x3D),
    ("ControlRight", 0x3E),
    ("Fn", 0x3F),
    ("F17", 0x40),
    ("NumpadDecimal", 0x41),
    ("NumpadMultiply", 0x43),
    ("NumpadAdd", 0x45),
    ("NumLock", 0x47),
    ("AudioVolumeUp", 0x48),
    ("AudioVolumeDown", 0x49),
    ("AudioVolumeMute", 0x4A),
    ("NumpadDivide", 0x4B),
    ("NumpadEnter", 0x4C),
    ("NumpadSubtract", 0x4E),
    ("F18", 0x4F),
    ("F19", 0x50),
    ("NumpadEqual", 0x51),
    ("Numpad0", 0x52),
    ("Numpad1", 0x53),
    ("Numpad2", 0x54),
    ("Numpad3", 0x55),
    ("Numpad4", 0x56),
    ("Numpad5", 0x57),
    ("Numpad6", 0x58),
    ("Numpad7", 0x59),
    ("F20", 0x5A),
    ("Numpad8", 0x5B),
    ("Numpad9", 0x5C),
    ("IntlYen", 0x5D),
    ("IntlRo", 0x5E),
    ("NumpadComma", 0x5F),
    ("F5", 0x60),
    ("F6", 0x61),
    ("F7", 0x62),
    ("F3", 0x63),
    ("F8", 0x64),
    ("F9", 0x65),
    ("Lang2", 0x66),
    ("F11", 0x67),
    ("Lang1", 0x68),
    ("F13", 0x69),
    ("F16", 0x6A),
    ("F14", 0x6B),
    ("F10", 0x6D),
    ("F12", 0x6F),
    ("F15", 0x71),
    ("Insert", 0x72),
    ("Help", 0x72),
    ("Home", 0x73),
    ("PageUp", 0x74),
    ("Delete", 0x75),
    ("F4", 0x76),
    ("End", 0x77),
    ("F2", 0x78),
    ("PageDown", 0x79),
    ("F1", 0x7A),
    ("ArrowLeft", 0x7B),
    ("ArrowRight", 0x7C),
    ("ArrowDown", 0x7D),
    ("ArrowUp", 0x7E),
];

/// Virtual key code of the Fn key.
pub const FN_VIRTUAL_KEY: CGKeyCode = 0x3F;

/// Virtual key codes of the modifier keys (0x36 to 0x3F), which post as flags-changed events.
pub const MODIFIER_CODES: std::ops::RangeInclusive<CGKeyCode> = 0x36..=0x3F;

/// Virtual key code for a DOM `KeyboardEvent.code`.
pub fn mac_keycode(code: &str) -> Option<CGKeyCode> {
    VIRTUAL_KEYS
        .iter()
        .find(|(name, _)| *name == code)
        .map(|&(_, key)| key)
}

/// Whether a virtual key is a modifier key.
pub fn is_modifier_key(key: CGKeyCode) -> bool {
    MODIFIER_CODES.contains(&key)
}

/// Quartz button number for a DOM button: 0 left, 1 middle, 2 right, 3 back, 4 forward.
pub fn quartz_button(dom_button: i64) -> Option<i64> {
    match dom_button {
        0 => Some(0),
        1 => Some(2),
        2 => Some(1),
        3 => Some(3),
        4 => Some(4),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
/// Event flags for the wire modifier bits (1 Shift, 2 Control, 4 Option, 8 Command, 16 Caps Lock).
pub fn flags_from_bits(bits: i64) -> CGEventFlags {
    let mut flags = CGEventFlags::empty();
    if bits & 1 != 0 {
        flags |= CGEventFlags::MaskShift;
    }
    if bits & 2 != 0 {
        flags |= CGEventFlags::MaskControl;
    }
    if bits & 4 != 0 {
        flags |= CGEventFlags::MaskAlternate;
    }
    if bits & 8 != 0 {
        flags |= CGEventFlags::MaskCommand;
    }
    if bits & 16 != 0 {
        flags |= CGEventFlags::MaskAlphaShift;
    }
    flags
}

/// Quartz wheel delta for a DOM delta: DOM grows down/right, Quartz grows up/left.
pub fn scroll_amount(web_delta: f64) -> i32 {
    (-web_delta.round()).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[cfg(target_os = "macos")]
/// `CGRectIsEmpty`: a null rectangle or one with zero width or height.
pub fn rect_is_empty(rect: CGRect) -> bool {
    rect.origin.x.is_infinite()
        || rect.origin.y.is_infinite()
        || rect.size.width == 0.0
        || rect.size.height == 0.0
}

#[cfg(target_os = "macos")]
fn low_x(rect: CGRect) -> CGFloat {
    rect.origin.x + rect.size.width.min(0.0)
}

#[cfg(target_os = "macos")]
fn low_y(rect: CGRect) -> CGFloat {
    rect.origin.y + rect.size.height.min(0.0)
}

#[cfg(target_os = "macos")]
/// Global point (top-left origin) for a normalized position clamped to the display bounds.
pub fn point_in_bounds(bounds: CGRect, x: f64, y: f64) -> Option<CGPoint> {
    if rect_is_empty(bounds) {
        return None;
    }
    let width = bounds.size.width.abs();
    let height = bounds.size.height.abs();
    Some(CGPoint::new(
        low_x(bounds) + x.clamp(0.0, 1.0) * (width - 1.0),
        low_y(bounds) + y.clamp(0.0, 1.0) * (height - 1.0),
    ))
}

/// A wire coordinate (0..=65535) as a normalized position.
pub fn normalized(raw: u16) -> f64 {
    f64::from(raw) / 65535.0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use objc2_core_foundation::CGSize;

    #[test]
    fn key_table_matches_hitoolbox_codes() {
        assert_eq!(VIRTUAL_KEYS.len(), 120);
        assert_eq!(mac_keycode("KeyA"), Some(0x00));
        assert_eq!(mac_keycode("Enter"), Some(0x24));
        assert_eq!(mac_keycode("Insert"), Some(0x72));
        assert_eq!(mac_keycode("Help"), Some(0x72));
        assert_eq!(mac_keycode("ArrowLeft"), Some(0x7B));
        assert_eq!(mac_keycode("ArrowUp"), Some(0x7E));
        assert_eq!(mac_keycode("F1"), Some(0x7A));
        assert_eq!(mac_keycode("Fn"), Some(FN_VIRTUAL_KEY));
        assert_eq!(mac_keycode("Unidentified"), None);
        assert_eq!(mac_keycode("keya"), None);
        let mut names: Vec<&str> = VIRTUAL_KEYS.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), VIRTUAL_KEYS.len());
    }

    #[test]
    fn modifier_range() {
        assert!(is_modifier_key(0x36));
        assert!(is_modifier_key(0x3B));
        assert!(is_modifier_key(0x3F));
        assert!(!is_modifier_key(0x35));
        assert!(!is_modifier_key(0x40));
    }

    #[test]
    fn button_mapping() {
        assert_eq!(quartz_button(0), Some(0));
        assert_eq!(quartz_button(1), Some(2));
        assert_eq!(quartz_button(2), Some(1));
        assert_eq!(quartz_button(3), Some(3));
        assert_eq!(quartz_button(4), Some(4));
        assert_eq!(quartz_button(5), None);
        assert_eq!(quartz_button(-1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn modifier_bits_ignore_high_bits() {
        assert_eq!(flags_from_bits(0), CGEventFlags::empty());
        assert_eq!(
            flags_from_bits(0x05),
            CGEventFlags::MaskShift | CGEventFlags::MaskAlternate
        );
        assert_eq!(
            flags_from_bits(0x1F),
            CGEventFlags::MaskShift
                | CGEventFlags::MaskControl
                | CGEventFlags::MaskAlternate
                | CGEventFlags::MaskCommand
                | CGEventFlags::MaskAlphaShift
        );
        assert_eq!(flags_from_bits(0xE0), CGEventFlags::empty());
        assert_eq!(flags_from_bits(0x80_0000), CGEventFlags::empty());
    }

    #[test]
    fn wheel_delta_negates_rounds_and_clamps() {
        assert_eq!(scroll_amount(50.0), -50);
        assert_eq!(scroll_amount(-12.5), 13);
        assert_eq!(scroll_amount(3.25), -3);
        assert_eq!(scroll_amount(2.5), -3);
        assert_eq!(scroll_amount(0.0), 0);
        assert_eq!(scroll_amount(1e12), i32::MIN);
        assert_eq!(scroll_amount(-1e12), i32::MAX);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn coordinate_mapping() {
        let bounds = CGRect::new(CGPoint::new(100.0, 200.0), CGSize::new(1001.0, 501.0));
        let p = point_in_bounds(bounds, normalized(0x8000), normalized(0x4000)).unwrap();
        assert!((p.x - (100.0 + f64::from(0x8000) / 65535.0 * 1000.0)).abs() < 1e-9);
        assert!((p.y - (200.0 + f64::from(0x4000) / 65535.0 * 500.0)).abs() < 1e-9);
        let corner = point_in_bounds(bounds, 1.0, 1.0).unwrap();
        assert_eq!((corner.x, corner.y), (1100.0, 700.0));
        let clamped = point_in_bounds(bounds, -3.0, 7.0).unwrap();
        assert_eq!((clamped.x, clamped.y), (100.0, 700.0));
        assert!(point_in_bounds(CGRect::ZERO, 0.5, 0.5).is_none());
        let flat = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(10.0, 0.0));
        assert!(point_in_bounds(flat, 0.5, 0.5).is_none());
        assert_eq!(normalized(65535), 1.0);
        assert_eq!(normalized(0), 0.0);
    }
}
