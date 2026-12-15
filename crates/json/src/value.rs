//! JSON value types.

/// A JSON number, keeping the kind Foundation would have stored it as.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    /// Signed integer.
    Int(i64),
    /// Unsigned integer above `i64::MAX` (parsed literals that only fit in 64 unsigned bits).
    UInt(u64),
    /// Double-precision value.
    Float(f64),
    /// Decimal (Foundation `NSDecimalNumber`), produced by the parser for literals with
    /// more than 17 significant digits or integers beyond 64 bits.
    Decimal(Decimal),
}

/// A decimal number `(-1)^negative * mantissa * 10^exponent` with Foundation's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decimal {
    /// Sign.
    pub negative: bool,
    /// Digits without trailing zeros (at most 128 bits, like `NSDecimal`).
    pub mantissa: u128,
    /// Power of ten, within -128..=127.
    pub exponent: i32,
}

impl Decimal {
    /// Plain decimal text without exponent, trailing fraction zeros removed (`NSDecimalNumber` style).
    pub fn to_plain_string(&self) -> String {
        if self.mantissa == 0 {
            return "0".to_owned();
        }
        let digits = self.mantissa.to_string();
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        if self.exponent >= 0 {
            out.push_str(&digits);
            for _ in 0..self.exponent {
                out.push('0');
            }
        } else {
            let frac_len = (-self.exponent) as usize;
            if digits.len() > frac_len {
                let (int_part, frac) = digits.split_at(digits.len() - frac_len);
                out.push_str(int_part);
                out.push('.');
                out.push_str(frac);
            } else {
                out.push_str("0.");
                for _ in 0..(frac_len - digits.len()) {
                    out.push('0');
                }
                out.push_str(&digits);
            }
        }
        out
    }

    /// Nearest double.
    pub fn to_f64(&self) -> f64 {
        let text = format!(
            "{}{}e{}",
            if self.negative { "-" } else { "" },
            self.mantissa,
            self.exponent
        );
        text.parse().unwrap_or(0.0)
    }

    /// Integer part truncated toward zero, if it fits in an `i64`.
    fn trunc_i64(&self) -> Option<i64> {
        let mut m = self.mantissa;
        if self.exponent < 0 {
            for _ in 0..(-self.exponent) {
                m /= 10;
                if m == 0 {
                    break;
                }
            }
        } else {
            for _ in 0..self.exponent {
                m = m.checked_mul(10)?;
            }
        }
        let i = i64::try_from(m).ok().or({
            if self.negative && m == 1u128 << 63 {
                Some(i64::MIN)
            } else {
                None
            }
        })?;
        Some(if self.negative { i.wrapping_neg() } else { i })
    }
}

impl Number {
    /// Value as a double, converting integers.
    pub fn as_f64(self) -> f64 {
        match self {
            Number::Int(i) => i as f64,
            Number::UInt(u) => u as f64,
            Number::Float(f) => f,
            Number::Decimal(d) => d.to_f64(),
        }
    }

    /// Value as an `i64` when the conversion is exact: the truncated integer, kept only
    /// if it converts back to the same double.
    pub fn as_i64_exact(self) -> Option<i64> {
        match self {
            Number::Int(i) => Some(i),
            Number::UInt(u) => i64::try_from(u).ok(),
            Number::Float(f) => {
                if f.is_finite()
                    && f.fract() == 0.0
                    && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f)
                {
                    Some(f as i64)
                } else {
                    None
                }
            }
            Number::Decimal(d) => {
                let i = d.trunc_i64()?;
                (i as f64 == d.to_f64()).then_some(i)
            }
        }
    }
}

/// A JSON value.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Value {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number.
    Number(Number),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Value>),
    /// An object with keys in insertion order.
    Object(Object),
}

impl Value {
    /// True if the value is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The boolean, if the value is a boolean (numbers are not booleans).
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The number, if the value is a number (booleans are not numbers).
    pub fn as_number(&self) -> Option<Number> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// The number as an exact `i64` (a double with no fraction counts).
    pub fn as_i64(&self) -> Option<i64> {
        self.as_number().and_then(Number::as_i64_exact)
    }

    /// The number as a double.
    pub fn as_f64(&self) -> Option<f64> {
        self.as_number().map(Number::as_f64)
    }

    /// The string slice, if the value is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The elements, if the value is an array.
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Mutable elements, if the value is an array.
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    /// The object, if the value is an object.
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The mutable object, if the value is an object.
    pub fn as_object_mut(&mut self) -> Option<&mut Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The array as strings, only if every element is a string.
    pub fn as_string_array(&self) -> Option<Vec<String>> {
        self.as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect()
    }

