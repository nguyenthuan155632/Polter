//! Minimal JSON string writer matching Foundation's `JSONSerialization` escaping.

/// Appends `s` to `out` as a quoted JSON string.
pub(crate) fn push_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_foundation() {
        let mut out = String::new();
        push_string(&mut out, "a/b\u{1}\n\"\u{e9}\u{7f}\u{2028}");
        assert_eq!(out, "\"a\\/b\\u0001\\n\\\"\u{e9}\u{7f}\u{2028}\"");
        let mut out = String::new();
        push_string(&mut out, "\u{1f}\u{b}\u{8}\u{c}\t\\");
        assert_eq!(out, "\"\\u001f\\u000b\\b\\f\\t\\\\\"");
    }
}
