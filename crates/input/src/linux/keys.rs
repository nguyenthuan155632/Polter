//! DOM `KeyboardEvent.code` values mapped to Linux evdev key codes (`linux/input-event-codes.h`).
//! An X11 keycode is the evdev code plus 8.

/// Evdev codes of the modifier keys.
pub(crate) const KEY_LEFTCTRL: u32 = 29;
pub(crate) const KEY_LEFTSHIFT: u32 = 42;
pub(crate) const KEY_RIGHTSHIFT: u32 = 54;
pub(crate) const KEY_LEFTALT: u32 = 56;
pub(crate) const KEY_CAPSLOCK: u32 = 58;
pub(crate) const KEY_NUMLOCK: u32 = 69;
pub(crate) const KEY_RIGHTCTRL: u32 = 97;
pub(crate) const KEY_RIGHTALT: u32 = 100;
pub(crate) const KEY_LEFTMETA: u32 = 125;
pub(crate) const KEY_RIGHTMETA: u32 = 126;
/// Evdev codes the text path presses for control characters.
pub(crate) const KEY_BACKSPACE: u32 = 14;
pub(crate) const KEY_TAB: u32 = 15;
pub(crate) const KEY_ENTER: u32 = 28;

/// Every DOM code the viewer can send and its evdev code. The Command keys (`MetaLeft`,
/// `MetaRight`) are the Super keys, `Help` is Insert as on a Mac keyboard, and `Fn` has no
/// Linux key: the keyboard handles it in hardware.
pub(crate) const EVDEV_KEYS: &[(&str, u32)] = &[
    ("Escape", 1),
    ("Digit1", 2),
    ("Digit2", 3),
    ("Digit3", 4),
    ("Digit4", 5),
    ("Digit5", 6),
    ("Digit6", 7),
    ("Digit7", 8),
    ("Digit8", 9),
    ("Digit9", 10),
    ("Digit0", 11),
    ("Minus", 12),
    ("Equal", 13),
    ("Backspace", KEY_BACKSPACE),
    ("Tab", KEY_TAB),
    ("KeyQ", 16),
    ("KeyW", 17),
    ("KeyE", 18),
    ("KeyR", 19),
    ("KeyT", 20),
    ("KeyY", 21),
    ("KeyU", 22),
    ("KeyI", 23),
    ("KeyO", 24),
    ("KeyP", 25),
    ("BracketLeft", 26),
    ("BracketRight", 27),
    ("Enter", KEY_ENTER),
    ("ControlLeft", KEY_LEFTCTRL),
    ("KeyA", 30),
    ("KeyS", 31),
    ("KeyD", 32),
    ("KeyF", 33),
    ("KeyG", 34),
    ("KeyH", 35),
    ("KeyJ", 36),
    ("KeyK", 37),
    ("KeyL", 38),
    ("Semicolon", 39),
    ("Quote", 40),
    ("Backquote", 41),
    ("ShiftLeft", KEY_LEFTSHIFT),
    ("Backslash", 43),
    ("IntlHash", 43),
    ("KeyZ", 44),
    ("KeyX", 45),
    ("KeyC", 46),
    ("KeyV", 47),
    ("KeyB", 48),
    ("KeyN", 49),
    ("KeyM", 50),
    ("Comma", 51),
    ("Period", 52),
    ("Slash", 53),
    ("ShiftRight", KEY_RIGHTSHIFT),
    ("NumpadMultiply", 55),
    ("AltLeft", KEY_LEFTALT),
    ("Space", 57),
    ("CapsLock", KEY_CAPSLOCK),
    ("F1", 59),
    ("F2", 60),
    ("F3", 61),
    ("F4", 62),
    ("F5", 63),
    ("F6", 64),
    ("F7", 65),
    ("F8", 66),
    ("F9", 67),
    ("F10", 68),
    ("NumLock", KEY_NUMLOCK),
    ("ScrollLock", 70),
    ("Numpad7", 71),
    ("Numpad8", 72),
    ("Numpad9", 73),
    ("NumpadSubtract", 74),
    ("Numpad4", 75),
    ("Numpad5", 76),
    ("Numpad6", 77),
    ("NumpadAdd", 78),
    ("Numpad1", 79),
    ("Numpad2", 80),
    ("Numpad3", 81),
    ("Numpad0", 82),
    ("NumpadDecimal", 83),
    ("IntlBackslash", 86),
    ("F11", 87),
    ("F12", 88),
    ("IntlRo", 89),
    ("NumpadEnter", 96),
    ("ControlRight", KEY_RIGHTCTRL),
    ("NumpadDivide", 98),
    ("PrintScreen", 99),
    ("AltRight", KEY_RIGHTALT),
    ("Home", 102),
    ("ArrowUp", 103),
    ("PageUp", 104),
    ("ArrowLeft", 105),
    ("ArrowRight", 106),
    ("End", 107),
    ("ArrowDown", 108),
    ("PageDown", 109),
    ("Insert", 110),
    ("Help", 110),
    ("Delete", 111),
    ("AudioVolumeMute", 113),
    ("AudioVolumeDown", 114),
    ("AudioVolumeUp", 115),
    ("NumpadEqual", 117),
    ("Pause", 119),
    ("NumpadComma", 121),
    ("Lang1", 122),
    ("Lang2", 123),
    ("IntlYen", 124),
    ("MetaLeft", KEY_LEFTMETA),
    ("MetaRight", KEY_RIGHTMETA),
    ("ContextMenu", 127),
    ("MediaTrackNext", 163),
    ("MediaPlayPause", 164),
    ("MediaTrackPrevious", 165),
    ("MediaStop", 166),
    ("F13", 183),
    ("F14", 184),
    ("F15", 185),
    ("F16", 186),
    ("F17", 187),
    ("F18", 188),
    ("F19", 189),
    ("F20", 190),
    ("F21", 191),
    ("F22", 192),
    ("F23", 193),
    ("F24", 194),
];

