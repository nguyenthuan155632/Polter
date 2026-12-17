//! Association state, framing, handshake, packet input and timers.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::crc32c::packet_checksum;
use crate::*;

pub(crate) const SEND_QUEUE_MASK: u32 = SEND_QUEUE_SLOTS - 1;
pub(crate) const REORDER_MASK: u32 = REORDER_SLOTS - 1;
pub(crate) const RX_OOO_DATA_CAP: usize = 1200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SctpState {
    Closed,
    CookieWait,
    CookieEchoed,
    Established,
}

#[derive(Clone)]
pub(crate) struct TxChunk {
    pub(crate) tsn: u32,
    pub(crate) ppid: u32,
    pub(crate) stream_no: u16,
    pub(crate) stream_seqno: u16,
    pub(crate) len: u16,
    pub(crate) flags: u8,
    pub(crate) sent: bool,
    pub(crate) sacked: u8,
    pub(crate) miss_reports: u8,
    pub(crate) send_millis: u64,
    pub(crate) data: [u8; CHUNK_PAYLOAD_LIMIT],
}

impl Default for TxChunk {
    fn default() -> Self {
        TxChunk {
            tsn: 0,
            ppid: 0,
            stream_no: 0,
            stream_seqno: 0,
            len: 0,
            flags: 0,
            sent: false,
            sacked: 0,
            miss_reports: 0,
            send_millis: 0,
            data: [0u8; CHUNK_PAYLOAD_LIMIT],
        }
    }
}

#[derive(Clone)]
pub(crate) struct ReorderSlot {
    pub(crate) valid: bool,
    pub(crate) delivered: bool,
    pub(crate) flags: u8,
    pub(crate) stream_no: u16,
    pub(crate) stream_seqno: u16,
    pub(crate) len: u16,
    pub(crate) tsn: u32,
    pub(crate) ppid: u32,
    pub(crate) data: [u8; RX_OOO_DATA_CAP],
}

impl Default for ReorderSlot {
    fn default() -> Self {
        ReorderSlot {
            valid: false,
            delivered: false,
            flags: 0,
            stream_no: 0,
            stream_seqno: 0,
            len: 0,
            tsn: 0,
            ppid: 0,
            data: [0u8; RX_OOO_DATA_CAP],
        }
    }
}

/// One SCTP association over DTLS with its data-channel state.
pub struct Sctp {
    pub(crate) cfg: SctpConfig,
    pub(crate) state: SctpState,

    pub(crate) near_tag: u32,
    pub(crate) far_tag: u32,
    pub(crate) near_init_tsn: u32,
    pub(crate) upcoming_tsn: u32,
    pub(crate) far_cumulative_tsn: u32,
    pub(crate) has_far_tsn: bool,

    pub(crate) far_advertised_window: u32,
    pub(crate) cwnd: u32,
    pub(crate) ssthresh: u32,
    pub(crate) bytes_in_flight: u32,

    pub(crate) cookie_key: [u8; 32],
    pub(crate) far_cookie: [u8; 512],
    pub(crate) far_cookie_len: usize,

    pub(crate) t1_expire_millis: u64,
    pub(crate) t1_armed: bool,
    pub(crate) t3_expire_millis: u64,
    pub(crate) t3_armed: bool,
    pub(crate) rto_millis: u64,
    pub(crate) sack_expire_millis: u64,
    pub(crate) sack_due: bool,
    pub(crate) inbound_unacked_packets: u32,
    pub(crate) duplicates: [u32; 8],
    pub(crate) duplicates_len: usize,

    pub(crate) out_stream_seqno: [u16; STREAM_LIMIT as usize],
    pub(crate) in_stream_seqno: [u16; STREAM_LIMIT as usize],

    pub(crate) shared: Arc<SctpShared>,

    pub(crate) outbound_chunks: Vec<TxChunk>,
    pub(crate) outbound_tail: u32,
    pub(crate) outbound_next_send: u32,
    pub(crate) outbound_head: u32,

