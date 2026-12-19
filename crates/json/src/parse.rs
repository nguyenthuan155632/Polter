//! Parser with the acceptance rules of Foundation's `JSONSerialization.jsonObject(with:)`.
//!
//! Matches that reader on: UTF-8 input with an optional byte-order mark, strict
//! number grammar, a trailing comma after the last element or member, the first of
//! duplicate keys winning, raw control characters rejected inside strings, lone
//! surrogate escapes rejected, at most 513 nested levels, literals overflowing to
//! positive infinity rejected while negative infinity is kept.

use std::collections::HashSet;

use crate::value::{Decimal, Number, Object, Value};

/// Deepest nesting level accepted (a scalar inside counts as a level).
pub const MAX_DEPTH: usize = 513;

/// Object size up to which a duplicate key is found by scanning the entries.
const KEYS_SCANNED: usize = 32;

/// Reader options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseOptions {
    /// Accept a scalar at the top level (Foundation `.fragmentsAllowed`).
    pub fragments_allowed: bool,
}

/// Why the input was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// Input ended early.
    UnexpectedEnd,
    /// An unexpected byte.
    UnexpectedByte(u8),
    /// A number that does not follow the grammar or overflows.
    InvalidNumber,
    /// A bad escape sequence or unpaired surrogate.
    InvalidEscape,
    /// A string that is not valid UTF-8.
    InvalidUtf8,
    /// A raw control character inside a string.
    ControlCharacter,
    /// Nesting deeper than [`MAX_DEPTH`].
    TooDeep,
    /// A scalar at the top level without `fragments_allowed`.
    FragmentNotAllowed,
    /// Bytes after the top-level value.
    TrailingData,
}

/// A parse failure and the byte offset where it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError {
    /// What went wrong.
    pub kind: ParseErrorKind,
    /// Byte offset in the input.
    pub offset: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid JSON ({:?}) at byte {}", self.kind, self.offset)
    }
}

impl std::error::Error for ParseError {}

/// Parses a top-level array or object with Foundation's default reading options.
pub fn parse(input: &[u8]) -> Result<Value, ParseError> {
    parse_with(input, ParseOptions::default())
}

/// Parses with explicit options.
pub fn parse_with(input: &[u8], options: ParseOptions) -> Result<Value, ParseError> {
    let start = if input.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let mut p = Parser { s: input, i: start };
    p.skip_blanks();
    if !options.fragments_allowed {
        match p.peek() {
            Some(b'[') | Some(b'{') => {}
            Some(_) => return Err(p.err(ParseErrorKind::FragmentNotAllowed)),
            None => return Err(p.err(ParseErrorKind::UnexpectedEnd)),
        }
    }
    let v = p.value(1)?;
    p.skip_blanks();
    if p.i != p.s.len() {
        return Err(p.err(ParseErrorKind::TrailingData));
    }
    Ok(v)
}

