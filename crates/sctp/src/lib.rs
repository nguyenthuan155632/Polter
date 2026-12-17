//! Sans-IO SCTP-over-DTLS association (RFC 4960/9260, PR-SCTP RFC 3758) and the WebRTC
//! data-channel layer (RFC 8831/8832): reliable ordered delivery, fragmented messages up to
//! 256 KiB, CRC-32C, SACK, fast retransmit and the T3 retransmission timer.
//!
//! Packets go out through [`SctpCallbacks::send`] (to be wrapped in DTLS application data by the
//! caller); packets received from DTLS are passed to [`Sctp::feed_packet`]. Time is always an
//! argument in milliseconds.
#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

mod assoc;
mod crc32c;
mod data;

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub use assoc::Sctp;
pub use crc32c::crc32c;

/// Largest user message accepted for sending or reassembled on receive (256 KiB).
pub const SCTP_MAX_MSG_SIZE: usize = 262_144;

/// Chunk types.
pub mod chunk {
    /// DATA.
    pub const DATA: u8 = 0;
    /// INIT.
    pub const INIT: u8 = 1;
    /// INIT ACK.
    pub const INIT_ACK: u8 = 2;
    /// SACK.
    pub const SACK: u8 = 3;
    /// HEARTBEAT.
    pub const HEARTBEAT: u8 = 4;
    /// HEARTBEAT ACK.
    pub const HEARTBEAT_ACK: u8 = 5;
    /// ABORT.
    pub const ABORT: u8 = 6;
    /// SHUTDOWN.
    pub const SHUTDOWN: u8 = 7;
    /// SHUTDOWN ACK.
    pub const SHUTDOWN_ACK: u8 = 8;
    /// COOKIE ECHO.
    pub const COOKIE_ECHO: u8 = 10;
    /// COOKIE ACK.
    pub const COOKIE_ACK: u8 = 11;
    /// SHUTDOWN COMPLETE.
    pub const SHUTDOWN_COMPLETE: u8 = 14;
    /// FORWARD TSN (RFC 3758).
    pub const FORWARD_TSN: u8 = 192;
}

/// DATA chunk flags.
pub mod flag {
    /// Ending fragment.
    pub const END: u8 = 0x01;
    /// Beginning fragment.
    pub const BEGIN: u8 = 0x02;
    /// Unordered delivery.
    pub const UNORDERED: u8 = 0x04;
}

/// Payload protocol identifiers used by data channels.
pub mod ppid {
    /// DCEP control messages.
    pub const DCEP: u32 = 50;
    /// A UTF-8 string message.
    pub const STRING: u32 = 51;
    /// A binary message.
    pub const BINARY: u32 = 53;
    /// An empty string message.
    pub const STRING_EMPTY: u32 = 56;
    /// An empty binary message.
    pub const BINARY_EMPTY: u32 = 57;
}

/// DCEP message types.
pub mod dcep {
    /// DATA_CHANNEL_ACK message type.
    pub const ACK: u8 = 0x02;
    /// DATA_CHANNEL_OPEN message type.
    pub const OPEN: u8 = 0x03;
}

/// Magic value at the start of a state cookie.
pub const COOKIE_MARK: u32 = 0x5452_4331;
/// Size in bytes of the state cookie sent in INIT ACK.
pub const COOKIE_BYTES: usize = 48;
/// INIT / INIT ACK parameter types.
pub mod param {
    /// State cookie (INIT ACK).
    pub const STATE_COOKIE: u16 = 0x0007;
    /// Forward-TSN-Supported.
    pub const FORWARD_TSN_SUPPORTED: u16 = 0xC000;
}

/// Largest user payload carried in one DATA chunk.
pub const CHUNK_PAYLOAD_LIMIT: usize = 1024;
/// Number of slots in the outbound in-flight chunk ring.
pub const SEND_QUEUE_SLOTS: u32 = 512;
/// Number of slots in the inbound out-of-order buffer.
pub const REORDER_SLOTS: u32 = 128;
/// Number of messages the user send queue can hold.
pub const PENDING_MESSAGE_LIMIT: u32 = 32;
/// Bytes the user send queue can hold.
pub const PENDING_BYTES_LIMIT: u32 = 524_288;
/// Number of streams advertised and tracked.
pub const STREAM_LIMIT: u16 = 64;
/// Advertised receive window and initial peer window.
pub const DEFAULT_RECEIVE_WINDOW: u32 = 262_144;

/// Errors returned by the association; [`SctpError::code`] gives the numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SctpError {
    /// Packet shorter than 16 bytes (code -1).
    InvalidArgument,
    /// CRC-32C mismatch (code -2).
    BadChecksum,
    /// Chunk length below 4 or past the end of the packet (code -3).
    MalformedChunk,
    /// Chunk refused: wrong verification tag, bad INIT or bad cookie (code -4).
    Rejected,
    /// Message larger than [`SCTP_MAX_MSG_SIZE`] (code -1).
    MessageTooLarge,
    /// Association not established (code -1).
    NotEstablished,
    /// No data channel is open yet (code -2).
    NotOpen,
    /// Outbound chunk ring temporarily full (code -2).
    RingFull,
    /// User send queue full (code -3).
    QueueFull,
    /// Random source failed while creating the association.
    RandomFailed,
}

impl SctpError {
    /// Numeric code of this error.
    pub fn code(self) -> i32 {
        match self {
            SctpError::InvalidArgument
            | SctpError::MessageTooLarge
            | SctpError::NotEstablished
            | SctpError::RandomFailed => -1,
            SctpError::BadChecksum | SctpError::NotOpen | SctpError::RingFull => -2,
            SctpError::MalformedChunk | SctpError::QueueFull => -3,
            SctpError::Rejected => -4,
        }
    }
}