    pub(crate) reorder: Vec<ReorderSlot>,
    pub(crate) inbound_msg_in_progress: bool,
    pub(crate) inbound_msg_stream_id: u16,
    pub(crate) inbound_msg_stream_seqno: u16,
    pub(crate) inbound_msg_ppid: u32,
    pub(crate) inbound_msg_len: usize,
    pub(crate) inbound_msg_buffer: Vec<u8>,
}

/// First 16 bytes of HMAC-SHA256(secret, body); false if the MAC cannot be computed.
fn compute_cookie_mac(secret: &[u8; 32], body: &[u8], out_mac: &mut [u8; 16]) -> bool {
    let mut mac = match <Hmac<Sha256> as KeyInit>::new_from_slice(secret) {
        Ok(m) => m,
        Err(_) => return false,
    };
    mac.update(&body[..32]);
    let mut digest: [u8; 32] = mac.finalize().into_bytes().into();
    out_mac.copy_from_slice(&digest[..16]);
    zeroize(&mut digest);
    true
}

fn zeroize(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    std::hint::black_box(buf);
}

impl Sctp {
    /// Creates an association, drawing the verification tag, initial TSN and cookie secret
    /// (4, 4 and 32 bytes, in that order) from `fill_random`, which returns false on failure.
    pub fn create(
        cfg: &SctpConfig,
        fill_random: &mut dyn FnMut(&mut [u8]) -> bool,
    ) -> Result<Sctp, SctpError> {
        let mut vtag = [0u8; 4];
        let mut tsn = [0u8; 4];
        let mut secret = [0u8; 32];
        if !fill_random(&mut vtag) || !fill_random(&mut tsn) || !fill_random(&mut secret) {
            zeroize(&mut secret);
            return Err(SctpError::RandomFailed);
        }
        let s = Self::create_with_values(
            cfg,
            u32::from_ne_bytes(vtag),
            u32::from_ne_bytes(tsn),
            secret,
        );
        zeroize(&mut secret);
        Ok(s)
    }

    /// Creates an association with explicit initial values (a zero tag becomes 0x54524301).
    pub fn create_with_values(
        cfg: &SctpConfig,
        near_tag: u32,
        near_init_tsn: u32,
        cookie_key: [u8; 32],
    ) -> Sctp {
        let mut cfg = *cfg;
        if cfg.near_port == 0 {
            cfg.near_port = 5000;
        }
        if cfg.far_port == 0 {
            cfg.far_port = 5000;
        }
        Sctp {
            cfg,
            state: SctpState::Closed,
            near_tag: if near_tag == 0 { 0x5452_4301 } else { near_tag },
            far_tag: 0,
            near_init_tsn,
            upcoming_tsn: near_init_tsn,
            far_cumulative_tsn: 0,
            has_far_tsn: false,
            far_advertised_window: DEFAULT_RECEIVE_WINDOW,
            cwnd: 65536,
            ssthresh: DEFAULT_RECEIVE_WINDOW,
            bytes_in_flight: 0,
            cookie_key,
            far_cookie: [0u8; 512],
            far_cookie_len: 0,
            t1_expire_millis: 0,
            t1_armed: false,
            t3_expire_millis: 0,
            t3_armed: false,
            rto_millis: 200,
            sack_expire_millis: 0,
            sack_due: false,
            inbound_unacked_packets: 0,
            duplicates: [0u32; 8],
            duplicates_len: 0,
            out_stream_seqno: [0u16; STREAM_LIMIT as usize],
            in_stream_seqno: [0u16; STREAM_LIMIT as usize],
            shared: Arc::new(SctpShared::new()),
            outbound_chunks: vec![TxChunk::default(); SEND_QUEUE_SLOTS as usize],
            outbound_tail: 0,
            outbound_next_send: 0,
            outbound_head: 0,
            reorder: vec![ReorderSlot::default(); REORDER_SLOTS as usize],
            inbound_msg_in_progress: false,
            inbound_msg_stream_id: 0,
            inbound_msg_stream_seqno: 0,
            inbound_msg_ppid: 0,
            inbound_msg_len: 0,
            inbound_msg_buffer: vec![0u8; SCTP_MAX_MSG_SIZE],
        }
    }

