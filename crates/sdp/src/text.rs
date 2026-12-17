//! Byte-oriented ASCII helpers of the parser: character classes, case-insensitive
//! comparison, bounded copies, lenient number parsing, a whitespace-separated field
//! scanner and IP address literal checks. Nothing here depends on a locale.

/// ASCII whitespace: space, tab, line feed, vertical tab, form feed, carriage return.
pub(crate) fn is_blank(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Cuts a byte string at its first NUL; the text ends there.
pub(crate) fn until_nul(b: &[u8]) -> &[u8] {
    match b.iter().position(|&c| c == 0) {
        Some(n) => &b[..n],
        None => b,
    }
}

/// Case-insensitive ASCII equality of two whole strings.
pub(crate) fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// True when `s` starts with `prefix`, ignoring ASCII case.
pub(crate) fn starts_ci(s: &[u8], prefix: &[u8]) -> bool {
    s.len() >= prefix.len() && eq_ci(&s[..prefix.len()], prefix)
}

/// Copy of `src` cut to at most `cap - 1` bytes (empty when `cap` is 0).
pub(crate) fn bounded(src: &[u8], cap: usize) -> Vec<u8> {
    if cap == 0 {
        return Vec::new();
    }
    let n = src.len().min(cap - 1);
    src[..n].to_vec()
}

fn digit_value(c: u8, base: u32) -> Option<u32> {
    let v = match c {
        b'0'..=b'9' => u32::from(c - b'0'),
        b'a'..=b'z' => u32::from(c - b'a') + 10,
        b'A'..=b'Z' => u32::from(c - b'A') + 10,
        _ => return None,
    };
    if v < base {
        Some(v)
    } else {
        None
    }
}

/// Scans leading whitespace, an optional sign, an optional `0x` prefix in base 16, then
/// digits: returns (negative, magnitude, overflowed, end). `end` is 0 when no digits were
/// converted. `limit` is the largest magnitude that does not overflow.
fn scan_number(s: &[u8], base: u32, limit: impl Fn(bool) -> u64) -> (bool, u64, bool, usize) {
    let n = s.len();
    let mut i = 0;
    while i < n && is_blank(s[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < n && (s[i] == b'-' || s[i] == b'+') {
        neg = s[i] == b'-';
        i += 1;
    }
    if base == 16
        && i + 2 < n
        && s[i] == b'0'
        && (s[i + 1] == b'x' || s[i + 1] == b'X')
        && s[i + 2].is_ascii_hexdigit()
    {
        i += 2;
    }
    let lim = limit(neg);
    let mut acc: u64 = 0;
    let mut any = false;
    let mut overflow = false;
    while i < n {
        let Some(d) = digit_value(s[i], base) else {
            break;
        };
        any = true;
        if !overflow {
            match acc
                .checked_mul(u64::from(base))
                .and_then(|v| v.checked_add(u64::from(d)))
            {
                Some(v) if v <= lim => acc = v,
                _ => overflow = true,
            }
        }
        i += 1;
    }
    if !any {
        return (false, 0, false, 0);
    }
    (neg, acc, overflow, i)
}

/// Leading unsigned number of `s`: returns (value, end index), end 0 if nothing converted.
/// A minus sign negates modulo 2^64 and an overflow saturates at `u64::MAX`.
pub(crate) fn parse_unsigned(s: &[u8], base: u32) -> (u64, usize) {
    let (neg, acc, overflow, end) = scan_number(s, base, |_| u64::MAX);
    if end == 0 {
        return (0, 0);
    }
    let v = if overflow {
        u64::MAX
    } else if neg {
        acc.wrapping_neg()
    } else {
        acc
    };
    (v, end)
}

/// Leading signed decimal number of `s`, saturating at the `i64` range; 0 if there is none.
fn parse_decimal_i64(s: &[u8]) -> i64 {
    let (neg, acc, overflow, end) =
        scan_number(s, 10, |neg| if neg { 1u64 << 63 } else { i64::MAX as u64 });
    if end == 0 {
        return 0;
    }
    if overflow {
        return if neg { i64::MIN } else { i64::MAX };
    }
    if neg {
        (acc as i64).wrapping_neg()
    } else {
        acc as i64
    }
}

/// Leading signed decimal number of `s` truncated to its low 32 bits; 0 if there is none.
pub(crate) fn parse_int(s: &[u8]) -> i32 {
    parse_decimal_i64(s) as i32
}

/// Longest numeric field the scanner collects, sign included.
const NUM_FIELD_MAX: usize = 512;

/// Cursor over whitespace-separated fields of a line.
/// A failed conversion returns `None`; callers stop at the first failure.
pub(crate) struct Scan<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Scan<'a> {
    pub(crate) fn new(s: &'a [u8]) -> Self {
        Scan { s, i: 0 }
    }

    fn skip_blanks(&mut self) {
        while self.i < self.s.len() && is_blank(self.s[self.i]) {
            self.i += 1;
        }
    }

    /// Next field: skips whitespace, then takes up to `width` non-whitespace bytes.
    pub(crate) fn string(&mut self, width: usize) -> Option<&'a [u8]> {
        self.skip_blanks();
        if self.i >= self.s.len() {
            return None;
        }
        let start = self.i;
        while self.i < self.s.len() && self.i - start < width && !is_blank(self.s[self.i]) {
            self.i += 1;
        }
        Some(&self.s[start..self.i])
    }

    /// Next unsigned decimal field: optional sign then digits, reduced to its low 32 bits
    /// (a value beyond 64 bits gives `u32::MAX`).
    pub(crate) fn uint(&mut self) -> Option<u32> {
        self.skip_blanks();
        let s = self.s;
        let start = self.i;
        let mut j = start;
        if j < s.len() && (s[j] == b'+' || s[j] == b'-') {
            j += 1;
        }
        let digits_start = j;
        while j < s.len() && j - start < NUM_FIELD_MAX && s[j].is_ascii_digit() {
            j += 1;
        }
        if j == digits_start {
            return None;
        }
        self.i = j;
        let (v, _) = parse_unsigned(&s[start..j], 10);
        Some(v as u32)
    }
}

/// True for an IPv4 literal the system `inet_pton` accepts: four dotted decimal parts
/// of at most 255 each; leading zeros are accepted.
pub(crate) fn is_ipv4_literal(src: &[u8]) -> bool {
    let mut saw_digit = false;
    let mut octets = 0;
    let mut cur: u32 = 0;
    for &ch in src {
        if ch.is_ascii_digit() {
            let new = cur * 10 + u32::from(ch - b'0');
            if new > 255 {
                return false;
            }
            cur = new;
            if !saw_digit {
                octets += 1;
                if octets > 4 {
                    return false;
                }
                saw_digit = true;
            }
        } else if ch == b'.' && saw_digit {
            if octets == 4 {
                return false;
            }
            cur = 0;
            saw_digit = false;
        } else {
            return false;
        }
    }
    octets >= 4
}

/// True for an IPv6 literal the system `inet_pton` accepts: an optional
/// `%scope` suffix (without a second `%`) is ignored, a group may have any number of
/// leading zeros as long as its value fits 16 bits, and an IPv4 tail is accepted.
pub(crate) fn is_ipv6_literal(src: &[u8]) -> bool {
    const END: usize = 16;
    let src = match src.iter().position(|&c| c == b'%') {
        Some(k) => {
            if src[k + 1..].contains(&b'%') {
                return false;
            }
            &src[..k]
        }
        None => src,
    };
    let n = src.len();
    let mut i = 0;
    let mut tp = 0usize;
    let mut colonp: Option<usize> = None;
    if n > 0 && src[0] == b':' {
        i = 1;
        if !(i < n && src[i] == b':') {
            return false;
        }
    }
    let mut curtok = i;
    let mut saw_xdigit = false;
    let mut val: u32 = 0;
    while i < n {
        let ch = src[i];
        i += 1;
        if let Some(d) = digit_value(ch, 16) {
            val = (val << 4) | d;
            if val > 0xffff {
                return false;
            }
            saw_xdigit = true;
            continue;
        }
        if ch == b':' {
            curtok = i;
            if !saw_xdigit {
                if colonp.is_some() {
                    return false;
                }
                colonp = Some(tp);
                continue;
            } else if i >= n {
                return false;
            }
            if tp + 2 > END {
                return false;
            }
            tp += 2;
            saw_xdigit = false;
            val = 0;
            continue;
        }
        if ch == b'.' && tp + 4 <= END && is_ipv4_literal(&src[curtok..]) {
            tp += 4;
            saw_xdigit = false;
            break;
        }
        return false;
    }
    if saw_xdigit {
        if tp + 2 > END {
            return false;
        }
        tp += 2;
    }
    if colonp.is_some() {
        if tp == END {
            return false;
        }
        tp = END;
    }
    tp == END
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unsigned_cases() {
        assert_eq!(parse_unsigned(b"42", 10), (42, 2));
        assert_eq!(parse_unsigned(b"  +7/x", 10), (7, 4));
        assert_eq!(parse_unsigned(b"-1", 10), (u64::MAX, 2));
        assert_eq!(parse_unsigned(b"x", 10), (0, 0));
        assert_eq!(parse_unsigned(b"99999999999999999999999", 10).0, u64::MAX);
        assert_eq!(parse_unsigned(b"1f", 16), (0x1f, 2));
        assert_eq!(parse_unsigned(b"0x", 16), (0, 1));
        assert_eq!(parse_unsigned(b"0x1f", 16), (0x1f, 4));
    }

    #[test]
    fn parse_int_cases() {
        assert_eq!(parse_int(b"1;x"), 1);
        assert_eq!(parse_int(b" -3"), -3);
        assert_eq!(parse_int(b"4294967297"), 1);
        assert_eq!(parse_int(b"99999999999999999999"), -1);
        assert_eq!(parse_int(b"-99999999999999999999"), 0);
        assert_eq!(parse_int(b"abc"), 0);
    }

    #[test]
    fn scan_cases() {
        let mut s = Scan::new(b"abcdefghijklmnopq 9");
        assert_eq!(s.string(15), Some(&b"abcdefghijklmno"[..]));
        assert_eq!(s.uint(), None);
        let mut s = Scan::new(b" -1 x");
        assert_eq!(s.uint(), Some(u32::MAX));
        assert_eq!(s.string(3), Some(&b"x"[..]));
        assert_eq!(s.string(3), None);
        let mut s = Scan::new(b"4294967296 99999999999999999999999");
        assert_eq!(s.uint(), Some(0));
        assert_eq!(s.uint(), Some(u32::MAX));
        assert_eq!(Scan::new(b"+").uint(), None);
    }

    /// (input, is IPv4 literal, is IPv6 literal), as the macOS `inet_pton` answers.
    const ADDRESS_CASES: &[(&str, bool, bool)] = &[
        ("127.0.0.1", true, false),
        ("01.2.3.4", true, false),
        ("0001.2.3.4", true, false),
        ("1.2.3.004", true, false),
        ("00.0.0.0", true, false),
        ("1.2.3.0256", false, false),
        ("1.2.3", false, false),
        ("1.2.3.4.", false, false),
        (".1.2.3.4", false, false),
        ("1..2.3", false, false),
        ("1.2.3.4.5", false, false),
        ("00000001::", false, true),
        ("0001::", false, true),
        ("1:2:3:4:5:6:7::", false, true),
        ("::1.2.3.4", false, true),
        ("::01.2.3.4", false, true),
        ("::1.2.3", false, false),
        ("1:2:3:4:5:6:7:1.2.3.4", false, false),
        ("1:2:3:4:5:6:1.2.3.4", false, true),
        ("::", false, true),
        (":::", false, false),
        ("1::2::3", false, false),
        (":1::", false, false),
        ("1:", false, false),
        ("fe80::1%en0", false, true),
        ("::ffff:001.2.3.4", false, true),
        ("1.2.3.4::", false, false),
        ("fe80::1%", false, true),
        ("fe80::1%%", false, false),
        ("%en0", false, false),
        ("::%x", false, true),
        ("1:2:3:4:5:6:7:8%x", false, true),
        ("fe80::%1", false, true),
        ("fe80:%1", false, false),
        ("fe80::1:%1", false, false),
        ("::ffff:1.2.3.4%x", false, true),
        ("1.2.3.4%x", false, false),
        ("fe80::1%en0:zz", false, true),
        ("1:2:3:4:5:6:7%x", false, false),
        ("::1.2.3.4.", false, false),
        ("::256.1.1.1", false, false),
        ("1:2:3:4:5:6:7:8:9", false, false),
        ("1:2:3:4:5:6:7:8::", false, false),
        ("::1:2:3:4:5:6:7:8", false, false),
        ("::1:2:3:4:5:6:7", false, true),
        ("1::2:3:4:5:6:7:8", false, false),
        ("10000::", false, false),
        ("0ffff::", false, true),
        ("1:2:3:4:5:6::1.2.3.4", false, false),
        ("::ffff:1.2.3.4x", false, false),
        ("g::", false, false),
        (":1:2:3:4:5:6:7:8", false, false),
        ("::1.2.3.4:5", false, false),
        ("fe80::1%a%b", false, false),
        ("::1.2.3.4%", false, true),
        ("::%%", false, false),
        ("%", false, false),
    ];

    #[test]
    fn address_literals_match_system() {
        for &(s, v4, v6) in ADDRESS_CASES {
            assert_eq!(is_ipv4_literal(s.as_bytes()), v4, "v4 {s}");
            assert_eq!(is_ipv6_literal(s.as_bytes()), v6, "v6 {s}");
        }
    }
}
