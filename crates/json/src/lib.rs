//! Dependency-free JSON value, parser and serializer.
//!
//! Output matches Foundation's `JSONSerialization` byte for byte (escaping, number
//! formatting, pretty layout); objects keep insertion order unless sorted output is
//! requested. Parsing follows `JSONSerialization.jsonObject(with:)` acceptance rules.

#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

mod collate;
mod parse;
mod value;
mod write;

pub use collate::compare_keys;
pub use parse::{
    parse, parse_object, parse_with, ParseError, ParseErrorKind, ParseOptions, MAX_DEPTH,
};
pub use value::{Decimal, FieldError, Number, Object, Value};
pub use write::{
    format_g17, push_quoted, to_string, to_string_with, to_vec, to_vec_with, WriteError,
    WriteOptions,
};

/// Message for a body that is not a JSON object (reported with HTTP status 400).
pub const INVALID_OBJECT_MESSAGE: &str = "Expected a JSON object.";

/// Builds an [`Object`] from `key => value` pairs in order.
#[macro_export]
macro_rules! object {
    () => { $crate::Object::new() };
    ($($k:expr => $v:expr),+ $(,)?) => {{
        let mut o = $crate::Object::new();
        $( o.insert($k, $v); )+
        o
    }};
}