    /// Handle to the thread-safe part (text queue and state flags) for other threads.
    pub fn shared(&self) -> Arc<SctpShared> {
        Arc::clone(&self.shared)
    }

    /// Frames `chunks` in a common header with `vtag` and CRC-32C and sends it; returns the
    /// sink's result, or -1 if the packet would exceed 1400 bytes.
    pub(crate) fn send_raw_packet(
        &self,
        cb: &mut dyn SctpCallbacks,
        vtag: u32,
        chunks: &[u8],
    ) -> i32 {
        if 12 + chunks.len() > 1400 {
            return -1;
        }
        let mut pkt = [0u8; 1400];
        put_be16(&mut pkt[0..], self.cfg.near_port);
        put_be16(&mut pkt[2..], self.cfg.far_port);
        put_be32(&mut pkt[4..], vtag);
        wr_le32(&mut pkt[8..], 0);
        pkt[12..12 + chunks.len()].copy_from_slice(chunks);
        let whole_len = 12 + chunks.len();
        let crc = packet_checksum(&pkt[..whole_len]);
        wr_le32(&mut pkt[8..], crc);
        cb.send(&pkt[..whole_len])
    }

    fn send_init(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        let mut chunk = [0u8; 24];
        chunk[0] = chunk::INIT;
        chunk[1] = 0;
        put_be16(&mut chunk[2..], 24);
        put_be32(&mut chunk[4..], self.near_tag);
        put_be32(&mut chunk[8..], DEFAULT_RECEIVE_WINDOW);
        put_be16(&mut chunk[12..], STREAM_LIMIT);
        put_be16(&mut chunk[14..], STREAM_LIMIT);
        put_be32(&mut chunk[16..], self.near_init_tsn);
        // RFC 3758 3.3.1: Forward-TSN-Supported parameter (type 0xC000, length 4).
        put_be16(&mut chunk[20..], param::FORWARD_TSN_SUPPORTED);
        put_be16(&mut chunk[22..], 4);

        let _ = self.send_raw_packet(cb, 0, &chunk);
        self.t1_armed = true;
        self.t1_expire_millis = now_millis.wrapping_add(self.rto_millis);
    }

    fn send_init_ack(
        &mut self,
        far_tag: u32,
        far_init_tsn: u32,
        far_window: u32,
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let mut cookie = [0u8; COOKIE_BYTES];
        put_be32(&mut cookie[0..], COOKIE_MARK);
        put_be32(&mut cookie[4..], self.near_tag);
        put_be32(&mut cookie[8..], far_tag);
        put_be32(&mut cookie[12..], self.near_init_tsn);
        put_be32(&mut cookie[16..], far_init_tsn);
        put_be32(&mut cookie[20..], far_window);
        put_be32(&mut cookie[24..], (now_millis >> 32) as u32);
        put_be32(&mut cookie[28..], (now_millis & 0xFFFF_FFFF) as u32);
        let mut mac = [0u8; 16];
        if !compute_cookie_mac(&self.cookie_key, &cookie, &mut mac) {
            return; // fail closed: drop INIT if the MAC fails
        }
        cookie[32..48].copy_from_slice(&mac);

        const LEN: usize = 20 + 4 + COOKIE_BYTES + 4;
        let mut chunk = [0u8; LEN];
        chunk[0] = chunk::INIT_ACK;
        chunk[1] = 0;
        put_be16(&mut chunk[2..], LEN as u16);
        put_be32(&mut chunk[4..], self.near_tag);
        put_be32(&mut chunk[8..], DEFAULT_RECEIVE_WINDOW);
        put_be16(&mut chunk[12..], STREAM_LIMIT);
        put_be16(&mut chunk[14..], STREAM_LIMIT);
        put_be32(&mut chunk[16..], self.near_init_tsn);
        // State Cookie parameter (TLV).
        put_be16(&mut chunk[20..], param::STATE_COOKIE);
        put_be16(&mut chunk[22..], (4 + COOKIE_BYTES) as u16);
        chunk[24..24 + COOKIE_BYTES].copy_from_slice(&cookie);
        // RFC 3758 3.3.1: Forward-TSN-Supported parameter (type 0xC000, length 4).
        put_be16(
            &mut chunk[24 + COOKIE_BYTES..],
            param::FORWARD_TSN_SUPPORTED,
        );
        put_be16(&mut chunk[26 + COOKIE_BYTES..], 4);

        let _ = self.send_raw_packet(cb, far_tag, &chunk);
    }

