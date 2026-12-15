//! Serializer producing the bytes Foundation's `JSONSerialization.data(withJSONObject:)` writes.
//!
//! - Strings: `"` and `\` escaped, `/` written as `\/` unless `escape_slashes` is off,
//!   `\b \f \n \r \t` named, other controls below U+0020 as `\u00xx` (lowercase hex),
//!   everything else (DEL, U+2028, non-ASCII) written raw as UTF-8.
//! - Integers in decimal; doubles like C `%.17g` (`0.1` is `0.10000000000000001`,
//!   `1e17` is `1e+17`, `-0.0` is `-0`); NaN and infinities are an error.
//! - Pretty output: two-space indent, `" : "` between key and value, empty containers
//!   written as an opening bracket, a blank line and the closing bracket, no final newline.

use crate::collate::compare_keys;
use crate::value::{Number, Value};

/// Writer options; the default matches `JSONSerialization` with no options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    /// Order object keys like Foundation `.sortedKeys` (numeric, case-insensitive collation).
    pub sorted_keys: bool,
    /// Indent like Foundation `.prettyPrinted`.
    pub pretty: bool,
    /// Write `/` as `\/` (Foundation's default; off is `.withoutEscapingSlashes`).
    pub escape_slashes: bool,
    /// Allow a scalar at the top level (Foundation `.fragmentsAllowed`).
    pub fragments_allowed: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions {
            sorted_keys: false,
            pretty: false,
            escape_slashes: true,
            fragments_allowed: false,
        }
    }
}

impl WriteOptions {
    /// Options of the settings file: `[.prettyPrinted, .sortedKeys]`.
    pub fn pretty_sorted() -> Self {
        WriteOptions {
            sorted_keys: true,
            pretty: true,
            ..WriteOptions::default()
        }
    }
}

/// Why a value could not be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// A NaN or infinite double.
    NonFiniteNumber,
    /// A scalar at the top level without `fragments_allowed`.
    InvalidTopLevel,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NonFiniteNumber => f.write_str("Invalid number value in JSON write"),
            WriteError::InvalidTopLevel => f.write_str("Invalid top-level type in JSON write"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Serializes with default options (compact, insertion order, `\/` escaped).
pub fn to_string(value: &Value) -> Result<String, WriteError> {
    to_string_with(value, WriteOptions::default())
}

/// Serializes with default options into bytes.
pub fn to_vec(value: &Value) -> Result<Vec<u8>, WriteError> {
    to_string(value).map(String::into_bytes)
}

/// Serializes with explicit options.
pub fn to_string_with(value: &Value, options: WriteOptions) -> Result<String, WriteError> {
    if !options.fragments_allowed && !matches!(value, Value::Array(_) | Value::Object(_)) {
        return Err(WriteError::InvalidTopLevel);
    }
    let mut out = String::new();
    write_value(&mut out, value, &options, 0)?;
    Ok(out)
}

/// Serializes with explicit options into bytes.
pub fn to_vec_with(value: &Value, options: WriteOptions) -> Result<Vec<u8>, WriteError> {
    to_string_with(value, options).map(String::into_bytes)
}

fn indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn write_value(
    out: &mut String,
    value: &Value,
    o: &WriteOptions,
    level: usize,
) -> Result<(), WriteError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(out, *n)?,
        Value::String(s) => write_string(out, s, o.escape_slashes),
        Value::Array(items) => {
            out.push('[');
            if o.pretty {
                out.push('\n');
            }
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                    if o.pretty {
                        out.push('\n');
                    }
                }
                if o.pretty {
                    indent(out, level + 1);
                }
                write_value(out, item, o, level + 1)?;
            }
            if o.pretty {
                out.push('\n');
                indent(out, level);
            }
            out.push(']');
        }
        Value::Object(obj) => {
            let mut entries: Vec<&(String, Value)> = obj.entries().iter().collect();
            if o.sorted_keys {
                entries.sort_by(|a, b| compare_keys(&a.0, &b.0));
            }
            out.push('{');
            if o.pretty {
                out.push('\n');
            }
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                    if o.pretty {
                        out.push('\n');
                    }
                }
                if o.pretty {
                    indent(out, level + 1);
                }
                write_string(out, k, o.escape_slashes);
                out.push_str(if o.pretty { " : " } else { ":" });
                write_value(out, v, o, level + 1)?;
            }
            if o.pretty {
                out.push('\n');
                indent(out, level);
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Writes `s` as a quoted JSON string with Foundation's escaping.
pub fn write_string(out: &mut String, s: &str, escape_slashes: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if escape_slashes => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let v = c as u32;
                out.push_str("\\u00");
                out.push(HEX[(v >> 4) as usize] as char);
                out.push(HEX[(v & 0xF) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_number(out: &mut String, n: Number) -> Result<(), WriteError> {
    match n {
        Number::Int(i) => out.push_str(&i.to_string()),
        Number::UInt(u) => out.push_str(&u.to_string()),
        Number::Float(f) => {
            if !f.is_finite() {
                return Err(WriteError::NonFiniteNumber);
            }
            out.push_str(&format_g17(f));
        }
        Number::Decimal(d) => out.push_str(&d.to_plain_string()),
    }
    Ok(())
}

/// Formats a finite double like C `printf("%.17g")`.
pub fn format_g17(f: f64) -> String {
    const P: i32 = 17;
    // 17 significant digits, correctly rounded: "d.dddddddddddddddde<exp>".
    let sci = format!("{:.*e}", (P - 1) as usize, f);
    let (mantissa, exp) = match sci.split_once('e') {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (sci.as_str(), 0),
    };
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if !(-4..P).contains(&exp) {
        let trimmed = digits.trim_end_matches('0');
        let trimmed = if trimmed.is_empty() { "0" } else { trimmed };
        out.push_str(&trimmed[..1]);
        if trimmed.len() > 1 {
            out.push('.');
            out.push_str(&trimmed[1..]);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        let a = exp.unsigned_abs();
        if a < 10 {
            out.push('0');
        }
        out.push_str(&a.to_string());
    } else if exp >= 0 {
        let point = (exp + 1) as usize;
        let int_part = &digits[..point];
        let frac = digits[point..].trim_end_matches('0');
        out.push_str(int_part);
        if !frac.is_empty() {
            out.push('.');
            out.push_str(frac);
        }
    } else {
        out.push_str("0.");
        for _ in 0..(-exp - 1) {
            out.push('0');
        }
        out.push_str(digits.trim_end_matches('0'));
    }
    out
}
