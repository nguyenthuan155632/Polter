//! Minimal JSON reader and writer helpers local to this crate.
//!
//! Values follow the conversion rules of the platform JSON reader the input protocol was defined
//! against: integers keep 64-bit precision, numbers and booleans convert into one another only
//! when the conversion is exact, and the first of two duplicate object keys wins.

use std::collections::HashSet;
use std::ops::Range;

/// Deepest nesting of arrays and objects accepted.
const MAX_DEPTH: usize = 512;

/// Object size up to which a duplicate key is found by scanning the members.
const KEYS_SCANNED: usize = 32;

/// One parsed JSON value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number written without fraction or exponent that fits in an `i64`.
    Int(i64),
    /// Any other number.
    Double(f64),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Value>),
    /// An object, members in source order.
    Object(Vec<Member>),
}

/// One member of a JSON object.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// Member name.
    pub key: String,
    /// Member value.
    pub value: Value,
    /// Byte range of the value's text in the parsed input.
    pub span: Range<usize>,
}

/// Parses one JSON document whose top level is an object or an array; `None` when invalid.
pub fn parse(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_blanks();
    match parser.peek()? {
        b'{' | b'[' => {}
        _ => return None,
    }
    let value = parser.value(0)?;
    parser.skip_blanks();
    if parser.pos != parser.bytes.len() {
        return None;
    }
    Some(value)
}