/// Parses input that must hold a top-level object; anything else is `None`.
pub fn parse_object(input: &[u8]) -> Option<Object> {
    match parse(input) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err(&self, kind: ParseErrorKind) -> ParseError {
        ParseError {
            kind,
            offset: self.i,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_blanks(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.i += 1;
        }
    }

    fn unexpected(&self) -> ParseError {
        match self.peek() {
            Some(b) => self.err(ParseErrorKind::UnexpectedByte(b)),
            None => self.err(ParseErrorKind::UnexpectedEnd),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), ParseError> {
        for &b in lit {
            if self.peek() != Some(b) {
                return Err(self.unexpected());
            }
            self.i += 1;
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<Value, ParseError> {
        if depth > MAX_DEPTH {
            return Err(self.err(ParseErrorKind::TooDeep));
        }
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') => self.expect_literal(b"true").map(|_| Value::Bool(true)),
            Some(b'f') => self.expect_literal(b"false").map(|_| Value::Bool(false)),
            Some(b'n') => self.expect_literal(b"null").map(|_| Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.unexpected()),
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, ParseError> {
        self.i += 1;
        let mut out = Vec::new();
        self.skip_blanks();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Value::Array(out));
        }
        loop {
            self.skip_blanks();
            out.push(self.value(depth + 1)?);
            self.skip_blanks();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.skip_blanks();
                    if self.peek() == Some(b']') {
                        self.i += 1;
                        return Ok(Value::Array(out));
                    }
                }
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Array(out));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, ParseError> {
        self.i += 1;
        let mut out = Object::new();
        // Keys seen so far, kept once the object is large: scanning the entries for each new
        // key would make a long object cost the square of its length.
        let mut seen: Option<HashSet<String>> = None;
        self.skip_blanks();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Value::Object(out));
        }
        loop {
            self.skip_blanks();
            if self.peek() != Some(b'"') {
                return Err(self.unexpected());
            }
            let key = self.string()?;
            self.skip_blanks();
            if self.peek() != Some(b':') {
                return Err(self.unexpected());
            }
            self.i += 1;
            self.skip_blanks();
            let v = self.value(depth + 1)?;
            let is_new = match &mut seen {
                Some(seen) => seen.insert(key.clone()),
                None => !out.contains_key(&key),
            };
            if is_new {
                out.push_unchecked(key, v);
                if seen.is_none() && out.len() >= KEYS_SCANNED {
                    seen = Some(out.entries().iter().map(|(k, _)| k.clone()).collect());
                }
            }
            self.skip_blanks();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.skip_blanks();
                    if self.peek() == Some(b'}') {
                        self.i += 1;
                        return Ok(Value::Object(out));
                    }
                }
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Object(out));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, ParseError> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = match self.peek() {
                Some(c @ b'0'..=b'9') => c - b'0',
                Some(c @ b'a'..=b'f') => c - b'a' + 10,
                Some(c @ b'A'..=b'F') => c - b'A' + 10,
                Some(_) => return Err(self.err(ParseErrorKind::InvalidEscape)),
                None => return Err(self.err(ParseErrorKind::UnexpectedEnd)),
            };
            v = (v << 4) | d as u32;
            self.i += 1;
        }
        Ok(v)
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.i += 1;
        let mut buf: Vec<u8> = Vec::new();
        let mut span_start = self.i;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err(ParseErrorKind::UnexpectedEnd));
            };
            match b {
                b'"' => {
                    buf.extend_from_slice(&self.s[span_start..self.i]);
                    self.i += 1;
                    return String::from_utf8(buf).map_err(|_| ParseError {
                        kind: ParseErrorKind::InvalidUtf8,
                        offset: span_start,
                    });
                }
                b'\\' => {
                    buf.extend_from_slice(&self.s[span_start..self.i]);
                    self.i += 1;
                    let Some(e) = self.peek() else {
                        return Err(self.err(ParseErrorKind::UnexpectedEnd));
                    };
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                if self.peek() != Some(b'\\')
                                    || self.s.get(self.i + 1) != Some(&b'u')
                                {
                                    return Err(self.err(ParseErrorKind::InvalidEscape));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(self.err(ParseErrorKind::InvalidEscape));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(self.err(ParseErrorKind::InvalidEscape));
                            } else {
                                hi
                            };
                            match char::from_u32(cp) {
                                Some(c) => c,
                                None => return Err(self.err(ParseErrorKind::InvalidEscape)),
                            }
                        }
                        _ => {
                            self.i -= 1;
                            return Err(self.err(ParseErrorKind::InvalidEscape));
                        }
                    };
                    let mut tmp = [0u8; 4];
                    buf.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    span_start = self.i;
                }
                0x00..=0x1F => return Err(self.err(ParseErrorKind::ControlCharacter)),
                _ => self.i += 1,
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while let Some(b'0'..=b'9') = self.peek() {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.i;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.i += 1;
                if let Some(b'0'..=b'9') = self.peek() {
                    return Err(self.err(ParseErrorKind::InvalidNumber));
                }
            }
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(self.err(ParseErrorKind::InvalidNumber)),
        }
        let mut has_fraction = false;
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return Err(self.err(ParseErrorKind::InvalidNumber));
            }
            has_fraction = true;
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.i += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(self.err(ParseErrorKind::InvalidNumber));
            }
            has_fraction = true;
        }
        let bad = ParseError {
            kind: ParseErrorKind::InvalidNumber,
            offset: start,
        };
        // The slice holds only ASCII digits, sign, '.', 'e' and '+'.
        let text = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| bad)?;
        if !has_fraction {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(Value::Number(Number::Int(i)));
            }
            if !negative {
                if let Ok(u) = text.parse::<u64>() {
                    return Ok(Value::Number(Number::UInt(u)));
                }
            }
            return decimal(text)
                .map(|d| Value::Number(Number::Decimal(d)))
                .ok_or(bad);
        }
        if significant_digits(text) > 17 {
            return decimal(text)
                .map(|d| Value::Number(Number::Decimal(d)))
                .ok_or(bad);
        }
        let f: f64 = text.parse().map_err(|_| bad)?;
        if f == f64::INFINITY {
            return Err(bad);
        }
        Ok(Value::Number(Number::Float(f)))
    }
}

/// Mantissa digits of a literal, not counting leading zeros of the integer part.
fn significant_digits(text: &str) -> usize {
    let mantissa = text.split(['e', 'E']).next().unwrap_or("");
    let mantissa = mantissa.trim_start_matches('-');
    let (int_part, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    int_part.trim_start_matches('0').len() + frac.len()
}

/// Converts a validated literal to a decimal, truncating digits beyond 128 bits.
fn decimal(text: &str) -> Option<Decimal> {
    let negative = text.starts_with('-');
    let body = text.trim_start_matches('-');
    let (mantissa_text, exp_text) = match body.find(['e', 'E']) {
        Some(p) => (&body[..p], &body[p + 1..]),
        None => (body, ""),
    };
    let mut exponent: i64 = if exp_text.is_empty() {
        0
    } else {
        // Saturate absurd exponents; they fail the range check below.
        exp_text
            .parse::<i64>()
            .unwrap_or(if exp_text.starts_with('-') {
                i64::MIN / 2
            } else {
                i64::MAX / 2
            })
    };
    let (int_part, frac) = mantissa_text.split_once('.').unwrap_or((mantissa_text, ""));
    let mut mantissa: u128 = 0;
    let mut full = false;
    for (idx, c) in int_part.bytes().chain(frac.bytes()).enumerate() {
        let in_frac = idx >= int_part.len();
        if full {
            if !in_frac {
                exponent += 1;
            }
            continue;
        }
        match mantissa
            .checked_mul(10)
            .and_then(|m| m.checked_add((c - b'0') as u128))
        {
            Some(m) => {
                mantissa = m;
                if in_frac {
                    exponent -= 1;
                }
            }
            None => {
                full = true;
                if !in_frac {
                    exponent += 1;
                }
            }
        }
    }
    if mantissa == 0 {
        return Some(Decimal {
            negative,
            mantissa: 0,
            exponent: 0,
        });
    }
    while mantissa.is_multiple_of(10) {
        mantissa /= 10;
        exponent += 1;
    }
    if !(-128..=127).contains(&exponent) {
        return None;
    }
    Some(Decimal {
        negative,
        mantissa,
        exponent: exponent as i32,
    })
}