    fn send_cookie_echo(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if self.far_cookie_len == 0 || self.far_cookie_len > self.far_cookie.len() {
            return;
        }
        let mut chunk = [0u8; 4 + 512 + 4];
        let clen = 4 + self.far_cookie_len;
        let padded = (clen + 3) & !3;
        chunk[0] = chunk::COOKIE_ECHO;
        chunk[1] = 0;
        put_be16(&mut chunk[2..], clen as u16);
        chunk[4..clen].copy_from_slice(&self.far_cookie[..self.far_cookie_len]);

        let _ = self.send_raw_packet(cb, self.far_tag, &chunk[..padded]);
        self.t1_armed = true;
        self.t1_expire_millis = now_millis.wrapping_add(self.rto_millis);
    }

    fn send_cookie_ack(&mut self, cb: &mut dyn SctpCallbacks) {
        let mut chunk = [0u8; 4];
        chunk[0] = chunk::COOKIE_ACK;
        chunk[1] = 0;
        put_be16(&mut chunk[2..], 4);
        let _ = self.send_raw_packet(cb, self.far_tag, &chunk);
    }

    fn set_closed(&mut self) {
        self.state = SctpState::Closed;
        self.shared.established.store(false, Ordering::Release);
        self.shared.channel_ready.store(false, Ordering::Release);
    }

    /// Starts the handshake: a client in the closed state sends INIT.
    pub fn start(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if self.cfg.is_initiator && self.state == SctpState::Closed {
            self.state = SctpState::CookieWait;
            self.send_init(now_millis, cb);
        }
    }

