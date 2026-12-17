//! DOM `KeyboardEvent.code` to PC/AT set-1 scan codes, the layout-independent way to press a
//! physical key with `SendInput`.

/// A physical key: set-1 scan code plus the E0 (extended) prefix flag. Pause has no plain scan
/// code that `SendInput` accepts, so it is sent as a virtual key instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScanKey {
    /// A scan code, with `extended` for the E0-prefixed keys (right Ctrl and Alt, arrows, ...).
    Scan {
        /// Set-1 make code, 0x01..=0x7F.
        code: u8,
        /// E0 prefix.
        extended: bool,
    },
    /// The Pause key (`VK_PAUSE`).
    Pause,
}

const fn plain(code: u8) -> Option<ScanKey> {
    Some(ScanKey::Scan {
        code,
        extended: false,
    })
}

const fn ext(code: u8) -> Option<ScanKey> {
    Some(ScanKey::Scan {
        code,
        extended: true,
    })
}

const LETTERS: [u8; 26] = [
    0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19,
    0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
];
const NUMPAD_DIGITS: [u8; 10] = [0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49];
const FUNCTION_KEYS: [u8; 24] = [
    0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58, 0x64, 0x65, 0x66, 0x67,
    0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x76,
];

/// The key for a DOM `code`, `None` for codes with no PC key.
pub fn scan_key(code: &str) -> Option<ScanKey> {
    let b = code.as_bytes();
    if b.len() == 4 && code.starts_with("Key") && b[3].is_ascii_uppercase() {
        return plain(LETTERS[usize::from(b[3] - b'A')]);
    }
    if b.len() == 6 && code.starts_with("Digit") && b[5].is_ascii_digit() {
        return plain(if b[5] == b'0' {
            0x0B
        } else {
            0x02 + (b[5] - b'1')
        });
    }
    if b.len() == 7 && code.starts_with("Numpad") && b[6].is_ascii_digit() {
        return plain(NUMPAD_DIGITS[usize::from(b[6] - b'0')]);
    }
    if (2..=3).contains(&b.len()) && b[0] == b'F' && b[1..].iter().all(u8::is_ascii_digit) {
        let n: usize = code[1..].parse().ok()?;
        if (1..=24).contains(&n) && b[1] != b'0' {
            return plain(FUNCTION_KEYS[n - 1]);
        }
        return None;
    }
    match code {
        "Escape" => plain(0x01),
        "Minus" => plain(0x0C),
        "Equal" => plain(0x0D),
        "Backspace" => plain(0x0E),
        "Tab" => plain(0x0F),
        "BracketLeft" => plain(0x1A),
        "BracketRight" => plain(0x1B),
        "Enter" => plain(0x1C),
        "ControlLeft" => plain(0x1D),
        "Semicolon" => plain(0x27),
        "Quote" => plain(0x28),
        "Backquote" => plain(0x29),
        "ShiftLeft" => plain(0x2A),
        "Backslash" | "IntlHash" => plain(0x2B),
        "Comma" => plain(0x33),
        "Period" => plain(0x34),
        "Slash" => plain(0x35),
        "ShiftRight" => plain(0x36),
        "NumpadMultiply" => plain(0x37),
        "AltLeft" => plain(0x38),
        "Space" => plain(0x39),
        "CapsLock" => plain(0x3A),
        "Pause" => Some(ScanKey::Pause),
        "ScrollLock" => plain(0x46),
        "NumpadSubtract" => plain(0x4A),
        "NumpadAdd" => plain(0x4E),
        "NumpadDecimal" => plain(0x53),
        "IntlBackslash" => plain(0x56),
        "NumpadEqual" => plain(0x59),
        "KanaMode" => plain(0x70),
        "Lang2" => plain(0x71),
        "Lang1" => plain(0x72),
        "IntlRo" => plain(0x73),
        "Convert" => plain(0x79),
        "NonConvert" => plain(0x7B),
        "IntlYen" => plain(0x7D),
        "NumpadComma" => plain(0x7E),
        "MediaTrackPrevious" => ext(0x10),
        "MediaTrackNext" => ext(0x19),
        "NumpadEnter" => ext(0x1C),
        "ControlRight" => ext(0x1D),
        "AudioVolumeMute" => ext(0x20),
        "MediaPlayPause" => ext(0x22),
        "MediaStop" => ext(0x24),
        "AudioVolumeDown" => ext(0x2E),
        "AudioVolumeUp" => ext(0x30),
        "BrowserHome" => ext(0x32),
        "NumpadDivide" => ext(0x35),
        "PrintScreen" => ext(0x37),
        "AltRight" => ext(0x38),
        // NumLock is 0x45 like Pause's last byte; Windows reports it with the E0 flag.
        "NumLock" => ext(0x45),
        "Home" => ext(0x47),
        "ArrowUp" => ext(0x48),
        "PageUp" => ext(0x49),
        "ArrowLeft" => ext(0x4B),
        "ArrowRight" => ext(0x4D),
        "End" => ext(0x4F),
        "ArrowDown" => ext(0x50),
        "PageDown" => ext(0x51),
        "Insert" => ext(0x52),
        "Delete" => ext(0x53),
        "MetaLeft" | "OSLeft" => ext(0x5B),
        "MetaRight" | "OSRight" => ext(0x5C),
        "ContextMenu" => ext(0x5D),
        "BrowserSearch" => ext(0x65),
        "BrowserFavorites" => ext(0x66),
        "BrowserRefresh" => ext(0x67),
        "BrowserStop" => ext(0x68),
        "BrowserForward" => ext(0x69),
        "BrowserBack" => ext(0x6A),
        _ => None,
    }
}

