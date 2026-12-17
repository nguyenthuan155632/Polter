//! UTF-16 helpers for Win32 strings.

/// `s` as a NUL-terminated UTF-16 string.
pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to the first NUL (or the whole slice), lossily decoded.
pub(crate) fn from_wide(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let w = to_wide("DISPLAY1");
        assert_eq!(*w.last().unwrap(), 0);
        assert_eq!(from_wide(&w), "DISPLAY1");
        assert_eq!(from_wide(&[0x41, 0x42]), "AB");
    }
}