    /// The array as objects, only if every element is an object.
    pub fn as_object_array(&self) -> Option<Vec<&Object>> {
        self.as_array()?.iter().map(Value::as_object).collect()
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Number(Number::Int(v))
    }
}
impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Value::Number(Number::Int(v as i64))
    }
}
impl From<u16> for Value {
    fn from(v: u16) -> Self {
        Value::Number(Number::Int(v as i64))
    }
}
impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Value::Number(Number::Int(v as i64))
    }
}
impl From<usize> for Value {
    fn from(v: usize) -> Self {
        Value::from(v as u64)
    }
}
impl From<u64> for Value {
    fn from(v: u64) -> Self {
        match i64::try_from(v) {
            Ok(i) => Value::Number(Number::Int(i)),
            Err(_) => Value::Number(Number::UInt(v)),
        }
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Number(Number::Float(v))
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::String(v.to_owned())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::String(v)
    }
}
impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::Array(v)
    }
}
impl From<Object> for Value {
    fn from(v: Object) -> Self {
        Value::Object(v)
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

/// Error from a typed optional field read: the field exists, is not null, and has the wrong type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// The offending key.
    pub key: String,
}

impl FieldError {
    /// User-facing message: `Invalid <key>.`
    pub fn message(&self) -> String {
        format!("Invalid {}.", self.key)
    }
}

impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invalid {}.", self.key)
    }
}

impl std::error::Error for FieldError {}

/// A JSON object: string keys in insertion order, each key at most once.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Object {
    entries: Vec<(String, Value)>,
}

impl Object {
    /// Empty object.
    pub fn new() -> Self {
        Object {
            entries: Vec::new(),
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Value for `key`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Mutable value for `key`.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// True if `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Sets `key`; an existing key keeps its position. Returns the previous value.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) -> Option<Value> {
        let key = key.into();
        let value = value.into();
        if let Some(slot) = self.get_mut(&key) {
            return Some(std::mem::replace(slot, value));
        }
        self.entries.push((key, value));
        None
    }

    /// Builder form of [`Object::insert`].
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.insert(key, value);
        self
    }

    /// Removes `key`, keeping the order of the others. Returns the removed value.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let idx = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(idx).1)
    }

    /// Entries in order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    /// Keys in order.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(k, _)| k)
    }

    /// Boolean at `key`; numbers do not count.
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.get(key)?.as_bool()
    }

    /// Integer at `key`, exact only, booleans excluded.
    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key)?.as_i64()
    }

    /// Number at `key` as a double, booleans excluded.
    pub fn double(&self, key: &str) -> Option<f64> {
        self.get(key)?.as_f64()
    }

    /// String at `key`, if the value is a string.
    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    /// Object at `key`, if the value is an object.
    pub fn object(&self, key: &str) -> Option<&Object> {
        self.get(key)?.as_object()
    }

    /// Array at `key`, if the value is an array.
    pub fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.get(key)?.as_array()
    }

    /// Array of strings at `key`, only if every element is a string.
    pub fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.get(key)?.as_string_array()
    }

    /// Array of objects at `key`, only if every element is an object.
    pub fn object_array(&self, key: &str) -> Option<Vec<&Object>> {
        self.get(key)?.as_object_array()
    }

    fn present(&self, key: &str) -> Option<&Value> {
        self.get(key).filter(|v| !v.is_null())
    }

    /// Optional boolean: missing or null is `None`, another type is an error.
    pub fn opt_bool(&self, key: &str) -> Result<Option<bool>, FieldError> {
        match self.present(key) {
            None => Ok(None),
            Some(v) => v.as_bool().map(Some).ok_or_else(|| FieldError {
                key: key.to_owned(),
            }),
        }
    }

    /// Optional integer: missing or null is `None`, a non-integer is an error.
    pub fn opt_int(&self, key: &str) -> Result<Option<i64>, FieldError> {
        match self.present(key) {
            None => Ok(None),
            Some(v) => v.as_i64().map(Some).ok_or_else(|| FieldError {
                key: key.to_owned(),
            }),
        }
    }

    /// Optional string: missing or null is `None`, another type is an error.
    pub fn opt_string(&self, key: &str) -> Result<Option<String>, FieldError> {
        match self.present(key) {
            None => Ok(None),
            Some(v) => v
                .as_str()
                .map(|s| Some(s.to_owned()))
                .ok_or_else(|| FieldError {
                    key: key.to_owned(),
                }),
        }
    }
}

impl<K: Into<String>, V: Into<Value>> FromIterator<(K, V)> for Object {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut o = Object::new();
        for (k, v) in iter {
            o.insert(k, v);
        }
        o
    }
}

impl IntoIterator for Object {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl std::ops::Index<&str> for Object {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        static NULL: Value = Value::Null;
        self.get(key).unwrap_or(&NULL)
    }
}

impl Object {
    pub(crate) fn push_unchecked(&mut self, key: String, value: Value) {
        self.entries.push((key, value));
    }

    pub(crate) fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }
}