/// Modifier bits of the input messages (1 Shift, 2 Control, 4 Alt/Option, 8 Meta/Command).
pub const MODIFIER_SHIFT: u8 = 1;
/// Control bit.
pub const MODIFIER_CONTROL: u8 = 2;
/// Alt bit.
pub const MODIFIER_ALT: u8 = 4;
/// Meta (Windows key) bit.
pub const MODIFIER_META: u8 = 8;

/// The modifier bit a key belongs to, 0 for other keys.
pub fn modifier_bit(key: ScanKey) -> u8 {
    match key {
        ScanKey::Scan {
            code: 0x2A,
            extended: false,
        }
        | ScanKey::Scan {
            code: 0x36,
            extended: false,
        } => MODIFIER_SHIFT,
        ScanKey::Scan { code: 0x1D, .. } => MODIFIER_CONTROL,
        ScanKey::Scan { code: 0x38, .. } => MODIFIER_ALT,
        ScanKey::Scan {
            code: 0x5B,
            extended: true,
        }
        | ScanKey::Scan {
            code: 0x5C,
            extended: true,
        } => MODIFIER_META,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(code: u8, extended: bool) -> Option<ScanKey> {
        Some(ScanKey::Scan { code, extended })
    }

    #[test]
    fn maps_letters_digits_and_function_keys() {
        assert_eq!(scan_key("KeyA"), s(0x1E, false));
        assert_eq!(scan_key("KeyZ"), s(0x2C, false));
        assert_eq!(scan_key("Digit1"), s(0x02, false));
        assert_eq!(scan_key("Digit0"), s(0x0B, false));
        assert_eq!(scan_key("Numpad0"), s(0x52, false));
        assert_eq!(scan_key("F1"), s(0x3B, false));
        assert_eq!(scan_key("F12"), s(0x58, false));
        assert_eq!(scan_key("F24"), s(0x76, false));
        assert_eq!(scan_key("F25"), None);
        assert_eq!(scan_key("F0"), None);
        assert_eq!(scan_key("F01"), None);
        assert_eq!(scan_key("Keya"), None);
        assert_eq!(scan_key(""), None);
    }

    #[test]
    fn extended_keys_carry_the_flag() {
        assert_eq!(scan_key("ArrowLeft"), s(0x4B, true));
        assert_eq!(scan_key("Numpad4"), s(0x4B, false));
        assert_eq!(scan_key("ControlRight"), s(0x1D, true));
        assert_eq!(scan_key("ControlLeft"), s(0x1D, false));
        assert_eq!(scan_key("NumpadEnter"), s(0x1C, true));
        assert_eq!(scan_key("Pause"), Some(ScanKey::Pause));
        assert_eq!(scan_key("MetaLeft"), s(0x5B, true));
    }

    #[test]
    fn modifier_bits() {
        assert_eq!(
            modifier_bit(scan_key("ShiftRight").unwrap()),
            MODIFIER_SHIFT
        );
        assert_eq!(
            modifier_bit(scan_key("ControlRight").unwrap()),
            MODIFIER_CONTROL
        );
        assert_eq!(modifier_bit(scan_key("AltRight").unwrap()), MODIFIER_ALT);
        assert_eq!(modifier_bit(scan_key("MetaRight").unwrap()), MODIFIER_META);
        assert_eq!(modifier_bit(scan_key("KeyA").unwrap()), 0);
    }
}
