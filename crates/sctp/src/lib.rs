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

/// Chunk type DATA.
pub const SCTP_CHUNK_DATA: u8 = 0;
/// Chunk type INIT.
pub const SCTP_CHUNK_INIT: u8 = 1;
/// Chunk type INIT ACK.
pub const SCTP_CHUNK_INIT_ACK: u8 = 2;
/// Chunk type SACK.
pub const SCTP_CHUNK_SACK: u8 = 3;
/// Chunk type HEARTBEAT.
pub const SCTP_CHUNK_HEARTBEAT: u8 = 4;
/// Chunk type HEARTBEAT ACK.
pub const SCTP_CHUNK_HEARTBEAT_ACK: u8 = 5;
/// Chunk type ABORT.
pub const SCTP_CHUNK_ABORT: u8 = 6;
/// Chunk type SHUTDOWN.
pub const SCTP_CHUNK_SHUTDOWN: u8 = 7;
/// Chunk type SHUTDOWN ACK.
pub const SCTP_CHUNK_SHUTDOWN_ACK: u8 = 8;
/// Chunk type COOKIE ECHO.
pub const SCTP_CHUNK_COOKIE_ECHO: u8 = 10;
/// Chunk type COOKIE ACK.
pub const SCTP_CHUNK_COOKIE_ACK: u8 = 11;
/// Chunk type SHUTDOWN COMPLETE.
pub const SCTP_CHUNK_SHUTDOWN_COMPLETE: u8 = 14;
/// Chunk type FORWARD TSN (RFC 3758).
pub const SCTP_CHUNK_FORWARD_TSN: u8 = 192;

/// DATA chunk flag: ending fragment.
pub const SCTP_DATA_FLAG_E: u8 = 0x01;
/// DATA chunk flag: beginning fragment.
pub const SCTP_DATA_FLAG_B: u8 = 0x02;
/// DATA chunk flag: unordered delivery.
pub const SCTP_DATA_FLAG_U: u8 = 0x04;

/// PPID of DCEP control messages.
pub const SCTP_PPID_DCEP: u32 = 50;
/// PPID of a UTF-8 string message.
pub const SCTP_PPID_STRING: u32 = 51;
/// PPID of a binary message.
pub const SCTP_PPID_BINARY: u32 = 53;
/// PPID of an empty string message.
pub const SCTP_PPID_STRING_EMPTY: u32 = 56;
/// PPID of an empty binary message.
pub const SCTP_PPID_BINARY_EMPTY: u32 = 57;

/// DCEP DATA_CHANNEL_ACK message type.
pub const DCEP_TYPE_ACK: u8 = 0x02;
/// DCEP DATA_CHANNEL_OPEN message type.
pub const DCEP_TYPE_OPEN: u8 = 0x03;

/// Magic value at the start of a state cookie.
pub const SCTP_COOKIE_MAGIC: u32 = 0x5452_4331;
/// Size in bytes of the state cookie sent in INIT ACK.
pub const SCTP_COOKIE_SIZE: usize = 48;
/// INIT ACK parameter type of the state cookie.
pub const SCTP_PARAM_STATE_COOKIE: u16 = 0x0007;
/// INIT / INIT ACK parameter type of Forward-TSN-Supported.
pub const SCTP_PARAM_FORWARD_TSN_SUPPORTED: u16 = 0xC000;

/// Largest user payload carried in one DATA chunk.
pub const SCTP_MAX_CHUNK_PAYLOAD: usize = 1024;
/// Number of slots in the outbound in-flight chunk ring.
pub const SCTP_TX_WINDOW: u32 = 512;
/// Number of slots in the inbound out-of-order buffer.
pub const SCTP_RX_OOO_SLOTS: u32 = 128;
/// Number of messages the user send queue can hold.
pub const SCTP_TX_MSG_RING_CAP: u32 = 32;
/// Bytes the user send queue can hold.
pub const SCTP_TX_MSG_BUF_CAP: u32 = 524_288;
/// Number of streams advertised and tracked.
pub const SCTP_MAX_STREAMS: u16 = 64;
/// Advertised receive window and initial peer window.
pub const SCTP_DEFAULT_RWND: u32 = 262_144;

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
    pub local_port: u16,
    /// Remote SCTP port; 0 means 5000.
    pub remote_port: u16,
    /// True for the active initiator (DTLS client), false for the passive side.
    pub is_client: bool,
}