impl Value {
    /// Looks up an object member; the first of duplicate keys wins.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.member(key).map(|m| &m.value)
    }

    /// Looks up an object member with its source span.
    pub fn member(&self, key: &str) -> Option<&Member> {
        match self {
            Value::Object(members) => members.iter().find(|m| m.key == key),
            _ => None,
        }
    }

    /// The value as a string, when it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The value as a double: numbers that convert exactly, and booleans as 0 or 1.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Bool(b) => Some(if b { 1.0 } else { 0.0 }),
            Value::Int(i) => {
                let f = i as f64;
                if f < 9_223_372_036_854_775_808.0 && f as i64 == i {
                    Some(f)
                } else {
                    None
                }
            }
            Value::Double(d) => Some(d),
            _ => None,
        }
    }

    /// The value as an integer: integral numbers in range, and booleans as 0 or 1.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::Bool(b) => Some(i64::from(b)),
            Value::Int(i) => Some(i),
            Value::Double(d) => {
                if d.fract() == 0.0
                    && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&d)
                {
                    Some(d as i64)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// The value as a boolean: booleans, and the numbers 0 and 1.
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            Value::Int(0) => Some(false),
            Value::Int(1) => Some(true),
            Value::Double(d) => {
                if d == 0.0 {
                    Some(false)
                } else if d == 1.0 {
                    Some(true)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Whether the value is a number or a boolean.
    pub fn is_number(&self) -> bool {
        matches!(self, Value::Bool(_) | Value::Int(_) | Value::Double(_))
    }

    /// The number truncated to an integer and wrapped to 32 bits, as a display id is read.
    pub fn as_u32_wrapping(&self) -> Option<u32> {
        match *self {
            Value::Bool(b) => Some(u32::from(b)),
            Value::Int(i) => Some(i as u32),
            Value::Double(d) => Some(d as i64 as u32),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_blanks(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        if self.peek()? == byte {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn literal(&mut self, word: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + word.len())? == word {
            self.pos += word.len();
            Some(())
        } else {
            None
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        match self.peek()? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(Value::String),
            b't' => self.literal(b"true").map(|_| Value::Bool(true)),
            b'f' => self.literal(b"false").map(|_| Value::Bool(false)),
            b'n' => self.literal(b"null").map(|_| Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.eat(b'{')?;
        let mut members: Vec<Member> = Vec::new();
        // Keys seen so far, kept once the object is large: scanning the members for each new
        // key would make a long object cost the square of its length.
        let mut seen: Option<HashSet<String>> = None;
        self.skip_blanks();
        if self.peek()? == b'}' {
            self.pos += 1;
            return Some(Value::Object(members));
        }
        loop {
            self.skip_blanks();
            let key = self.string()?;
            self.skip_blanks();
            self.eat(b':')?;
            self.skip_blanks();
            let start = self.pos;
            let value = self.value(depth)?;
            let span = start..self.pos;
            let is_new = match &mut seen {
                Some(seen) => seen.insert(key.clone()),
                None => !members.iter().any(|m| m.key == key),
            };
            if is_new {
                members.push(Member { key, value, span });
                if seen.is_none() && members.len() >= KEYS_SCANNED {
                    seen = Some(members.iter().map(|m| m.key.clone()).collect());
                }
            }
            self.skip_blanks();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(Value::Object(members));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.skip_blanks();
        if self.peek()? == b']' {
            self.pos += 1;
            return Some(Value::Array(items));
        }
        loop {
            self.skip_blanks();
            items.push(self.value(depth)?);
            self.skip_blanks();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(Value::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.pos..self.pos + 4)?;
        let mut value = 0u32;
        for &d in digits {
            value = value * 16 + char::from(d).to_digit(16)?;
        }
        self.pos += 4;
        Some(value)
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // The input is valid UTF-8 and the run stops only at ASCII bytes.
            out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).ok()?);
            match self.peek()? {
                b'"' => {
                    self.pos += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&first) {
                                self.literal(b"\\u")?;
                                let second = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&second) {
                                    return None;
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&first) {
                                return None;
                            } else {
                                first
                            };
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while let Some(b'0'..=b'9') = self.peek() {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        let mut integral = true;
        if self.peek() == Some(b'.') {
            integral = false;
            self.pos += 1;
            let digits = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == digits {
                return None;
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            integral = false;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            let digits = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == digits {
                return None;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        if integral {
            if let Ok(i) = text.parse::<i64>() {
                return Some(Value::Int(i));
            }
        }
        let d = text.parse::<f64>().ok()?;
        if !d.is_finite() {
            return None;
        }
        Some(Value::Double(d))
    }
}

/// Appends `s` as a JSON string literal, escaping as the platform JSON writer does.
pub fn push_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Appends a finite double as a JSON number (shortest text that reads back to the same value).
pub fn write_f64(out: &mut String, value: f64) {
    out.push_str(&format!("{value}"));
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(char::from(B64[(n >> 18) as usize & 63]));
        out.push(char::from(B64[(n >> 12) as usize & 63]));
        out.push(if chunk.len() > 1 {
            char::from(B64[(n >> 6) as usize & 63])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(B64[n as usize & 63])
        } else {
            '='
        });
    }
    out
}

/// Strict base64 decoding: padded, no whitespace, no characters outside the alphabet.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let quads = bytes.len() / 4;
    for (index, quad) in bytes.chunks(4).enumerate() {
        let last = index + 1 == quads;
        let pad = quad.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &quad[..4 - pad] {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            n = (n << 6) | u32::from(v);
        }
        n <<= 6 * pad as u32;
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_objects_with_conversion_rules() {
        let v =
            parse(br#" {"a":true,"b":1,"c":2,"d":1.5,"e":2.0,"f":0,"g":9007199254740993,"h":-1} "#)
                .unwrap();
        assert_eq!(v.get("a").unwrap().as_f64(), Some(1.0));
        assert_eq!(v.get("a").unwrap().as_i64(), Some(1));
        assert_eq!(v.get("a").unwrap().as_bool(), Some(true));
        assert_eq!(v.get("b").unwrap().as_bool(), Some(true));
        assert_eq!(v.get("c").unwrap().as_bool(), None);
        assert_eq!(v.get("d").unwrap().as_i64(), None);
        assert_eq!(v.get("d").unwrap().as_u32_wrapping(), Some(1));
        assert_eq!(v.get("e").unwrap().as_i64(), Some(2));
        assert_eq!(v.get("f").unwrap().as_bool(), Some(false));
        assert_eq!(v.get("g").unwrap().as_f64(), None);
        assert_eq!(v.get("g").unwrap().as_i64(), Some(9_007_199_254_740_993));
        assert_eq!(v.get("h").unwrap().as_u32_wrapping(), Some(4_294_967_295));
    }

    #[test]
    fn display_numbers_truncate_and_wrap() {
        let v = parse(br#"{"d":-1.7,"e":4294967297,"f":3.9}"#).unwrap();
        assert_eq!(v.get("d").unwrap().as_u32_wrapping(), Some(4_294_967_295));
        assert_eq!(v.get("e").unwrap().as_u32_wrapping(), Some(1));
        assert_eq!(v.get("f").unwrap().as_u32_wrapping(), Some(3));
    }

    #[test]
    fn rejects_invalid_documents() {
        assert!(parse(br#"{"i":1e400}"#).is_none());
        assert!(parse(br#"{"a":1} x"#).is_none());
        assert!(parse(b"1").is_none());
        assert!(parse(b"\"s\"").is_none());
        assert!(parse(br#"{"a":01}"#).is_none());
        assert!(parse(br#"{"a":"\ud800"}"#).is_none());
        assert!(parse(b"{\"a\":\"\x01\"}").is_none());
        assert!(parse(&[b'{', 0xFF, b'}']).is_none());
    }

    #[test]
    fn first_duplicate_key_wins_and_spans_cover_values() {
        let text = br#"{"dup":1,"dup":2,"p": {"x":[1,2]} }"#;
        let v = parse(text).unwrap();
        assert_eq!(v.get("dup"), Some(&Value::Int(1)));
        let span = v.member("p").unwrap().span.clone();
        assert_eq!(&text[span], br#"{"x":[1,2]}"#);
    }

    #[test]
    fn strings_unescape() {
        let v = parse(concat!(r#"{"s":"a\/b\u0001\u00"#, "e9", r#"\ud83d\ude00\n"}"#).as_bytes())
            .unwrap();
        assert_eq!(v.get("s").unwrap().as_str(), Some("a/b\u{1}é😀\n"));
        let mut out = String::new();
        push_quoted(&mut out, "a/b\u{1}é\"");
        assert_eq!(out, r#""a\/b\u0001é\"""#);
    }

    #[test]
    fn base64_round_trip_and_strictness() {
        assert_eq!(base64_encode(&[1, 2, 3]), "AQID");
        assert_eq!(base64_encode(&[1, 2]), "AQI=");
        assert_eq!(base64_encode(&[1]), "AQ==");
        assert_eq!(base64_encode(&[]), "");
        assert_eq!(base64_decode("AQID"), Some(vec![1, 2, 3]));
        assert_eq!(base64_decode("AQI="), Some(vec![1, 2]));
        assert_eq!(base64_decode("AQJ="), Some(vec![1, 2]));
        assert_eq!(base64_decode("AQ=="), Some(vec![1]));
        assert_eq!(base64_decode(""), Some(vec![]));
        assert_eq!(base64_decode("AQI"), None);
        assert_eq!(base64_decode(" AQID"), None);
        assert_eq!(base64_decode("AQ==AQID"), None);
        assert_eq!(base64_decode("A==="), None);
    }
}