impl fmt::Display for SctpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            SctpError::InvalidArgument => "packet too short",
            SctpError::BadChecksum => "bad CRC-32C",
            SctpError::MalformedChunk => "malformed chunk",
            SctpError::Rejected => "chunk rejected",
            SctpError::MessageTooLarge => "message too large",
            SctpError::NotEstablished => "association not established",
            SctpError::NotOpen => "data channel not open",
            SctpError::RingFull => "chunk ring full",
            SctpError::QueueFull => "send queue full",
            SctpError::RandomFailed => "random source failed",
        };
        f.write_str(s)
    }
}

impl std::error::Error for SctpError {}

/// Association configuration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SctpConfig {
    /// Local SCTP port; 0 means 5000.
    pub near_port: u16,
    /// Remote SCTP port; 0 means 5000.
    pub far_port: u16,
    /// True for the active initiator (DTLS client), false for the passive side.
    pub is_initiator: bool,
}

/// Caller-provided sink for outgoing packets and inbound data-channel events.
pub trait SctpCallbacks {
    /// Sends one SCTP packet; returns bytes sent (> 0), 0 for "try again later", < 0 on error.
    fn send(&mut self, packet: &[u8]) -> i32;
    /// A DATA_CHANNEL_OPEN arrived on `stream_no`; `label` stops at the first NUL, at most 127 bytes.
    fn on_channel_open(&mut self, _stream_id: u16, _label: &[u8]) {}
    /// A complete user message arrived (PPID 51/53 with data, 56/57 with empty data).
    fn on_channel_message(&mut self, _stream_id: u16, _ppid: u32, _data: &[u8]) {}
}

#[derive(Debug, Clone, Copy, Default)]
struct TxMsgDesc {
    bytes_at: u32,
    len: u32,
    ppid: u32,
    stream_no: u16,
}

struct TxMsgQueue {
    msgs: [TxMsgDesc; PENDING_MESSAGE_LIMIT as usize],
    msg_head: u32,
    msg_tail: u32,
    buf_head: u32,
    buf_tail: u32,
    buf: Vec<u8>,
}

/// State shared between the I/O side and other threads: flags and the user text queue.
pub struct SctpShared {
    established: AtomicBool,
    channel_ready: AtomicBool,
    dc_stream_id: AtomicU16,
    tx_msg: Mutex<TxMsgQueue>,
}

impl SctpShared {
    fn new() -> Self {
        SctpShared {
            established: AtomicBool::new(false),
            channel_ready: AtomicBool::new(false),
            dc_stream_id: AtomicU16::new(0),
            tx_msg: Mutex::new(TxMsgQueue {
                msgs: [TxMsgDesc::default(); PENDING_MESSAGE_LIMIT as usize],
                msg_head: 0,
                msg_tail: 0,
                buf_head: 0,
                buf_tail: 0,
                buf: vec![0u8; PENDING_BYTES_LIMIT as usize],
            }),
        }
    }

    fn lock_queue(&self) -> MutexGuard<'_, TxMsgQueue> {
        self.tx_msg.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Thread-safe enqueue of a UTF-8 string message on the open channel; drained by tick.
    pub fn enqueue_text(&self, utf8: &[u8]) -> Result<(), SctpError> {
        let len = utf8.len();
        if len > SCTP_MAX_MSG_SIZE {
            return Err(SctpError::MessageTooLarge);
        }
        if !self.channel_ready.load(Ordering::Acquire) {
            return Err(SctpError::NotOpen);
        }
        let sid = self.dc_stream_id.load(Ordering::Acquire);

        let mut q = self.lock_queue();
        let messages_held = q.msg_head.wrapping_sub(q.msg_tail);
        let bytes_held = q.buf_head.wrapping_sub(q.buf_tail);
        if messages_held >= PENDING_MESSAGE_LIMIT
            || bytes_held.wrapping_add(len as u32) > PENDING_BYTES_LIMIT
        {
            return Err(SctpError::QueueFull);
        }

        let bpos = q.buf_head % PENDING_BYTES_LIMIT;
        if len > 0 {
            let b = bpos as usize;
            let first = (PENDING_BYTES_LIMIT - bpos) as usize;
            if first >= len {
                q.buf[b..b + len].copy_from_slice(utf8);
            } else {
                q.buf[b..b + first].copy_from_slice(&utf8[..first]);
                q.buf[..len - first].copy_from_slice(&utf8[first..]);
            }
            q.buf_head = q.buf_head.wrapping_add(len as u32);
        }

        let slot = (q.msg_head % PENDING_MESSAGE_LIMIT) as usize;
        q.msgs[slot] = TxMsgDesc {
            bytes_at: bpos,
            len: len as u32,
            ppid: if len == 0 {
                ppid::STRING_EMPTY
            } else {
                ppid::STRING
            },
            stream_no: sid,
        };
        q.msg_head = q.msg_head.wrapping_add(1);
        Ok(())
    }

    /// True once the four-way handshake completed and until SHUTDOWN/ABORT.
    pub fn is_established(&self) -> bool {
        self.established.load(Ordering::Acquire)
    }

    /// True once a data channel other than "mouse" (or any DCEP ACK) was seen.
    pub fn is_dc_open(&self) -> bool {
        self.channel_ready.load(Ordering::Acquire)
    }
}

#[inline]
fn be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

#[inline]
fn be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn rd_le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn put_be16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn put_be32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn wr_le32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_le_bytes());
}

/// Serial-number `a < b` for 32-bit TSNs (RFC 1982).
#[inline]
fn tsn_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Serial-number `a <= b` for 32-bit TSNs (RFC 1982).
#[inline]
fn tsn_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

/// Serial-number `a > b` for 32-bit TSNs (RFC 1982).
#[inline]
fn tsn_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}