/// Caller-provided sink for outgoing packets and inbound data-channel events.
pub trait SctpCallbacks {
    /// Sends one SCTP packet; returns bytes sent (> 0), 0 for "try again later", < 0 on error.
    fn send(&mut self, packet: &[u8]) -> i32;
    /// A DATA_CHANNEL_OPEN arrived on `stream_id`; `label` stops at the first NUL, at most 127 bytes.
    fn on_dc_open(&mut self, _stream_id: u16, _label: &[u8]) {}
    /// A complete user message arrived (PPID 51/53 with data, 56/57 with empty data).
    fn on_dc_message(&mut self, _stream_id: u16, _ppid: u32, _data: &[u8]) {}
}

#[derive(Debug, Clone, Copy, Default)]
struct TxMsgDesc {
    buf_offset: u32,
    len: u32,
    ppid: u32,
    stream_id: u16,
}

struct TxMsgQueue {
    msgs: [TxMsgDesc; SCTP_TX_MSG_RING_CAP as usize],
    msg_head: u32,
    msg_tail: u32,
    buf_head: u32,
    buf_tail: u32,
    buf: Vec<u8>,
}

/// State shared between the I/O side and other threads: flags and the user text queue.
pub struct SctpShared {
    established: AtomicBool,
    dc_open: AtomicBool,
    dc_stream_id: AtomicU16,
    tx_msg: Mutex<TxMsgQueue>,
}

impl SctpShared {
    fn new() -> Self {
        SctpShared {
            established: AtomicBool::new(false),
            dc_open: AtomicBool::new(false),
            dc_stream_id: AtomicU16::new(0),
            tx_msg: Mutex::new(TxMsgQueue {
                msgs: [TxMsgDesc::default(); SCTP_TX_MSG_RING_CAP as usize],
                msg_head: 0,
                msg_tail: 0,
                buf_head: 0,
                buf_tail: 0,
                buf: vec![0u8; SCTP_TX_MSG_BUF_CAP as usize],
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
        if !self.dc_open.load(Ordering::Acquire) {
            return Err(SctpError::NotOpen);
        }
        let sid = self.dc_stream_id.load(Ordering::Acquire);

        let mut q = self.lock_queue();
        let msg_used = q.msg_head.wrapping_sub(q.msg_tail);
        let buf_used = q.buf_head.wrapping_sub(q.buf_tail);
        if msg_used >= SCTP_TX_MSG_RING_CAP
            || buf_used.wrapping_add(len as u32) > SCTP_TX_MSG_BUF_CAP
        {
            return Err(SctpError::QueueFull);
        }

        let bpos = q.buf_head % SCTP_TX_MSG_BUF_CAP;
        if len > 0 {
            let b = bpos as usize;
            let first = (SCTP_TX_MSG_BUF_CAP - bpos) as usize;
            if first >= len {
                q.buf[b..b + len].copy_from_slice(utf8);
            } else {
                q.buf[b..b + first].copy_from_slice(&utf8[..first]);
                q.buf[..len - first].copy_from_slice(&utf8[first..]);
            }
            q.buf_head = q.buf_head.wrapping_add(len as u32);
        }

        let slot = (q.msg_head % SCTP_TX_MSG_RING_CAP) as usize;
        q.msgs[slot] = TxMsgDesc {
            buf_offset: bpos,
            len: len as u32,
            ppid: if len == 0 {
                SCTP_PPID_STRING_EMPTY
            } else {
                SCTP_PPID_STRING
            },
            stream_id: sid,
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
        self.dc_open.load(Ordering::Acquire)
    }
}

#[inline]
fn rd_be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

#[inline]
fn rd_be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn rd_le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn wr_be16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn wr_be32(p: &mut [u8], v: u32) {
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