    /// Processes one SCTP packet received from DTLS.
    pub fn feed_packet(
        &mut self,
        pkt: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        let len = pkt.len();
        if len < 16 {
            return Err(SctpError::InvalidArgument);
        }

        let inbound_tag = be32(&pkt[4..]);
        let inbound_crc = rd_le32(&pkt[8..]);
        let computed_crc = packet_checksum(pkt);
        if inbound_crc != computed_crc {
            return Err(SctpError::BadChecksum);
        }

        let mut off = 12usize;
        while off + 4 <= len {
            let ctype = pkt[off];
            let cflags = pkt[off + 1];
            let clen = be16(&pkt[off + 2..]) as usize;
            if clen < 4 || off + clen > len {
                return Err(SctpError::MalformedChunk);
            }
            let body = &pkt[off + 4..off + clen];
            let chunk_body_len = body.len();

            match ctype {
                chunk::INIT => {
                    if inbound_tag != 0 || chunk_body_len < 16 {
                        return Err(SctpError::Rejected);
                    }
                    let far_tag = be32(&body[0..]);
                    let far_window = be32(&body[4..]);
                    let far_init_tsn = be32(&body[12..]);
                    if far_tag == 0 {
                        return Err(SctpError::Rejected);
                    }
                    self.send_init_ack(far_tag, far_init_tsn, far_window, now_millis, cb);
                }
                chunk::INIT_ACK => {
                    if inbound_tag != self.near_tag || chunk_body_len < 16 {
                        return Err(SctpError::Rejected);
                    }
                    if self.state == SctpState::CookieWait {
                        let far_tag = be32(&body[0..]);
                        let far_window = be32(&body[4..]);
                        let far_init_tsn = be32(&body[12..]);
                        if far_tag == 0 {
                            return Err(SctpError::Rejected);
                        }
                        // Find the State Cookie TLV (0x0007).
                        let mut poff = 16usize;
                        let mut cookie: Option<&[u8]> = None;
                        while poff + 4 <= chunk_body_len {
                            let ptype = be16(&body[poff..]);
                            let plen = be16(&body[poff + 2..]) as usize;
                            if plen < 4 || poff + plen > chunk_body_len {
                                break;
                            }
                            if ptype == param::STATE_COOKIE {
                                cookie = Some(&body[poff + 4..poff + plen]);
                                break;
                            }
                            let step = (plen + 3) & !3;
                            if step > chunk_body_len - poff {
                                break;
                            }
                            poff += step;
                        }
                        if let Some(c) = cookie {
                            if !c.is_empty() && c.len() <= self.far_cookie.len() {
                                self.far_tag = far_tag;
                                self.far_advertised_window = if far_window > 0 {
                                    far_window
                                } else {
                                    DEFAULT_RECEIVE_WINDOW
                                };
                                self.far_cumulative_tsn = far_init_tsn.wrapping_sub(1);
                                self.has_far_tsn = true;
                                self.far_cookie[..c.len()].copy_from_slice(c);
                                self.far_cookie_len = c.len();
                                self.state = SctpState::CookieEchoed;
                                self.send_cookie_echo(now_millis, cb);
                            }
                        }
                    }
                }
                chunk::COOKIE_ECHO => {
                    if inbound_tag != self.near_tag || chunk_body_len != COOKIE_BYTES {
                        return Err(SctpError::Rejected);
                    }
                    if be32(&body[0..]) != COOKIE_MARK || be32(&body[4..]) != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    let mut computed_mac = [0u8; 16];
                    if !compute_cookie_mac(&self.cookie_key, body, &mut computed_mac) {
                        return Err(SctpError::Rejected); // fail closed
                    }
                    let mut diff = 0u8;
                    for i in 0..16 {
                        diff |= computed_mac[i] ^ body[32 + i];
                    }
                    if diff != 0 {
                        return Err(SctpError::Rejected);
                    }
                    let cookie_stamp =
                        ((be32(&body[24..]) as u64) << 32) | be32(&body[28..]) as u64;
                    if now_millis < cookie_stamp || (now_millis - cookie_stamp) > 60_000 {
                        return Err(SctpError::Rejected);
                    }
                    if self.state != SctpState::Established {
                        self.far_tag = be32(&body[8..]);
                        self.far_cumulative_tsn = be32(&body[16..]).wrapping_sub(1);
                        self.has_far_tsn = true;
                        let rwnd = be32(&body[20..]);
                        self.far_advertised_window = if rwnd > 0 {
                            rwnd
                        } else {
                            DEFAULT_RECEIVE_WINDOW
                        };
                        self.state = SctpState::Established;
                        self.t1_armed = false;
                        self.shared.established.store(true, Ordering::Release);
                    }
                    self.send_cookie_ack(cb);
                    self.drain_user_queue(now_millis, cb);
                }
                chunk::COOKIE_ACK => {
                    if inbound_tag != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    if self.state == SctpState::CookieEchoed {
                        self.state = SctpState::Established;
                        self.t1_armed = false;
                        self.shared.established.store(true, Ordering::Release);
                        self.drain_user_queue(now_millis, cb);
                    }
                }
                chunk::DATA => {
                    if inbound_tag != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_data(cflags, body, now_millis, cb);
                }
                chunk::SACK => {
                    if inbound_tag != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_sack(body, now_millis, cb);
                }
                chunk::FORWARD_TSN => {
                    if inbound_tag != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_forward_tsn(body, now_millis, cb);
                }
                chunk::HEARTBEAT => {
                    if inbound_tag != self.near_tag {
                        return Err(SctpError::Rejected);
                    }
                    // Cap the HEARTBEAT ACK packet at 1120 bytes (under the 1200-byte DTLS
                    // payload limit); larger PMTU probes are dropped silently (RFC 4821).
                    let hlen = 4 + chunk_body_len;
                    let padded = (hlen + 3) & !3;
                    if 12 + padded <= 1120 {
                        let mut hb = [0u8; 1120];
                        hb[0] = chunk::HEARTBEAT_ACK;
                        hb[1] = 0;
                        put_be16(&mut hb[2..], hlen as u16);
                        hb[4..hlen].copy_from_slice(body);
                        let _ = self.send_raw_packet(cb, self.far_tag, &hb[..padded]);
                    }
                }
                chunk::SHUTDOWN => {
                    if inbound_tag == self.near_tag {
                        let ack = [chunk::SHUTDOWN_ACK, 0, 0, 4];
                        let _ = self.send_raw_packet(cb, self.far_tag, &ack);
                        self.set_closed();
                    }
                }
                chunk::SHUTDOWN_ACK => {
                    if inbound_tag == self.near_tag {
                        let comp = [chunk::SHUTDOWN_COMPLETE, 0, 0, 4];
                        let _ = self.send_raw_packet(cb, self.far_tag, &comp);
                        self.set_closed();
                    }
                }
                chunk::ABORT => {
                    self.set_closed();
                    return Ok(());
                }
                _ => {}
            }

            let padded = (clen + 3) & !3;
            if padded > len - off {
                break;
            }
            off += padded;
        }

        Ok(())
    }