/// Evdev code for a DOM `KeyboardEvent.code`, `None` for keys Linux has no code for.
pub fn evdev_code(code: &str) -> Option<u32> {
    EVDEV_KEYS
        .iter()
        .find(|(name, _)| *name == code)
        .map(|&(_, key)| key)
}

/// The modifier a held key stands for, in wire-bit terms (1 Shift, 2 Control, 4 Alt, 8 Super).
pub(crate) fn modifier_bit(evdev: u32) -> Option<u8> {
    match evdev {
        KEY_LEFTSHIFT | KEY_RIGHTSHIFT => Some(1),
        KEY_LEFTCTRL | KEY_RIGHTCTRL => Some(2),
        KEY_LEFTALT | KEY_RIGHTALT => Some(4),
        KEY_LEFTMETA | KEY_RIGHTMETA => Some(8),
        _ => None,
    }
}

/// The left-hand key pressed to stand for a wire modifier bit.
pub(crate) fn key_for_modifier_bit(bit: u8) -> Option<u32> {
    match bit {
        1 => Some(KEY_LEFTSHIFT),
        2 => Some(KEY_LEFTCTRL),
        4 => Some(KEY_LEFTALT),
        8 => Some(KEY_LEFTMETA),
        _ => None,
    }
}

/// Whether the viewer can press this evdev code; text slots never use these codes.
pub(crate) fn is_viewer_key(evdev: u32) -> bool {
    EVDEV_KEYS.iter().any(|&(_, key)| key == evdev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::VIRTUAL_KEYS;

    #[test]
    fn every_viewer_key_but_fn_has_an_evdev_code() {
        for &(name, _) in VIRTUAL_KEYS {
            if name == "Fn" {
                assert_eq!(evdev_code(name), None);
                continue;
            }
            let code = evdev_code(name).unwrap_or_else(|| panic!("{name} has no evdev code"));
            assert!(
                code > 0 && code + 8 <= 255,
                "{name} -> {code} out of the X11 range"
            );
        }
    }

    #[test]
    fn known_codes() {
        assert_eq!(evdev_code("KeyA"), Some(30));
        assert_eq!(evdev_code("KeyZ"), Some(44));
        assert_eq!(evdev_code("Digit0"), Some(11));
        assert_eq!(evdev_code("Enter"), Some(28));
        assert_eq!(evdev_code("ArrowLeft"), Some(105));
        assert_eq!(evdev_code("MetaLeft"), Some(125));
        assert_eq!(evdev_code("F20"), Some(190));
        assert_eq!(evdev_code("Numpad0"), Some(82));
        assert_eq!(evdev_code("Unidentified"), None);
        let mut names: Vec<&str> = EVDEV_KEYS.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), EVDEV_KEYS.len());
    }

    #[test]
    fn modifier_bits_round_trip() {
        for bit in [1u8, 2, 4, 8] {
            let key = key_for_modifier_bit(bit).unwrap();
            assert_eq!(modifier_bit(key), Some(bit));
        }
        assert_eq!(modifier_bit(KEY_RIGHTALT), Some(4));
        assert_eq!(modifier_bit(30), None);
    }
}
