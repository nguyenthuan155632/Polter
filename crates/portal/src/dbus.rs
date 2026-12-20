//! A small blocking D-Bus client: wire format, SASL EXTERNAL authentication, unix fd passing and
//! a reader thread that routes replies to callers and everything else to one handler.
//!
//! It covers what the portal needs (and what the test portal needs to serve): method calls,
//! replies, errors and signals with the basic and container types. It is not a general binding.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Longest message accepted, as the specification allows.
const MAX_MESSAGE: usize = 128 << 20;
/// Deepest container nesting accepted while parsing.
const MAX_DEPTH: u32 = 64;
/// Most file descriptors accepted with one read.
const MAX_FDS: usize = 32;

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;
/// Header flag: the sender does not want a reply.
pub const NO_REPLY_EXPECTED: u8 = 1;
/// `RequestName` flag: fail at once instead of waiting in line for a taken name.
pub const NAME_DO_NOT_QUEUE: u32 = 4;
/// `RequestName` answer: the name is now ours.
pub const NAME_PRIMARY_OWNER: u32 = 1;
/// `RequestName` answer: the name was ours already.
pub const NAME_ALREADY_OWNER: u32 = 4;

/// A D-Bus value. Arrays carry their element signature so that empty arrays can be written.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Path(String),
    Signature(String),
    /// Index into the message's file descriptors.
    Fd(u32),
    Array(String, Vec<Value>),
    Struct(Vec<Value>),
    DictEntry(Box<Value>, Box<Value>),
    Variant(Box<Value>),
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(s.to_string())
    }

    pub fn path(s: &str) -> Value {
        Value::Path(s.to_string())
    }

    pub fn variant(v: Value) -> Value {
        Value::Variant(Box::new(v))
    }

    /// An `a{sv}` dictionary.
    pub fn dict<K: Into<String>>(entries: impl IntoIterator<Item = (K, Value)>) -> Value {
        Value::Array(
            "{sv}".into(),
            entries
                .into_iter()
                .map(|(k, v)| {
                    Value::DictEntry(Box::new(Value::Str(k.into())), Box::new(Value::variant(v)))
                })
                .collect(),
        )
    }

    /// An `as` array.
    pub fn strings<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> Value {
        Value::Array(
            "s".into(),
            items
                .into_iter()
                .map(|s| Value::Str(s.as_ref().to_string()))
                .collect(),
        )
    }

    /// An `ay` byte array.
    pub fn bytes(data: &[u8]) -> Value {
        Value::Array("y".into(), data.iter().map(|&b| Value::Byte(b)).collect())
    }

    pub fn signature(&self) -> String {
        match self {
            Value::Byte(_) => "y".into(),
            Value::Bool(_) => "b".into(),
            Value::I16(_) => "n".into(),
            Value::U16(_) => "q".into(),
            Value::I32(_) => "i".into(),
            Value::U32(_) => "u".into(),
            Value::I64(_) => "x".into(),
            Value::U64(_) => "t".into(),
            Value::F64(_) => "d".into(),
            Value::Str(_) => "s".into(),
            Value::Path(_) => "o".into(),
            Value::Signature(_) => "g".into(),
            Value::Fd(_) => "h".into(),
            Value::Array(elem, _) => format!("a{elem}"),
            Value::Struct(fields) => {
                let mut s = String::from("(");
                for f in fields {
                    s.push_str(&f.signature());
                }
                s.push(')');
                s
            }
            Value::DictEntry(k, v) => format!("{{{}{}}}", k.signature(), v.signature()),
            Value::Variant(_) => "v".into(),
        }
    }

    /// The value with any variant wrappers removed.
    pub fn inner(&self) -> &Value {
        let mut v = self;
        while let Value::Variant(inner) = v {
            v = inner;
        }
        v
    }

    pub fn as_str(&self) -> Option<&str> {
        match self.inner() {
            Value::Str(s) | Value::Path(s) | Value::Signature(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match *self.inner() {
            Value::U32(v) => Some(v),
            Value::I32(v) => u32::try_from(v).ok(),
            Value::Byte(v) => Some(v.into()),
            Value::U16(v) => Some(v.into()),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match *self.inner() {
            Value::I32(v) => Some(v),
            Value::U32(v) => i32::try_from(v).ok(),
            Value::I16(v) => Some(v.into()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self.inner() {
            Value::Bool(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self.inner() {
            Value::F64(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_fd_index(&self) -> Option<u32> {
        match *self.inner() {
            Value::Fd(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self.inner() {
            Value::Array(_, items) => Some(items),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&[Value]> {
        match self.inner() {
            Value::Struct(fields) => Some(fields),
            _ => None,
        }
    }

    /// Looks a key up in a dictionary with string keys (`a{sv}`, `a{ss}`, ...).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_array()?.iter().find_map(|e| match e {
            Value::DictEntry(k, v) if k.as_str() == Some(key) => Some(v.inner()),
            _ => None,
        })
    }

    pub fn string_list(&self) -> Vec<String> {
        self.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Errors of the bus layer.
#[derive(Debug, Clone, PartialEq)]
pub enum BusError {
    /// No session bus address, or connecting or authenticating failed.
    Connect(String),
    /// The connection is gone.
    Disconnected,
    /// No reply in time.
    Timeout,
    /// The peer answered with a D-Bus error.
    Remote { name: String, message: String },
    /// A malformed message or an unexpected reply.
    Protocol(String),
}

impl std::fmt::Display for BusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BusError::Connect(why) => write!(f, "cannot connect to the session bus: {why}"),
            BusError::Disconnected => f.write_str("the session bus connection was closed"),
            BusError::Timeout => f.write_str("no answer on the session bus in time"),
            BusError::Remote { name, message } => write!(f, "{name}: {message}"),
            BusError::Protocol(why) => write!(f, "D-Bus protocol error: {why}"),
        }
    }
}

/// One D-Bus message.
#[derive(Debug, Default)]
pub struct Message {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
    pub fds: Vec<OwnedFd>,
}

impl Message {
    pub fn call(dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            kind: METHOD_CALL,
            destination: Some(dest.into()),
            path: Some(path.into()),
            interface: Some(iface.into()),
            member: Some(member.into()),
            body,
            ..Message::default()
        }
    }

    pub fn signal(path: &str, iface: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            kind: SIGNAL,
            path: Some(path.into()),
            interface: Some(iface.into()),
            member: Some(member.into()),
            body,
            ..Message::default()
        }
    }

    pub fn is(&self, iface: &str, member: &str) -> bool {
        self.interface.as_deref() == Some(iface) && self.member.as_deref() == Some(member)
    }

    pub fn arg(&self, i: usize) -> Option<&Value> {
        self.body.get(i)
    }

    /// A duplicate of the file descriptor that argument `i` refers to.
    pub fn fd(&self, i: usize) -> Option<OwnedFd> {
        let index = self.body.get(i)?.as_fd_index()? as usize;
        self.fds.get(index)?.try_clone().ok()
    }

    pub fn signature(&self) -> String {
        self.body.iter().map(Value::signature).collect()
    }

    /// Serializes the message (little endian) with the given serial.
    pub fn encode(&self, serial: u32) -> Result<Vec<u8>, BusError> {
        let mut body = Writer::default();
        for v in &self.body {
            body.write(v)?;
        }
        let mut fields = Vec::new();
        let mut field = |code: u8, v: Value| {
            fields.push(Value::Struct(vec![Value::Byte(code), Value::variant(v)]));
        };
        if let Some(p) = &self.path {
            field(1, Value::Path(p.clone()));
        }
        if let Some(i) = &self.interface {
            field(2, Value::Str(i.clone()));
        }
        if let Some(m) = &self.member {
            field(3, Value::Str(m.clone()));
        }
        if let Some(e) = &self.error_name {
            field(4, Value::Str(e.clone()));
        }
        if let Some(r) = self.reply_serial {
            field(5, Value::U32(r));
        }
        if let Some(d) = &self.destination {
            field(6, Value::Str(d.clone()));
        }
        if let Some(s) = &self.sender {
            field(7, Value::Str(s.clone()));
        }
        if !self.body.is_empty() {
            field(8, Value::Signature(self.signature()));
        }
        if !self.fds.is_empty() {
            field(9, Value::U32(self.fds.len() as u32));
        }
        let body_len = u32::try_from(body.buf.len())
            .map_err(|_| BusError::Protocol("message too long".into()))?;
        let mut w = Writer::default();
        w.buf.extend_from_slice(&[b'l', self.kind, self.flags, 1]);
        w.write(&Value::U32(body_len))?;
        w.write(&Value::U32(serial))?;
        w.write(&Value::Array("(yv)".into(), fields))?;
        w.pad(8);
        w.buf.extend_from_slice(&body.buf);
        if w.buf.len() > MAX_MESSAGE {
            return Err(BusError::Protocol("message too long".into()));
        }
        Ok(w.buf)
    }
}

/// Total length of the message that starts the buffer, once its first 16 bytes are there.
fn message_length(head: &[u8]) -> Result<Option<usize>, BusError> {
    if head.len() < 16 {
        return Ok(None);
    }
    let big = match head[0] {
        b'l' => false,
        b'B' => true,
        _ => return Err(BusError::Protocol("bad endianness mark".into())),
    };
    let u32_at = |i: usize| {
        let b = [head[i], head[i + 1], head[i + 2], head[i + 3]];
        if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let body = u32_at(4) as usize;
    let fields = u32_at(12) as usize;
    let header = (16 + fields).div_ceil(8) * 8;
    let total = header
        .checked_add(body)
        .filter(|&t| t <= MAX_MESSAGE)
        .ok_or_else(|| BusError::Protocol("message too long".into()))?;
    Ok(Some(total))
}

/// Parses one complete message, without its file descriptors; also returns how many
/// descriptors belong to it.
pub fn decode(bytes: &[u8]) -> Result<(Message, usize), BusError> {
    let total = message_length(bytes)?.ok_or_else(|| BusError::Protocol("short".into()))?;
    if bytes.len() < total {
        return Err(BusError::Protocol("short message".into()));
    }
    let big = bytes[0] == b'B';
    let mut r = Reader {
        buf: &bytes[..total],
        pos: 12,
        big,
        depth: 0,
    };
    let fields = r.read_one(b"a(yv)")?;
    let header_end = r.pos.div_ceil(8) * 8;
    let mut msg = Message {
        kind: bytes[1],
        flags: bytes[2],
        ..Message::default()
    };
    msg.serial = Reader {
        buf: bytes,
        pos: 8,
        big,
        depth: 0,
    }
    .u32()?;
    let mut signature = String::new();
    let mut n_fds = 0u32;
    for f in fields.as_array().unwrap_or_default() {
        let Some([Value::Byte(code), v]) = f.as_struct() else {
            continue;
        };
        let v = v.inner();
        match code {
            1 => msg.path = v.as_str().map(String::from),
            2 => msg.interface = v.as_str().map(String::from),
            3 => msg.member = v.as_str().map(String::from),
            4 => msg.error_name = v.as_str().map(String::from),
            5 => msg.reply_serial = v.as_u32(),
            6 => msg.destination = v.as_str().map(String::from),
            7 => msg.sender = v.as_str().map(String::from),
            8 => signature = v.as_str().unwrap_or_default().to_string(),
            9 => n_fds = v.as_u32().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = Reader {
        buf: &bytes[header_end..total],
        pos: 0,
        big,
        depth: 0,
    };
    let mut sig = signature.as_bytes();
    while !sig.is_empty() {
        let (one, rest) = split_type(sig)?;
        msg.body.push(body.read_one(one)?);
        sig = rest;
    }
    Ok((msg, n_fds as usize))
}

/// Splits the first complete type off a signature.
fn split_type(sig: &[u8]) -> Result<(&[u8], &[u8]), BusError> {
    let bad = || BusError::Protocol("bad signature".into());
    let first = *sig.first().ok_or_else(bad)?;
    let len = match first {
        b'a' => {
            let (elem, _) = split_type(&sig[1..])?;
            1 + elem.len()
        }
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            let mut i = 1;
            loop {
                if sig.get(i) == Some(&close) {
                    break i + 1;
                }
                if i >= sig.len() {
                    return Err(bad());
                }
                let (t, _) = split_type(&sig[i..])?;
                i += t.len();
            }
        }
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'h' | b'v' => 1,
        _ => return Err(bad()),
    };
    if sig.len() > 255 {
        return Err(bad());
    }
    Ok(sig.split_at(len))
}

fn alignment(code: u8) -> usize {
    match code {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

#[derive(Default)]
struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn pad(&mut self, align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }

    fn put(&mut self, align: usize, bytes: &[u8]) {
        self.pad(align);
        self.buf.extend_from_slice(bytes);
    }

    fn string(&mut self, s: &str) -> Result<(), BusError> {
        if s.contains('\0') {
            return Err(BusError::Protocol("string with a NUL byte".into()));
        }
        let len = u32::try_from(s.len()).map_err(|_| BusError::Protocol("long string".into()))?;
        self.put(4, &len.to_le_bytes());
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    fn signature(&mut self, s: &str) -> Result<(), BusError> {
        let len = u8::try_from(s.len()).map_err(|_| BusError::Protocol("long signature".into()))?;
        self.buf.push(len);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    fn write(&mut self, v: &Value) -> Result<(), BusError> {
        match v {
            Value::Byte(b) => self.buf.push(*b),
            Value::Bool(b) => self.put(4, &u32::from(*b).to_le_bytes()),
            Value::I16(x) => self.put(2, &x.to_le_bytes()),
            Value::U16(x) => self.put(2, &x.to_le_bytes()),
            Value::I32(x) => self.put(4, &x.to_le_bytes()),
            Value::U32(x) | Value::Fd(x) => self.put(4, &x.to_le_bytes()),
            Value::I64(x) => self.put(8, &x.to_le_bytes()),
            Value::U64(x) => self.put(8, &x.to_le_bytes()),
            Value::F64(x) => self.put(8, &x.to_le_bytes()),
            Value::Str(s) | Value::Path(s) => self.string(s)?,
            Value::Signature(s) => self.signature(s)?,
            Value::Array(elem, items) => {
                self.pad(4);
                let at = self.buf.len();
                self.buf.extend_from_slice(&[0; 4]);
                self.pad(alignment(*elem.as_bytes().first().unwrap_or(&b'y')));
                let start = self.buf.len();
                for item in items {
                    if item.signature() != *elem {
                        return Err(BusError::Protocol("array of mixed types".into()));
                    }
                    self.write(item)?;
                }
                let len = u32::try_from(self.buf.len() - start)
                    .map_err(|_| BusError::Protocol("long array".into()))?;
                self.buf[at..at + 4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Struct(fields) => {
                self.pad(8);
                for f in fields {
                    self.write(f)?;
                }
            }
            Value::DictEntry(k, v) => {
                self.pad(8);
                self.write(k)?;
                self.write(v)?;
            }
            Value::Variant(inner) => {
                self.signature(&inner.signature())?;
                self.write(inner)?;
            }
        }
        Ok(())
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    big: bool,
    depth: u32,
}

impl Reader<'_> {
    fn short() -> BusError {
        BusError::Protocol("truncated message".into())
    }

    fn align(&mut self, align: usize) -> Result<(), BusError> {
        let to = self.pos.div_ceil(align) * align;
        if to > self.buf.len() {
            return Err(Self::short());
        }
        self.pos = to;
        Ok(())
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], BusError> {
        self.align(N.min(8))?;
        let end = self.pos.checked_add(N).ok_or_else(Self::short)?;
        let bytes = self.buf.get(self.pos..end).ok_or_else(Self::short)?;
        self.pos = end;
        let mut out = [0; N];
        out.copy_from_slice(bytes);
        if self.big {
            out.reverse();
        }
        Ok(out)
    }

    fn u32(&mut self) -> Result<u32, BusError> {
        Ok(u32::from_le_bytes(self.take::<4>()?))
    }

    fn bytes(&mut self, len: usize) -> Result<&[u8], BusError> {
        let end = self.pos.checked_add(len).ok_or_else(Self::short)?;
        let out = self.buf.get(self.pos..end).ok_or_else(Self::short)?;
        self.pos = end;
        Ok(out)
    }

    fn text(&mut self, len: usize) -> Result<String, BusError> {
        let raw = self.bytes(len + 1)?;
        if raw[len] != 0 {
            return Err(BusError::Protocol("string without NUL".into()));
        }
        String::from_utf8(raw[..len].to_vec())
            .map_err(|_| BusError::Protocol("string is not UTF-8".into()))
    }

    fn read_one(&mut self, sig: &[u8]) -> Result<Value, BusError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(BusError::Protocol("nested too deep".into()));
        }
        let v = self.read_inner(sig);
        self.depth -= 1;
        v
    }

    fn read_inner(&mut self, sig: &[u8]) -> Result<Value, BusError> {
        let code = *sig
            .first()
            .ok_or_else(|| BusError::Protocol("empty type".into()))?;
        Ok(match code {
            b'y' => Value::Byte(self.bytes(1)?[0]),
            b'b' => Value::Bool(self.u32()? != 0),
            b'n' => Value::I16(i16::from_le_bytes(self.take::<2>()?)),
            b'q' => Value::U16(u16::from_le_bytes(self.take::<2>()?)),
            b'i' => Value::I32(i32::from_le_bytes(self.take::<4>()?)),
            b'u' => Value::U32(self.u32()?),
            b'h' => Value::Fd(self.u32()?),
            b'x' => Value::I64(i64::from_le_bytes(self.take::<8>()?)),
            b't' => Value::U64(u64::from_le_bytes(self.take::<8>()?)),
            b'd' => Value::F64(f64::from_le_bytes(self.take::<8>()?)),
            b's' | b'o' => {
                let len = self.u32()? as usize;
                let s = self.text(len)?;
                if code == b's' {
                    Value::Str(s)
                } else {
                    Value::Path(s)
                }
            }
            b'g' => {
                let len = self.bytes(1)?[0] as usize;
                Value::Signature(self.text(len)?)
            }
            b'v' => {
                let len = self.bytes(1)?[0] as usize;
                let inner = self.text(len)?;
                let (one, rest) = split_type(inner.as_bytes())?;
                if !rest.is_empty() {
                    return Err(BusError::Protocol("variant with several types".into()));
                }
                Value::variant(self.read_one(one)?)
            }
            b'a' => {
                let len = self.u32()? as usize;
                if len > 64 << 20 {
                    return Err(BusError::Protocol("array too long".into()));
                }
                let (elem, _) = split_type(&sig[1..])?;
                self.align(alignment(elem[0]))?;
                let end = self.pos.checked_add(len).ok_or_else(Self::short)?;
                if end > self.buf.len() {
                    return Err(Self::short());
                }
                let mut items = Vec::new();
                while self.pos < end {
                    items.push(self.read_one(elem)?);
                }
                if self.pos != end {
                    return Err(BusError::Protocol("array length mismatch".into()));
                }
                let elem = std::str::from_utf8(elem)
                    .map_err(|_| BusError::Protocol("bad signature".into()))?;
                Value::Array(elem.to_string(), items)
            }
            b'(' | b'{' => {
                self.align(8)?;
                let (whole, _) = split_type(sig)?;
                let mut inner = &whole[1..whole.len() - 1];
                let mut fields = Vec::new();
                while !inner.is_empty() {
                    let (one, rest) = split_type(inner)?;
                    fields.push(self.read_one(one)?);
                    inner = rest;
                }
                if code == b'{' {
                    let mut it = fields.into_iter();
                    match (it.next(), it.next(), it.next()) {
                        (Some(k), Some(v), None) => Value::DictEntry(Box::new(k), Box::new(v)),
                        _ => return Err(BusError::Protocol("bad dict entry".into())),
                    }
                } else {
                    Value::Struct(fields)
                }
            }
            _ => return Err(BusError::Protocol("unknown type".into())),
        })
    }
}

/// What the reader thread hands to the connection's handler.
pub enum Incoming {
    Signal(Message),
    Call(Message),
    Disconnected,
}

type Handler = Box<dyn Fn(Incoming) + Send + Sync>;

struct Inner {
    writer: Mutex<UnixStream>,
    serial: AtomicU32,
    pending: Mutex<HashMap<u32, Sender<Message>>>,
    closed: AtomicBool,
    unique_name: Mutex<String>,
}

/// A connection to a message bus. Cloning shares it.
#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
}

/// Default timeout for method calls.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(25);

impl Bus {
    /// Connects to the session bus named by `DBUS_SESSION_BUS_ADDRESS` (or `$XDG_RUNTIME_DIR/bus`).
    pub fn session(handler: Handler) -> Result<Bus, BusError> {
        let address = match std::env::var("DBUS_SESSION_BUS_ADDRESS") {
            Ok(a) if !a.is_empty() => a,
            _ => match std::env::var("XDG_RUNTIME_DIR") {
                Ok(dir) if !dir.is_empty() => format!("unix:path={dir}/bus"),
                _ => {
                    return Err(BusError::Connect(
                        "DBUS_SESSION_BUS_ADDRESS is not set".into(),
                    ))
                }
            },
        };
        Bus::connect(&address, handler)
    }

    /// Connects to a bus address such as `unix:path=/run/user/1000/bus`.
    pub fn connect(address: &str, handler: Handler) -> Result<Bus, BusError> {
        let stream = open_address(address)?;
        authenticate(&stream)?;
        let reader = stream
            .try_clone()
            .map_err(|e| BusError::Connect(e.to_string()))?;
        let bus = Bus {
            inner: Arc::new(Inner {
                writer: Mutex::new(stream),
                serial: AtomicU32::new(1),
                pending: Mutex::new(HashMap::new()),
                closed: AtomicBool::new(false),
                unique_name: Mutex::new(String::new()),
            }),
        };
        let weak = Arc::downgrade(&bus.inner);
        std::thread::Builder::new()
            .name("polter-dbus".into())
            .spawn(move || read_loop(reader, weak, handler))
            .map_err(|e| BusError::Connect(e.to_string()))?;
        let reply = bus.call(
            Message::call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "Hello",
                vec![],
            ),
            CALL_TIMEOUT,
        )?;
        let name = reply
            .arg(0)
            .and_then(Value::as_str)
            .ok_or_else(|| BusError::Protocol("Hello without a name".into()))?
            .to_string();
        *lock(&bus.inner.unique_name) = name;
        Ok(bus)
    }

    /// The connection's unique name, for example `:1.42`.
    pub fn unique_name(&self) -> String {
        lock(&self.inner.unique_name).clone()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    fn next_serial(&self) -> u32 {
        loop {
            let s = self.inner.serial.fetch_add(1, Ordering::SeqCst);
            if s != 0 {
                return s;
            }
        }
    }

    /// Sends a message without waiting for anything; returns its serial.
    pub fn send(&self, msg: &Message) -> Result<u32, BusError> {
        if self.is_closed() {
            return Err(BusError::Disconnected);
        }
        let serial = self.next_serial();
        let bytes = msg.encode(serial)?;
        let fds: Vec<RawFd> = msg.fds.iter().map(AsRawFd::as_raw_fd).collect();
        let stream = lock(&self.inner.writer);
        write_with_fds(&stream, &bytes, &fds).map_err(|_| BusError::Disconnected)?;
        Ok(serial)
    }

    /// Calls a method and waits for the reply. A D-Bus error reply becomes `BusError::Remote`.
    pub fn call(&self, msg: Message, timeout: Duration) -> Result<Message, BusError> {
        let rx = self.call_async(&msg)?;
        let reply = match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => return Err(BusError::Timeout),
            Err(RecvTimeoutError::Disconnected) => return Err(BusError::Disconnected),
        };
        if reply.kind == ERROR {
            return Err(BusError::Remote {
                name: reply.error_name.clone().unwrap_or_default(),
                message: reply
                    .arg(0)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            });
        }
        Ok(reply)
    }

    /// Sends a call and returns the channel its reply will arrive on.
    pub fn call_async(&self, msg: &Message) -> Result<Receiver<Message>, BusError> {
        let (tx, rx) = mpsc::channel();
        // Register before sending so a fast reply cannot be missed.
        let mut pending = lock(&self.inner.pending);
        let serial = self.send(msg)?;
        pending.insert(serial, tx);
        Ok(rx)
    }

    /// Sends a call that wants no reply.
    pub fn call_no_reply(&self, mut msg: Message) -> Result<(), BusError> {
        msg.flags |= NO_REPLY_EXPECTED;
        self.send(&msg).map(|_| ())
    }

    /// Answers a method call.
    pub fn reply(
        &self,
        call: &Message,
        body: Vec<Value>,
        fds: Vec<OwnedFd>,
    ) -> Result<(), BusError> {
        let msg = Message {
            kind: METHOD_RETURN,
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            body,
            fds,
            ..Message::default()
        };
        self.send(&msg).map(|_| ())
    }

    /// Answers a method call with an error.
    pub fn reply_error(&self, call: &Message, name: &str, text: &str) -> Result<(), BusError> {
        let msg = Message {
            kind: ERROR,
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            error_name: Some(name.into()),
            body: vec![Value::str(text)],
            ..Message::default()
        };
        self.send(&msg).map(|_| ())
    }

    /// Calls a method on the bus daemon itself.
    pub fn daemon(&self, member: &str, body: Vec<Value>) -> Result<Message, BusError> {
        self.call(
            Message::call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                member,
                body,
            ),
            CALL_TIMEOUT,
        )
    }

    /// Asks the bus for a well-known name; true when the connection owns it afterwards.
    pub fn request_name(&self, name: &str, flags: u32) -> Result<bool, BusError> {
        let reply = self.daemon("RequestName", vec![Value::str(name), Value::U32(flags)])?;
        let answer = reply.arg(0).and_then(Value::as_u32);
        Ok(matches!(
            answer,
            Some(NAME_PRIMARY_OWNER | NAME_ALREADY_OWNER)
        ))
    }

    /// Whether some connection owns `name` now.
    pub fn name_has_owner(&self, name: &str) -> Result<bool, BusError> {
        let reply = self.daemon("NameHasOwner", vec![Value::str(name)])?;
        Ok(reply.arg(0).and_then(Value::as_bool) == Some(true))
    }

    /// Broadcasts a signal from object `path`.
    pub fn emit(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Result<(), BusError> {
        self.send(&Message::signal(path, iface, member, body))
            .map(|_| ())
    }

    /// Closes the socket; the reader thread ends and pending calls fail.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let stream = lock(&self.inner.writer);
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Locks a mutex, carrying on after a panic elsewhere: the protected data stays consistent
/// because every critical section here is a single assignment or map operation.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_loop(mut stream: UnixStream, inner: std::sync::Weak<Inner>, handler: Handler) {
    let mut buf: Vec<u8> = Vec::new();
    let mut fds: VecDeque<OwnedFd> = VecDeque::new();
    let mut chunk = vec![0u8; 64 * 1024];
    'outer: loop {
        // Dispatch every complete message in the buffer.
        loop {
            let total = match message_length(&buf) {
                Ok(Some(t)) if buf.len() >= t => t,
                Ok(_) => break,
                Err(_) => break 'outer,
            };
            let Ok((mut msg, n_fds)) = decode(&buf[..total]) else {
                break 'outer;
            };
            buf.drain(..total);
            msg.fds = Vec::with_capacity(n_fds);
            for _ in 0..n_fds {
                match fds.pop_front() {
                    Some(fd) => msg.fds.push(fd),
                    None => break 'outer,
                }
            }
            let Some(inner) = inner.upgrade() else {
                return;
            };
            match msg.kind {
                METHOD_RETURN | ERROR => {
                    let tx = msg
                        .reply_serial
                        .and_then(|s| lock(&inner.pending).remove(&s));
                    if let Some(tx) = tx {
                        let _ = tx.send(msg);
                    }
                }
                SIGNAL => handler(Incoming::Signal(msg)),
                METHOD_CALL => handler(Incoming::Call(msg)),
                _ => {}
            }
        }
        match read_with_fds(&mut stream, &mut chunk, &mut fds) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    if let Some(inner) = inner.upgrade() {
        inner.closed.store(true, Ordering::SeqCst);
        lock(&inner.pending).clear();
    }
    handler(Incoming::Disconnected);
}

fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn open_address(address: &str) -> Result<UnixStream, BusError> {
    let mut last = String::from("no usable address");
    for entry in address.split(';').filter(|e| !e.is_empty()) {
        let Some(params) = entry.strip_prefix("unix:") else {
            last = format!("unsupported transport in {entry}");
            continue;
        };
        let mut path = None;
        let mut abstract_name = None;
        for kv in params.split(',') {
            if let Some(v) = kv.strip_prefix("path=") {
                path = Some(unescape(v));
            } else if let Some(v) = kv.strip_prefix("abstract=") {
                abstract_name = Some(unescape(v));
            }
        }
        let result = if let Some(p) = path {
            UnixStream::connect(&p)
        } else if let Some(name) = abstract_name {
            use std::os::linux::net::SocketAddrExt;
            std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
                .and_then(|a| UnixStream::connect_addr(&a))
        } else {
            last = format!("no path in {entry}");
            continue;
        };
        match result {
            Ok(s) => return Ok(s),
            Err(e) => last = format!("{entry}: {e}"),
        }
    }
    Err(BusError::Connect(last))
}

fn read_line(stream: &mut UnixStream) -> Result<String, BusError> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(1) => {}
            _ => return Err(BusError::Connect("authentication cut off".into())),
        }
        if byte[0] == b'\n' {
            break;
        }
        if line.len() > 4096 {
            return Err(BusError::Connect("authentication line too long".into()));
        }
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

fn authenticate(stream: &UnixStream) -> Result<(), BusError> {
    let mut s = stream;
    let err = |e: std::io::Error| BusError::Connect(e.to_string());
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() }.to_string();
    let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    s.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())
        .map_err(err)?;
    let mut r = stream.try_clone().map_err(err)?;
    let answer = read_line(&mut r)?;
    if !answer.starts_with("OK ") {
        return Err(BusError::Connect(format!(
            "bus refused authentication: {answer}"
        )));
    }
    s.write_all(b"NEGOTIATE_UNIX_FD\r\n").map_err(err)?;
    let answer = read_line(&mut r)?;
    if !answer.starts_with("AGREE_UNIX_FD") {
        return Err(BusError::Connect("bus cannot pass file descriptors".into()));
    }
    s.write_all(b"BEGIN\r\n").map_err(err)?;
    let _ = stream.set_read_timeout(None);
    Ok(())
}

fn write_with_fds(stream: &UnixStream, bytes: &[u8], fds: &[RawFd]) -> std::io::Result<()> {
    let mut sent = 0;
    if !fds.is_empty() {
        let fd_bytes = std::mem::size_of_val(fds);
        // SAFETY: CMSG_SPACE only computes a size.
        let space = unsafe { libc::CMSG_SPACE(fd_bytes as u32) } as usize;
        let mut control = vec![0u64; space.div_ceil(8)];
        let mut iov = libc::iovec {
            iov_base: bytes.as_ptr() as *mut libc::c_void,
            iov_len: bytes.len(),
        };
        // SAFETY: msghdr is plain data; zeroed is a valid empty header.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        // SAFETY: the control buffer is large enough for one header with `fds`, as computed by
        // CMSG_SPACE, and is 8-byte aligned; the pointers stay valid for the sendmsg call.
        let n = unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(fd_bytes as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                fd_bytes,
            );
            libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        sent = n as usize;
    }
    let mut s = stream;
    s.write_all(&bytes[sent..])
}

fn read_with_fds(
    stream: &mut UnixStream,
    buf: &mut [u8],
    fds: &mut VecDeque<OwnedFd>,
) -> std::io::Result<usize> {
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * 4) as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: msghdr is plain data; zeroed is a valid empty header.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    let n = loop {
        // SAFETY: iov points into `buf` and control into `control`, both alive and sized as
        // declared in the header.
        let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        break n as usize;
    };
    // SAFETY: the kernel filled `control` up to msg_controllen; the CMSG macros walk only
    // within it, and every SCM_RIGHTS payload holds whole file descriptors we now own.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg);
                let len = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for i in 0..len / 4 {
                    let fd = std::ptr::read_unaligned(data.add(i * 4).cast::<RawFd>());
                    fds.push_back(OwnedFd::from_raw_fd(fd));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(body: Vec<Value>) -> Message {
        let mut msg = Message::call("a.b", "/a/b", "a.b.C", "M", body);
        msg.sender = Some(":1.5".into());
        let bytes = msg.encode(7).unwrap();
        let (back, n_fds) = decode(&bytes).unwrap();
        assert_eq!(n_fds, 0);
        assert_eq!(message_length(&bytes).unwrap(), Some(bytes.len()));
        assert_eq!(back.serial, 7);
        assert_eq!(back.path.as_deref(), Some("/a/b"));
        assert_eq!(back.sender.as_deref(), Some(":1.5"));
        back
    }

    #[test]
    fn values_survive_a_roundtrip() {
        let body = vec![
            Value::path("/org/x"),
            Value::dict([
                ("types", Value::U32(3)),
                ("multiple", Value::Bool(true)),
                ("token", Value::str("abc")),
                ("pos", Value::Struct(vec![Value::I32(-5), Value::I32(7)])),
                ("mimes", Value::strings(["text/plain", "a"])),
                ("empty", Value::Array("{sv}".into(), vec![])),
            ]),
            Value::F64(1.5),
            Value::Byte(9),
            Value::I64(-1),
            Value::Fd(0),
            Value::Array(
                "(ua{sv})".into(),
                vec![Value::Struct(vec![
                    Value::U32(44),
                    Value::dict([(
                        "size",
                        Value::Struct(vec![Value::I32(1920), Value::I32(1080)]),
                    )]),
                ])],
            ),
        ];
        let back = roundtrip(body.clone());
        assert_eq!(back.body, body);
        assert_eq!(back.body[1].get("types").and_then(Value::as_u32), Some(3));
        assert_eq!(
            back.body[1].get("token").and_then(Value::as_str),
            Some("abc")
        );
        assert_eq!(
            back.body[1].get("mimes").unwrap().string_list(),
            ["text/plain", "a"]
        );
    }

    #[test]
    fn server_side_shapes_survive_a_roundtrip() {
        // An icon pixmap list (`a(iiay)`), a menu layout node (`(ia{sv}av)`) and a group of
        // item properties (`a(ia{sv})`), as a StatusNotifierItem and dbusmenu send them.
        let child = Value::Struct(vec![
            Value::I32(2),
            Value::dict([("type", Value::str("separator"))]),
            Value::Array("v".into(), vec![]),
        ]);
        let layout = Value::Struct(vec![
            Value::I32(0),
            Value::dict([("children-display", Value::str("submenu"))]),
            Value::Array("v".into(), vec![Value::variant(child)]),
        ]);
        let body = vec![
            Value::Array(
                "(iiay)".into(),
                vec![Value::Struct(vec![
                    Value::I32(1),
                    Value::I32(1),
                    Value::bytes(&[255, 1, 2, 3]),
                ])],
            ),
            Value::U32(7),
            layout,
            Value::Array(
                "(ia{sv})".into(),
                vec![Value::Struct(vec![
                    Value::I32(4),
                    Value::dict([("toggle-state", Value::I32(1))]),
                ])],
            ),
            Value::Struct(vec![
                Value::str(""),
                Value::Array("(iiay)".into(), vec![]),
                Value::str("Polter"),
                Value::str("Ready"),
            ]),
        ];
        assert_eq!(
            Message::call("a.b", "/a", "a.b", "M", body.clone()).signature(),
            "a(iiay)u(ia{sv}av)a(ia{sv})(sa(iiay)ss)"
        );
        let back = roundtrip(body.clone());
        assert_eq!(back.body, body);
        assert_eq!(Value::bytes(&[9]).signature(), "ay");
    }

    #[test]
    fn known_bytes_decode() {
        // A Hello call as dbus-send writes it (little endian).
        let mut msg = Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            vec![],
        );
        msg.flags = 0;
        let bytes = msg.encode(1).unwrap();
        assert_eq!(&bytes[..4], b"l\x01\x00\x01");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0);
        assert_eq!(bytes.len() % 8, 0);
        // Path field: code 1, signature "o", length 21.
        assert_eq!(&bytes[16..20], b"\x01\x01o\x00");
        assert_eq!(u32::from_le_bytes(bytes[20..24].try_into().unwrap()), 21);
    }

    #[test]
    fn big_endian_messages_decode() {
        // Method return, serial 2, reply serial 1, body "s" = "hi".
        let mut m: Vec<u8> = vec![b'B', 2, 0, 1];
        m.extend_from_slice(&7u32.to_be_bytes()); // body length
        m.extend_from_slice(&2u32.to_be_bytes()); // serial
        let mut fields = Vec::new();
        fields.extend_from_slice(&[5, 1, b'u', 0]);
        fields.extend_from_slice(&1u32.to_be_bytes());
        fields.extend_from_slice(&[8, 1, b'g', 0, 1, b's', 0]);
        m.extend_from_slice(&(fields.len() as u32).to_be_bytes());
        m.extend_from_slice(&fields);
        while !m.len().is_multiple_of(8) {
            m.push(0);
        }
        m.extend_from_slice(&2u32.to_be_bytes());
        m.extend_from_slice(b"hi\0");
        let (msg, _) = decode(&m).unwrap();
        assert_eq!(msg.reply_serial, Some(1));
        assert_eq!(msg.body, vec![Value::str("hi")]);
    }

    #[test]
    fn garbage_is_rejected_without_panic() {
        let good = Message::call(
            "a.b",
            "/a",
            "a.b",
            "M",
            vec![Value::dict([("k", Value::U32(1))])],
        )
        .encode(3)
        .unwrap();
        for cut in 0..good.len() {
            let _ = decode(&good[..cut]);
        }
        let mut seed = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut bytes = good.clone();
            for _ in 0..4 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = (seed as usize >> 8) % bytes.len();
                bytes[i] = (seed >> 24) as u8;
            }
            let _ = decode(&bytes);
        }
        assert!(split_type(b"a").is_err());
        assert!(split_type(b"(ii").is_err());
        assert!(split_type(b"{s").is_err());
    }

    #[test]
    fn deep_nesting_is_refused() {
        let sig = "a".repeat(70) + "y";
        let mut bytes = Vec::new();
        for _ in 0..70 {
            bytes.extend_from_slice(&0u32.to_le_bytes());
        }
        let mut r = Reader {
            buf: &bytes,
            pos: 0,
            big: false,
            depth: 0,
        };
        // An empty outer array is fine; nesting limit applies to actual nested values.
        assert!(r.read_one(sig.as_bytes()).is_ok());
        let mut nested = vec![];
        for _ in 0..80 {
            nested.extend_from_slice(&[1, b'v', 0]);
        }
        let mut r = Reader {
            buf: &nested,
            pos: 0,
            big: false,
            depth: 0,
        };
        assert!(r.read_one(b"v").is_err());
    }

    #[test]
    fn addresses_unescape() {
        assert_eq!(unescape("/tmp/a%20b"), "/tmp/a b");
        assert_eq!(unescape("%"), "%");
        assert_eq!(unescape("x%2"), "x%2");
    }
}