    /// Runs timers (T1 handshake, delayed SACK, T3-rtx) and sends queued data.
    pub fn tick(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        // Handshake T1-init / T1-cookie retransmit.
        if self.t1_armed && now_millis >= self.t1_expire_millis {
            if self.rto_millis < 1000 {
                self.rto_millis *= 2;
                if self.rto_millis > 1000 {
                    self.rto_millis = 1000;
                }
            }
            match self.state {
                SctpState::CookieWait => self.send_init(now_millis, cb),
                SctpState::CookieEchoed => self.send_cookie_echo(now_millis, cb),
                _ => self.t1_armed = false,
            }
        }

        // Delayed SACK timer (20 ms).
        if self.sack_due && now_millis >= self.sack_expire_millis {
            self.send_sack(cb);
        }

        // T3-rtx retransmission timer.
        if self.state == SctpState::Established
            && self.t3_armed
            && now_millis >= self.t3_expire_millis
        {
            if self.outbound_tail == self.outbound_next_send {
                self.t3_armed = false;
            } else {
                self.ssthresh = self.cwnd / 2;
                if self.ssthresh < 4 * CHUNK_PAYLOAD_LIMIT as u32 {
                    self.ssthresh = 4 * CHUNK_PAYLOAD_LIMIT as u32;
                }
                self.cwnd = 4 * CHUNK_PAYLOAD_LIMIT as u32;

                let mut repair_budget = 16;
                let mut idx = self.outbound_tail;
                while idx != self.outbound_next_send && repair_budget > 0 {
                    let i = (idx & SEND_QUEUE_MASK) as usize;
                    if self.outbound_chunks[i].sacked == 0 {
                        let _ = self.send_data_chunk(cb, &self.outbound_chunks[i]);
                        let c = &mut self.outbound_chunks[i];
                        c.send_millis = now_millis;
                        c.miss_reports = 0;
                        repair_budget -= 1;
                    }
                    idx = idx.wrapping_add(1);
                }
                if self.rto_millis < 1000 {
                    self.rto_millis *= 2;
                    if self.rto_millis > 1000 {
                        self.rto_millis = 1000;
                    }
                }
                self.t3_expire_millis = now_millis.wrapping_add(self.rto_millis);
            }
        }

        self.drain_user_queue(now_millis, cb);
        self.flush_tx(now_millis, cb);
    }

    /// Thread-safe enqueue of a UTF-8 string message on the open channel; drained by tick.
    pub fn enqueue_text(&self, utf8: &[u8]) -> Result<(), SctpError> {
        self.shared.enqueue_text(utf8)
    }

    /// Sends a message right away on `stream_no` with `ppid` (used for DCEP and tests).
    pub fn submit_message(
        &mut self,
        stream_no: u16,
        ppid: u32,
        data: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        if self.state != SctpState::Established {
            return Err(SctpError::NotEstablished);
        }
        self.enqueue_chunks(stream_no, ppid, data, now_millis, cb)
    }

    /// True once the four-way handshake completed and until SHUTDOWN/ABORT.
    pub fn is_established(&self) -> bool {
        self.shared.is_established()
    }

    /// True once a data channel other than "mouse" (or any DCEP ACK) was seen.
    pub fn is_dc_open(&self) -> bool {
        self.shared.is_dc_open()
    }
}

impl Drop for Sctp {
    fn drop(&mut self) {
        zeroize(&mut self.cookie_key);
    }
}
